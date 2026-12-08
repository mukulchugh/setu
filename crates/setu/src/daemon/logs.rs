//! Proc logs: tails, the byte-cursor follow stream, and redaction of current and historical secrets.

use super::*;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogPosition {
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) offset: u64,
    pub(super) rotation: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogCursor {
    pub(super) version: u32,
    pub(super) run: String,
    pub(super) proc: Option<String>,
    pub(super) files: BTreeMap<String, LogPosition>,
    pub(super) next: usize,
}

/// The last `n` lines of a file, reading at most `LOG_TAIL_BYTES` from its end.
pub(super) fn tail_lines(path: &Path, n: usize) -> Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.take(LOG_TAIL_BYTES).read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably cut mid-line
    }
    let skip = lines.len().saturating_sub(n);
    Ok(lines[skip..].iter().map(|l| l.to_string()).collect())
}

pub(super) fn valid_log_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub(super) struct FollowLogBatch {
    pub(super) position: Option<LogPosition>,
    pub(super) bytes: Vec<u8>,
    pub(super) read: usize,
    pub(super) more: bool,
    pub(super) event: Option<&'static str>,
}

pub(super) fn log_rotation_stamp(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let mut p = path.as_os_str().to_owned(); p.push(".rot");
    let m = std::fs::metadata(PathBuf::from(p)).ok()?;
    Some(format!("{}:{}:{}:{}:{}:{}:{}", m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()))
}

pub(super) fn follow_log_batch(path: &Path, previous: Option<&LogPosition>, budget: usize) -> Result<FollowLogBatch> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::MetadataExt;
    let mut file = std::fs::File::open(path)?;
    let before = file.metadata()?;
    let rotation = log_rotation_stamp(path);
    let mut event = None;
    let initial = previous.is_none();
    let offset = match previous {
        Some(p) if p.dev != before.dev() || p.ino != before.ino() || p.rotation != rotation => {
            event = Some("log rotated or replaced; stream reset, overwritten unread bytes may be unavailable"); 0
        }
        Some(p) if p.offset > before.len() => {
            event = Some("log truncated; stream reset, overwritten unread bytes may be unavailable"); 0
        }
        Some(p) => p.offset,
        None => before.len().saturating_sub(budget as u64),
    };
    if !initial && offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))?;
        let mut byte = [0]; file.read_exact(&mut byte)?;
        if byte[0] != b'\n' { bail!("log cursor is not at a complete line boundary; restart follow after truncation"); }
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    (&mut file).take(before.len().saturating_sub(offset).min(budget as u64)).read_to_end(&mut bytes)?;
    let read = bytes.len();
    let after = file.metadata()?;
    let rotation_after = log_rotation_stamp(path);
    if after.dev() != before.dev() || after.ino() != before.ino() || after.len() < offset + read as u64 || rotation_after != rotation {
        return Ok(FollowLogBatch { position: Some(LogPosition { dev: after.dev(), ino: after.ino(), offset: 0, rotation: rotation_after }), bytes: Vec::new(), read,
            more: true, event: Some("log changed during read; stream reset, overwritten unread bytes may be unavailable") });
    }
    let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    if complete == 0 && read == budget {
        if budget < LOG_FOLLOW_BYTES {
            return Ok(FollowLogBatch { position: None, bytes: Vec::new(), read, more: true, event: None });
        }
        bail!("log line exceeds the bounded follow limit; no partial line was delivered");
    }
    let mut start = 0;
    if initial {
        // A tail seek can begin inside a line/secret: discard that entire line before delivery.
        if offset > 0 { start = bytes.iter().position(|b| *b == b'\n').map_or(complete, |i| i + 1); }
        let ends: Vec<usize> = bytes[start..complete].iter().enumerate().filter_map(|(i, b)| (*b == b'\n').then_some(start + i + 1)).collect();
        if ends.len() > 100 { start = ends[ends.len() - 101]; }
    }
    let next = offset + complete as u64;
    let more = offset + (read as u64) < before.len();
    Ok(FollowLogBatch { position: Some(LogPosition { dev: before.dev(), ino: before.ino(), offset: next, rotation }), bytes: bytes[start..complete].to_vec(), read, more, event })
}

/// Batches end on line boundaries, so a multi-line secret (a PEM key, JSON credentials) can be
/// split across two responses and never match whole. Each of its lines is therefore also redacted
/// on its own: the whole value still goes first (longest first in `redact`), and every line that
/// carries any letter or digit and is at least 4 characters long matches wherever it lands.
pub(super) fn split_multiline_secrets(secrets: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(secrets.len());
    for (name, value) in secrets {
        if value.contains('\n') {
            for line in value.lines().map(str::trim) {
                if line.len() >= 4 && line.chars().any(char::is_alphanumeric) {
                    out.push((name.clone(), line.to_string()));
                }
            }
        }
        out.push((name, value));
    }
    out
}

/// Replace every occurrence of each secret value with `[redacted:NAME]`. Only empty values are
/// skipped (callers decide which guessed values are too short to be worth redacting); longer
/// values go first so a prefix cannot expose the rest.
pub fn redact(text: &str, secrets: &[(String, String)]) -> String {
    let mut list: Vec<&(String, String)> = secrets.iter().filter(|(_, v)| !v.is_empty()).collect();
    list.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    let mut out = text.to_string();
    for (name, value) in list {
        out = out.replace(value.as_str(), &format!("[redacted:{name}]"));
    }
    out
}

impl Daemon {
    /// Last `lines` lines of a run's proc logs with every current secret value redacted.
    /// Several procs are prefixed with `[proc] `.
    pub fn logs(&self, wanted: &str, proc: Option<&str>, lines: usize) -> Result<Value> {
        let k = self.resolve(wanted)?;
        if !self.lock().state.runs.contains_key(&k) {
            bail!("unknown run {k}");
        }
        let lines = lines.clamp(1, crate::settings::log_lines_max());
        let dir = paths::logs_dir().join(&k);
        let mut names: Vec<String> = match proc {
            Some(p) => {
                if p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || p.starts_with('.') {
                    bail!("bad proc name");
                }
                vec![p.to_string()]
            }
            None => std::fs::read_dir(&dir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".log")).map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        };
        names.sort();
        // An on-demand proc that never ran has no log: say it is off instead of failing.
        if let Some(p) = proc {
            let off = self.lock().state.runs.get(&k).is_some_and(|r| r.spec.procs.iter().any(|x| x.name == p && !x.autostart) && !r.procs.iter().any(|x| x.name == p));
            if off && !dir.join(format!("{p}.log")).exists() {
                return Ok(json!({ "run": k, "lines": 0, "text": format!("{p} is off (on-demand); start it with `setu start {k} {p}`"), "off": true }));
            }
        }
        if names.is_empty() {
            bail!("no logs yet for {k}");
        }
        let multi = proc.is_none() && names.len() > 1;
        let mut out = Vec::new();
        for name in &names {
            let text = tail_lines(&dir.join(format!("{name}.log")), lines).with_context(|| format!("no log for proc {name}"))?;
            for l in text {
                out.push(if multi { format!("[{name}] {l}") } else { l });
            }
        }
        let secrets = self.redaction_set(&k)?;
        let text = redact(&out.join("\n"), &secrets);
        Ok(json!({ "run": k, "lines": text.lines().count(), "text": text }))
    }

    /// Follow complete log lines using validated byte positions, never content deduplication.
    /// Rotation/replacement/truncation produces an explicit gap event; overwritten bytes cannot
    /// be reconstructed by this endpoint. Ordinary append bursts drain in bounded `more` batches.
    pub fn logs_follow(&self, wanted: &str, proc: Option<&str>, previous: Option<Value>) -> Result<Value> {
        let k = self.resolve(wanted)?;
        if !self.lock().state.runs.contains_key(&k) { bail!("unknown run {k}"); }
        if proc.is_some_and(|p| !valid_log_name(p)) { bail!("bad proc name"); }
        let mut cursor = match previous {
            Some(value) => {
                let c: LogCursor = serde_json::from_value(value).map_err(|_| anyhow!("invalid log follow cursor"))?;
                if c.version != 1 || c.run != k || c.proc.as_deref() != proc || c.files.len() > LOG_FOLLOW_FILES || c.files.keys().any(|p| !valid_log_name(p)) {
                    bail!("log cursor does not match this run and proc selection");
                }
                c
            }
            None => LogCursor { version: 1, run: k.clone(), proc: proc.map(str::to_owned), files: BTreeMap::new(), next: 0 },
        };
        // Re-prove all current AND historical redaction on every response, including empty polls.
        let secrets = split_multiline_secrets(self.redaction_set(&k)?);
        let dir = paths::logs_dir().join(&k);
        if let Some(p) = proc {
            let off = self.lock().state.runs.get(&k).is_some_and(|r| r.spec.procs.iter().any(|x| x.name == p && !x.autostart) && !r.procs.iter().any(|x| x.name == p));
            if off && !dir.join(format!("{p}.log")).exists() {
                return Ok(json!({ "run": k, "text": format!("{p} is off (on-demand); start it with `setu start {k} {p}`\n"), "off": true, "cursor": cursor, "more": false, "events": [] }));
            }
        }
        let mut names = match proc {
            Some(p) => vec![p.to_string()],
            None => match std::fs::read_dir(&dir) {
                Ok(entries) => {
                    let mut found = Vec::new();
                    for entry in entries {
                        let entry = entry.context("enumerating proc logs")?;
                        if let Some(name) = entry.file_name().to_str().and_then(|s| s.strip_suffix(".log")).filter(|s| valid_log_name(s)) { found.push(name.to_string()); }
                    }
                    found
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(e).context("reading log directory"),
            },
        };
        names.sort();
        if names.len() > LOG_FOLLOW_FILES { bail!("too many proc logs for one follow stream; select one proc"); }
        let mut events = Vec::new();
        let present: BTreeSet<&str> = names.iter().map(String::as_str).collect();
        cursor.files.retain(|name, _| {
            if present.contains(name.as_str()) { true } else {
                events.push(format!("{name}: log removed; unread bytes may be unavailable")); false
            }
        });
        if names.is_empty() {
            return Ok(json!({ "run": k, "text": "", "cursor": cursor, "more": false, "events": events }));
        }
        let start = cursor.next % names.len();
        names.rotate_left(start);
        let mut budget = LOG_FOLLOW_BYTES;
        let mut more = false;
        let mut output = Vec::new();
        let mut visited = 0;
        let multi = proc.is_none() && names.len() > 1;
        for name in &names {
            if budget == 0 { more = true; break; }
            let path = dir.join(format!("{name}.log"));
            match follow_log_batch(&path, cursor.files.get(name), budget) {
                Ok(batch) => {
                    budget = budget.saturating_sub(batch.read);
                    more |= batch.more;
                    if let Some(event) = batch.event { events.push(format!("{name}: {event}")); }
                    let text = redact(&String::from_utf8_lossy(&batch.bytes), &secrets);
                    if multi { output.extend(text.lines().map(|line| format!("[{name}] {line}\n"))); }
                    else { output.push(text); }
                    if let Some(position) = batch.position { cursor.files.insert(name.clone(), position); }
                    else {
                        // The next line does not fit the remaining shared budget. Keep its
                        // old cursor (or leave it uninitialized) and retry this file first.
                        more = true;
                        break;
                    }
                }
                Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
                    if cursor.files.remove(name).is_some() { events.push(format!("{name}: log removed; waiting for replacement")); }
                }
                Err(e) => return Err(e),
            }
            visited += 1;
        }
        cursor.next = (start + visited) % names.len();
        let text = output.concat();
        if text.len() > 2 * 1024 * 1024 { bail!("redacted follow response exceeds the bounded reply limit; select one proc"); }
        Ok(json!({ "run": k, "text": text, "cursor": cursor, "more": more, "events": events }))
    }

    /// Every secret value that must never leave in a log: values flagged secret in any layer,
    /// the effective env values whose name looks secret (config `[env]` included), and values
    /// that were secret before (rotated or removed). Anything unreadable fails the call: log
    /// delivery never fails open (review #11).
    pub(super) fn redaction_set(&self, k: &str) -> Result<Vec<(String, String)>> {
        let (cfg, rec) = {
            let inner = self.lock();
            let rec = inner.state.runs.get(k).cloned().ok_or_else(|| anyhow!("unknown run {k}"))?;
            (inner.config(&rec.spec.id.project)?, rec)
        };
        let id = rec.spec.id.clone();
        let layers = read_layers(&cfg.project, &id).context("the env layers could not be read, so logs cannot be redacted safely")?;
        let mut leases = self.lock().state.leases.clone();
        let spec = build_spec_with(&cfg, &rec.spec.worktree, &id.run, &mut leases, &layers)?;
        let mut out: Vec<(String, String)> = Vec::new();
        let mut flagged: std::collections::BTreeSet<String> = Default::default();
        // Every layer's secrets, overridden or not: switching profiles must not unmask older log lines.
        for v in layers.project.iter().chain(layers.profile.iter()).chain(layers.worktree.iter()).filter(|v| v.secret) {
            flagged.insert(v.name.clone());
            out.push((v.name.clone(), v.value.clone()));
        }
        for v in env::read_layer(&env::Scope::Global).context("the global env layer could not be read, so logs cannot be redacted safely")?.into_iter().filter(|v| v.secret) {
            flagged.insert(v.name.clone());
            out.push((v.name, v.value));
        }
        // The same classification the effective view uses: flagged in a layer, or a secret-looking
        // name with a credential-length value. An explicitly flagged secret too short to redact is
        // an error, never silently left in the log (review B5).
        for (name, value) in &spec.env {
            if flagged.contains(name) || env::looks_secret(name, value) {
                out.push((name.clone(), value.clone()));
            }
        }
        for (name, value) in &out {
            env::check_redactable(name, value)?;
        }
        out.extend(env::redaction_history().context("the redaction history could not be read, so logs cannot be redacted safely")?);
        Ok(out)
    }
}

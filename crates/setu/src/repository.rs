//! Shared repository facts. Read-only queries are typed; callers cannot supply Git commands.
use crate::model::ProjectConfig;
use crate::naming;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn main_dir(cfg: &ProjectConfig) -> PathBuf {
    if cfg.repo.file_name().is_some_and(|n| n == ".git") { return cfg.repo.parent().unwrap_or(&cfg.repo).to_path_buf(); }
    naming::project_dir(&cfg.repo).join("main")
}

pub fn validate_path_pattern(p: &str) -> Result<()> {
    let body = p.strip_prefix("~/").map(|r| r.to_string()).or_else(|| p.strip_prefix('/').map(|r| r.to_string())).ok_or_else(|| anyhow!("pattern {p:?} must be absolute or start with ~/"))?;
    let segs: Vec<&str> = body.split('/').collect();
    if segs.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        bail!("pattern {p:?} has an empty, '.' or '..' segment");
    }
    if segs.iter().any(|s| s.contains("**")) {
        bail!("pattern {p:?}: '**' is not supported; use '*' within one segment");
    }
    let wild = |s: &str| s.contains(['*', '?']);
    if segs.len() < 2 || wild(segs[0]) {
        bail!("pattern {p:?} needs a literal first segment and at least two segments");
    }
    // A segment of nothing but wildcards (`*`) needs two literal segments before it: `/tmp/*` or
    // `~/*/x` would take in far more than intended, `/tmp/check-*` names what it means.
    for (i, s) in segs.iter().enumerate() {
        if !s.is_empty() && s.chars().all(|c| c == '*' || c == '?') && segs[..i].iter().filter(|x| !wild(x)).count() < 2 {
            bail!("pattern {p:?}: a bare wildcard segment needs two literal segments before it");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
}

pub fn common_dir(checkout: &Path) -> Result<PathBuf> {
    let bytes = query(checkout, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let text = std::str::from_utf8(&bytes).context("Git metadata path is not UTF-8")?;
    let text = text.strip_suffix('\n').ok_or_else(|| anyhow!("incomplete Git metadata reply"))?;
    #[cfg(windows)]
    let text = text.strip_suffix('\r').unwrap_or(text);
    if text.is_empty() || text.contains('\0') { bail!("invalid Git metadata path"); }
    PathBuf::from(text).canonicalize().context("resolving Git metadata")
}

pub fn worktrees(checkout: &Path) -> Result<Vec<Entry>> {
    parse_worktrees(&query(checkout, &["worktree", "list", "--porcelain", "-z"])?)
}

pub fn git_version() -> Result<String> {
    let bytes = query(Path::new("."), &["--version"])?;
    Ok(std::str::from_utf8(&bytes).context("Git version is not UTF-8")?.trim().to_string())
}

fn query(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    #[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
    { Ok(crate::worktree::git(dir, args, Duration::from_secs(10))?.stdout) }
    #[cfg(any(windows, feature = "inspect-only"))]
    { owned_query(dir, args, Duration::from_secs(10)) }
}

pub fn parse_worktrees(bytes: &[u8]) -> Result<Vec<Entry>> {
    if bytes.is_empty() || !bytes.ends_with(&[0, 0]) { bail!("incomplete Git worktree inventory; no empty-success fallback"); }
    let text = std::str::from_utf8(bytes).context("Git worktree paths are not UTF-8")?;
    let mut entries = Vec::new();
    let mut entry: Option<Entry> = None;
    for field in text.split('\0') {
        if let Some(path) = field.strip_prefix("worktree ") {
            if path.is_empty() || entry.is_some() { bail!("malformed Git worktree inventory"); }
            entry = Some(Entry { path: path.into(), branch: None, bare: false, detached: false, locked: None, prunable: None });
        } else if field.is_empty() {
            if let Some(e) = entry.take() { entries.push(e); }
        } else {
            let e = entry.as_mut().ok_or_else(|| anyhow!("Git inventory attribute without a worktree"))?;
            if let Some(branch) = field.strip_prefix("branch refs/heads/") { e.branch = Some(branch.into()); }
            else if field == "bare" { e.bare = true; }
            else if field == "detached" { e.detached = true; }
            else if field == "locked" { e.locked = Some(String::new()); }
            else if let Some(reason) = field.strip_prefix("locked ") { e.locked = Some(reason.into()); }
            else if field == "prunable" { e.prunable = Some(String::new()); }
            else if let Some(reason) = field.strip_prefix("prunable ") { e.prunable = Some(reason.into()); }
            // HEAD and future attributes are observations, never cleanup authorization.
        }
    }
    if entries.is_empty() { bail!("Git returned no worktree records; coverage is unknown"); }
    Ok(entries)
}

/// A global CLI must query the directory selected by its caller, not a repository
/// redirected by an inherited hook/shell environment. Shared with the existing Unix engine.
pub(crate) fn isolate_git_environment(command: &mut std::process::Command) {
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"] {
        command.env_remove(name);
    }
}

/// On Windows std::process::Child retains the created process handle. We only terminate
/// and reap that owned child; no numeric PID signal or process-tree ownership is assumed.
/// Queries are fixed Git builtins, without shell strings, paging, hooks or network actions.
#[cfg(any(windows, feature = "inspect-only", test))]
fn owned_query(dir: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::Instant;
    const MAX: u64 = 1024 * 1024;
    struct Owned(Child);
    impl Drop for Owned {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    let mut command = Command::new("git");
    isolate_git_environment(&mut command);
    #[cfg(all(unix, feature = "runtime", not(feature = "inspect-only")))]
    crate::prio::lower_child(&mut command);
    let child = command.args(["--no-pager", "-c", "core.fsmonitor=false", "-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args).current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().context("starting read-only Git query")?;
    let mut child = Owned(child);
    fn drain(reader: impl Read + Send + 'static) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = reader.take(MAX + 1).read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send(result);
        });
        rx
    }
    let stdout = drain(child.0.stdout.take().ok_or_else(|| anyhow!("missing Git stdout"))?);
    let stderr = drain(child.0.stderr.take().ok_or_else(|| anyhow!("missing Git stderr"))?);
    let until = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.0.try_wait().context("checking owned Git query")? { break status; }
        if Instant::now() >= until { bail!("read-only Git query timed out; keeping cleanup blocked"); }
        std::thread::sleep(Duration::from_millis(5));
    };
    let output = stdout.recv_timeout(Duration::from_millis(250)).context("Git output pipe did not close")??;
    let errors = stderr.recv_timeout(Duration::from_millis(250)).context("Git error pipe did not close")??;
    if output.len() as u64 > MAX || errors.len() as u64 > MAX { bail!("Git query output exceeds 1 MiB; inventory is unknown"); }
    if !status.success() { bail!("read-only Git query failed with exit {:?}; no inventory or cleanup proof", status.code()); }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nul_inventory_preserves_spaces_newlines_and_distinct_states() {
        let rows = parse_worktrees(b"worktree /tmp/a space\nquote\"\0HEAD 123\0branch refs/heads/feat/x\0locked in use\0\0worktree /tmp/b.git\0bare\0\0").unwrap();
        assert_eq!(rows[0].path, Path::new("/tmp/a space\nquote\""));
        assert_eq!(rows[0].branch.as_deref(), Some("feat/x"));
        assert_eq!(rows[0].locked.as_deref(), Some("in use"));
        assert!(rows[1].bare);
        for bad in [b"".as_slice(), b"worktree /tmp/a\0", b"HEAD abc\0\0"] { assert!(parse_worktrees(bad).is_err()); }
    }
    #[test]
    fn shared_path_pattern_guards_remain_narrow() {
        for path in ["/tmp/merge-check-*", "~/Work/agents/*/task/*", "/private/tmp/x?"] { assert!(validate_path_pattern(path).is_ok()); }
        for path in ["tmp/x", "/", "/*", "/tmp/*", "~/*/x", "/tmp//x", "/tmp/../x", "/a/b/**", "~"] { assert!(validate_path_pattern(path).is_err()); }
    }
    #[test]
    fn owned_readonly_query_rejects_missing_repository() {
        let path = std::env::temp_dir().join(format!("setu-missing-query-{}", std::process::id()));
        assert!(owned_query(&path, &["worktree", "list", "--porcelain", "-z"], Duration::from_secs(1)).is_err());
    }
}

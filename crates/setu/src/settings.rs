//! Every setting in `~/.config/setu/config.toml`, in one table (`SPECS`): its key, kind, default,
//! bounds, label and whether it applies only after the daemon restarts.
//!
//! - The daemon's `settings.get` / `settings.set` and Setu.app's Settings window render from it, so
//!   bounds and defaults live only here.
//! - Every process (daemon, CLI, MCP) reads the tunable values through the accessors below. They
//!   re-read the file when it changes, so a hand edit applies without a restart, as the older keys
//!   in `GlobalConfig` already did.
//! - A value that does not parse or is out of bounds falls back to its default on its own (the
//!   rest of the file still applies), and `setu doctor` names it.

use crate::config::{parse_duration, parse_size};
use crate::globalcfg::{self, GlobalConfig};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value as Json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `"90s"`, `"30m"`, `"2h"`, `"7d"`; bounds in seconds.
    Duration,
    /// `"512MiB"`, `"4GiB"` or a byte count; bounds in bytes.
    Size,
    /// A whole number.
    Count,
    Bool,
    Port,
    /// A port, or unset for automatic.
    AutoPort,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Duration => "duration",
            Kind::Size => "size",
            Kind::Count => "count",
            Kind::Bool => "bool",
            Kind::Port => "port",
            Kind::AutoPort => "auto_port",
        }
    }
}

pub struct Spec {
    /// Dotted path in `config.toml`.
    pub key: &'static str,
    /// Group in the app's Settings window.
    pub section: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    /// As written in `config.toml`; empty for an automatic port.
    pub default: &'static str,
    pub min: u64,
    pub max: u64,
    /// Read once when the daemon starts.
    pub restart: bool,
}

const S: u64 = 1;
const M: u64 = 60;
const H: u64 = 3600;
const D: u64 = 86_400;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const TIB: u64 = 1 << 40;

#[allow(clippy::too_many_arguments)]
const fn spec(key: &'static str, section: &'static str, label: &'static str, help: &'static str, kind: Kind, default: &'static str, min: u64, max: u64) -> Spec {
    Spec { key, section, label, help, kind, default, min, max, restart: false }
}

const fn restart(s: Spec) -> Spec {
    Spec { restart: true, ..s }
}

use Kind::{AutoPort, Bool, Count, Duration as Dur, Port, Size};

pub static SPECS: &[Spec] = &[
    // General
    restart(spec("proxy_port", "General", "Proxy port", "Port the proxy serves every run on. Automatic tries 80, then 7777.", AutoPort, "", 1, 65_535)),
    restart(spec("dns_port", "General", "DNS port", "Local port of the DNS server that answers for project domains.", Port, "15353", 1, 65_535)),
    spec("stop_runs_on_exit", "General", "Stop runs when Setu quits", "Off: dev servers keep running through an upgrade or restart, and the next Setu adopts them.", Bool, "false", 0, 0),
    spec("update.auto", "General", "Update automatically", "Upgrade a Homebrew-installed Setu by itself.", Bool, "true", 0, 0),
    spec("update.every", "General", "Check for updates every", "How often to run brew upgrade.", Dur, "24h", M, 30 * D),
    spec("update.restart_app", "General", "Restart the app to update", "When an update is ready and no Setu window is open, Setu.app restarts itself into it. Off: it waits for you to choose Restart to Update.", Bool, "true", 0, 0),
    // Runs
    spec("runs.start_timeout", "Runs", "Start timeout", "How long a run's server may take to open its port before the start counts as failed.", Dur, "5m", 10 * S, H),
    spec("runs.stop_grace", "Runs", "Stop grace", "How long a stopping server gets to exit before it is killed.", Dur, "5s", S, 2 * M),
    spec("runs.server_wait", "Runs", "Wait for a starting server", "How long a request to a run that is still starting waits before it fails.", Dur, "60s", S, 10 * M),
    spec("runs.check_every", "Runs", "Check runs every", "How often Setu checks for crashed and idle runs and rotates logs.", Dur, "10s", S, 5 * M),
    restart(spec("runs.installs_at_once", "Runs", "Installs at once", "Dependency installs that may run at the same time.", Count, "2", 1, 16)),
    spec("runs.log_max", "Runs", "Rotate logs at", "A run's log is rotated when it grows past this size.", Size, "20MiB", MIB, 10 * GIB),
    spec("runs.log_lines_max", "Runs", "Most log lines shown", "Upper limit on the log lines one request returns. Only the last 512 KiB of a log is read.", Count, "500", 10, 10_000),
    // Worktrees
    spec("worktrees.min_free", "Worktrees", "Minimum free disk", "A new worktree is refused below this much free space. A project's [worktree] min_free overrides it.", Size, "2GiB", 0, TIB),
    spec("worktrees.archive_max", "Worktrees", "Largest archive on removal", "Removing a worktree archives its ignored files that cannot be rebuilt. Removal is refused above this size.", Size, "4GiB", 0, TIB),
    spec("worktrees.setup_step_timeout", "Worktrees", "Setup step timeout", "How long one setup step of a new worktree may run.", Dur, "30m", 10 * S, D),
    spec("worktrees.git_quick_timeout", "Worktrees", "Quick git timeout", "Limit for short git queries (branch, merge and config lookups).", Dur, "30s", S, 10 * M),
    spec("worktrees.git_timeout", "Worktrees", "Git timeout", "Limit for git status, fetch, worktree add and listing ignored files.", Dur, "2m", 5 * S, H),
    spec("worktrees.remove_timeout", "Worktrees", "Remove timeout", "Limit for git worktree remove.", Dur, "15m", 30 * S, D),
    spec("worktrees.archive_timeout", "Worktrees", "Archive timeout", "Limit for writing or restoring a removed worktree's archive.", Dur, "10m", 30 * S, D),
    spec("git.own_maintenance", "Worktrees", "Run git maintenance for managed repos", "Turn off git's automatic maintenance in each managed repo (it starts one copy per fetch) and run it once per repo instead. Turning this off puts back what Setu changed.", Bool, "true", 0, 0),
    spec("git.maintenance_every", "Worktrees", "Run git maintenance every", "How often Setu runs maintenance on each managed repo, one repo at a time, at background priority.", Dur, "1h", 10 * M, 7 * D),
    spec("git.contain_herds", "Worktrees", "Stop duplicate git maintenance", "When several of git's automatic maintenance runs work on one managed repo, keep the oldest and stop the rest.", Bool, "true", 0, 0),
    spec("worktrees.trash_deleters", "Worktrees", "Parallel deletes", "Removed worktrees deleted at the same time in the background.", Count, "4", 1, 32),
    // Cleanup
    spec("cleanup.disk_every", "Cleanup", "Clean disk every", "How often Setu cleans regenerable folders of stopped runs past their policy.", Dur, "1h", 5 * M, 7 * D),
    spec("cleanup.archive_keep", "Cleanup", "Keep archives for", "Archives of removed worktrees older than this are deleted.", Dur, "30d", D, 3650 * D),
    spec("cleanup.archive_total_max", "Cleanup", "Archive size limit", "When archives of removed worktrees together pass this, the oldest are deleted first. 0 keeps them until they age out.", Size, "0", 0, TIB),
    spec("cleanup.store_min_age", "Cleanup", "Keep store packages for", "Package store versions newer than this are never pruned.", Dur, "7d", D, 365 * D),
    spec("cleanup.removal_plan_keep", "Cleanup", "Removal plans expire after", "How long a reviewed removal plan stays valid.", Dur, "1d", 5 * M, 30 * D),
    spec("auto_remove.enabled", "Cleanup", "Remove worktrees automatically", "Remove merged or long-idle worktrees after a grace period. Pinned and claimed ones are kept.", Bool, "false", 0, 0),
    spec("cleanup.auto_remove_every", "Cleanup", "Look for removals every", "How often automatic removal runs.", Dur, "1h", 5 * M, 7 * D),
    spec("auto_remove.merged_after", "Cleanup", "Merged and idle for", "A merged worktree must be idle this long.", Dur, "24h", 0, 365 * D),
    spec("auto_remove.idle_after", "Cleanup", "Unmerged and idle for", "An unmerged worktree must be idle this long.", Dur, "14d", H, 365 * D),
    spec("auto_remove.grace", "Cleanup", "Grace period", "How long a worktree is listed for removal before it is removed.", Dur, "24h", 0, 30 * D),
    spec("auto_remove.daily_cap", "Cleanup", "Removals per day", "At most this many automatic removals per day.", Count, "5", 0, 10_000),
    // Agents
    spec("claims.ttl", "Agents", "Claims expire after", "An agent's claim on a worktree lapses after this long without renewal.", Dur, "2h", 5 * M, 7 * D),
    spec("claims.ttl_without_pid", "Agents", "Claims without a process expire after", "For claims whose holder gave no process to watch.", Dur, "15m", M, D),
    spec("usage.enabled", "Agents", "Track usage per worktree", "Sample the CPU, memory, disk and energy of your processes and add them up per worktree.", Bool, "true", 0, 0),
    spec("usage.sample_every", "Agents", "Sample usage every", "How often the usage ledger reads every process. A sample of about 600 processes takes around 10 ms.", Dur, "5s", S, 5 * M),
    spec("usage.keep", "Agents", "Keep usage history for", "Five-minute usage totals older than this are deleted.", Dur, "30d", D, 365 * D),
    spec("heavy.slots", "Agents", "Heavy jobs at once", "Jobs run with setu heavy that may run at the same time across all sessions.", Count, "2", 1, 64),
    spec("heavy.min_free_percent", "Agents", "Free memory for another heavy job", "A second job starts only while at least this much memory is free.", Count, "30", 0, 100),
    spec("heavy.wait_max", "Agents", "Heavy job wait limit", "A heavy job gives up waiting for a slot after this long.", Dur, "1h", S, 7 * D),
];

pub fn find(key: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.key == key)
}

// ---- reading values --------------------------------------------------------------------------

/// Parse one stored value: seconds for a duration, bytes for a size, 0/1 for a bool. Checks bounds.
fn parse(spec: &Spec, v: &toml::Value) -> Result<u64> {
    let n = match (spec.kind, v) {
        (Kind::Bool, toml::Value::Boolean(b)) => return Ok(*b as u64),
        (Kind::Bool, _) => bail!("expected true or false"),
        (Kind::Duration, toml::Value::String(s)) => parse_duration(s)?.as_secs(),
        (Kind::Duration, _) => bail!("expected a duration such as \"90s\", \"30m\", \"2h\" or \"7d\""),
        (Kind::Size, toml::Value::String(s)) => parse_size(s)?,
        (Kind::Size, toml::Value::Integer(i)) if *i >= 0 => *i as u64,
        (Kind::Size, _) => bail!("expected a size such as \"512MiB\" or \"4GiB\""),
        (Kind::Count | Kind::Port | Kind::AutoPort, toml::Value::Integer(i)) if *i >= 0 => *i as u64,
        (Kind::Count | Kind::Port | Kind::AutoPort, _) => bail!("expected a whole number"),
    };
    if n < spec.min || n > spec.max {
        bail!("must be between {} and {}", show(spec.kind, spec.min), show(spec.kind, spec.max));
    }
    Ok(n)
}

/// A bound or value in the unit people write it in.
pub fn show(kind: Kind, n: u64) -> String {
    match kind {
        Kind::Duration => {
            for (unit, secs) in [("d", D), ("h", H), ("m", M)] {
                if n >= secs && n.is_multiple_of(secs) {
                    return format!("{}{unit}", n / secs);
                }
            }
            format!("{n}s")
        }
        Kind::Size => {
            for (unit, bytes) in [("TiB", TIB), ("GiB", GIB), ("MiB", MIB), ("KiB", 1024)] {
                if n >= bytes && n.is_multiple_of(bytes) {
                    return format!("{}{unit}", n / bytes);
                }
            }
            format!("{n} bytes")
        }
        _ => n.to_string(),
    }
}

fn default_value(spec: &Spec) -> Option<toml::Value> {
    match spec.kind {
        Kind::AutoPort => None,
        Kind::Bool => Some(toml::Value::Boolean(spec.default == "true")),
        Kind::Duration | Kind::Size => Some(toml::Value::String(spec.default.into())),
        Kind::Count | Kind::Port => Some(toml::Value::Integer(spec.default.parse().unwrap_or_default())),
    }
}

fn lookup<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let mut parts = key.split('.').peekable();
    let mut t = table;
    while let Some(p) = parts.next() {
        let v = t.get(p)?;
        if parts.peek().is_none() {
            return Some(v);
        }
        t = v.as_table()?;
    }
    None
}

/// One setting that fell back to its default, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub key: String,
    pub why: String,
}

/// Every setting's value in its base unit.
#[derive(Debug, Clone)]
pub struct Resolved {
    vals: HashMap<&'static str, u64>,
    pub problems: Vec<Problem>,
}

impl Resolved {
    pub fn num(&self, key: &str) -> u64 {
        // Every accessor's key is in SPECS (`accessors_match_the_old_fixed_values`).
        self.vals.get(key).copied().unwrap_or_default()
    }
}

pub fn resolve(table: &toml::Table) -> Resolved {
    let mut vals = HashMap::new();
    let mut problems = Vec::new();
    for s in SPECS {
        let n = match lookup(table, s.key) {
            None => default_num(s),
            Some(v) => parse(s, v).unwrap_or_else(|e| {
                problems.push(Problem { key: s.key.into(), why: format!("{e:#}; using the default {}", default_text(s)) });
                default_num(s)
            }),
        };
        vals.insert(s.key, n);
    }
    Resolved { vals, problems }
}

fn default_num(s: &Spec) -> u64 {
    // Every default parses and is in bounds (`every_default_is_in_bounds_and_every_key_is_unique`).
    default_value(s).and_then(|v| parse(s, &v).ok()).unwrap_or(0)
}

fn default_text(s: &Spec) -> String {
    if s.kind == Kind::AutoPort { "automatic".into() } else { s.default.into() }
}

fn read_table(path: &Path) -> Result<toml::Table> {
    match std::fs::read_to_string(path) {
        Ok(s) => toml::from_str(&s).with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(e) => Err(anyhow!(e).context(format!("reading {}", path.display()))),
    }
}

type Stamp = Option<(SystemTime, u64)>;
static CACHE: Mutex<Option<(Stamp, Arc<Resolved>)>> = Mutex::new(None);

/// The current settings, re-read when `config.toml` changes. Unit tests always get the defaults.
pub fn current() -> Arc<Resolved> {
    if cfg!(test) {
        static DEFAULTS: OnceLock<Arc<Resolved>> = OnceLock::new();
        return DEFAULTS.get_or_init(|| Arc::new(resolve(&toml::Table::new()))).clone();
    }
    let path = globalcfg::config_path();
    let stamp = std::fs::metadata(&path).ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, r)) = cache.as_ref() {
        if *s == stamp {
            return r.clone();
        }
    }
    // A file that does not parse leaves every setting at its default; doctor reports it.
    let r = Arc::new(resolve(&read_table(&path).unwrap_or_default()));
    *cache = Some((stamp, r.clone()));
    r
}

fn dur(key: &str) -> Duration {
    Duration::from_secs(current().num(key))
}

fn count(key: &str) -> usize {
    current().num(key) as usize
}

pub fn start_timeout() -> Duration {
    dur("runs.start_timeout")
}
pub fn stop_grace() -> Duration {
    dur("runs.stop_grace")
}
pub fn server_wait() -> Duration {
    dur("runs.server_wait")
}
pub fn check_every() -> Duration {
    dur("runs.check_every")
}
pub fn installs_at_once() -> usize {
    count("runs.installs_at_once")
}
pub fn log_max() -> u64 {
    current().num("runs.log_max")
}
pub fn log_lines_max() -> usize {
    count("runs.log_lines_max")
}
pub fn min_free() -> u64 {
    current().num("worktrees.min_free")
}
pub fn archive_max() -> u64 {
    current().num("worktrees.archive_max")
}
pub fn setup_step_timeout() -> Duration {
    dur("worktrees.setup_step_timeout")
}
pub fn git_quick_timeout() -> Duration {
    dur("worktrees.git_quick_timeout")
}
pub fn git_timeout() -> Duration {
    dur("worktrees.git_timeout")
}
pub fn remove_timeout() -> Duration {
    dur("worktrees.remove_timeout")
}
pub fn archive_timeout() -> Duration {
    dur("worktrees.archive_timeout")
}
pub fn trash_deleters() -> usize {
    count("worktrees.trash_deleters")
}
pub fn disk_clean_every() -> Duration {
    dur("cleanup.disk_every")
}
pub fn auto_remove_every() -> Duration {
    dur("cleanup.auto_remove_every")
}
pub fn archive_keep_secs() -> u64 {
    current().num("cleanup.archive_keep")
}
pub fn git_own_maintenance() -> bool {
    current().num("git.own_maintenance") != 0
}
pub fn git_maintenance_every() -> Duration {
    Duration::from_secs(current().num("git.maintenance_every").max(60))
}
pub fn update_restart_app() -> bool {
    current().num("update.restart_app") != 0
}
pub fn git_contain_herds() -> bool {
    current().num("git.contain_herds") != 0
}
pub fn usage_enabled() -> bool {
    current().num("usage.enabled") != 0
}
pub fn usage_sample_every() -> Duration {
    Duration::from_secs(current().num("usage.sample_every").max(1))
}
pub fn usage_keep_secs() -> u64 {
    current().num("usage.keep")
}
/// 0 means no limit.
pub fn archive_total_max() -> u64 {
    current().num("cleanup.archive_total_max")
}
pub fn store_min_age_secs() -> u64 {
    current().num("cleanup.store_min_age")
}
pub fn removal_plan_keep_secs() -> u64 {
    current().num("cleanup.removal_plan_keep")
}
pub fn claim_ttl_secs() -> u64 {
    current().num("claims.ttl")
}
pub fn claim_ttl_without_pid_secs() -> u64 {
    current().num("claims.ttl_without_pid")
}

/// Put the keys `GlobalConfig` reads itself (ports, `[update]`, `[heavy]`, `[auto_remove]`) back to
/// their defaults when they are out of bounds, so what runs matches what doctor and the app say.
/// A value of the wrong type already fails the whole file, as before.
pub fn sanitize(c: &mut GlobalConfig, text: &str) {
    let Ok(t) = toml::from_str::<toml::Table>(text) else { return };
    let d = GlobalConfig::default();
    for p in resolve(&t).problems {
        match p.key.as_str() {
            "proxy_port" => c.proxy_port = None,
            "dns_port" => c.dns_port = d.dns_port,
            "update.every" => c.update.every = d.update.every.clone(),
            "heavy.slots" => c.heavy.slots = d.heavy.slots,
            "heavy.min_free_percent" => c.heavy.min_free_percent = d.heavy.min_free_percent,
            "heavy.wait_max" => c.heavy.wait_max = d.heavy.wait_max.clone(),
            "auto_remove.merged_after" => c.auto_remove.merged_after = d.auto_remove.merged_after.clone(),
            "auto_remove.idle_after" => c.auto_remove.idle_after = d.auto_remove.idle_after.clone(),
            "auto_remove.grace" => c.auto_remove.grace = d.auto_remove.grace.clone(),
            "auto_remove.daily_cap" => c.auto_remove.daily_cap = d.auto_remove.daily_cap,
            _ => {}
        }
    }
}

// ---- the app's view and edits ----------------------------------------------------------------

fn to_json(v: &toml::Value) -> Json {
    match v {
        toml::Value::String(s) => json!(s),
        toml::Value::Integer(i) => json!(i),
        toml::Value::Float(f) => json!(f),
        toml::Value::Boolean(b) => json!(b),
        other => json!(other.to_string()),
    }
}

/// Every setting with its stored value (null when unset), default and bounds, for the app.
pub fn describe(path: &Path) -> Result<Json> {
    let (table, file_error) = match read_table(path) {
        Ok(t) => (t, None),
        Err(e) => (toml::Table::new(), Some(format!("{e:#}"))),
    };
    let r = resolve(&table);
    let items: Vec<Json> = SPECS
        .iter()
        .map(|s| {
            let problem = r.problems.iter().find(|p| p.key == s.key).map(|p| p.why.clone());
            json!({
                "key": s.key, "section": s.section, "label": s.label, "help": s.help, "kind": s.kind.name(),
                "value": lookup(&table, s.key).map(to_json).unwrap_or(Json::Null),
                "default": default_value(s).as_ref().map(to_json).unwrap_or(Json::Null),
                "min": show(s.kind, s.min), "max": show(s.kind, s.max), "restart": s.restart, "problem": problem,
            })
        })
        .collect();
    Ok(json!({ "path": path.display().to_string(), "file_error": file_error, "settings": items }))
}

/// The JSON the app sent, as it will be stored. Durations and sizes are stored as text.
fn from_json(spec: &Spec, v: &Json) -> Result<toml::Value> {
    let tv = match (spec.kind, v) {
        (Kind::Bool, Json::Bool(b)) => toml::Value::Boolean(*b),
        (Kind::Duration | Kind::Size, Json::String(s)) => toml::Value::String(s.trim().to_string()),
        (Kind::Size | Kind::Count | Kind::Port | Kind::AutoPort, Json::Number(n)) => {
            toml::Value::Integer(n.as_i64().ok_or_else(|| anyhow!("expected a whole number"))?)
        }
        (Kind::Count | Kind::Port | Kind::AutoPort, Json::String(s)) => {
            toml::Value::Integer(s.trim().parse().map_err(|_| anyhow!("expected a whole number"))?)
        }
        _ => bail!("expected a {}", spec.kind.name().replace('_', " ")),
    };
    parse(spec, &tv)?;
    Ok(tv)
}

fn set_path(table: &mut toml::Table, key: &str, value: Option<toml::Value>) -> Result<()> {
    let (parents, leaf) = match key.rsplit_once('.') {
        Some((p, l)) => (p.split('.').collect::<Vec<_>>(), l),
        None => (vec![], key),
    };
    let mut t = table;
    for p in &parents {
        if value.is_none() && !t.contains_key(*p) {
            return Ok(());
        }
        let entry = t.entry(p.to_string()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
        t = entry.as_table_mut().ok_or_else(|| anyhow!("{p} in config.toml is not a table"))?;
    }
    match value {
        Some(v) => {
            t.insert(leaf.to_string(), v);
        }
        None => {
            t.remove(leaf);
        }
    }
    Ok(())
}

/// Drop tables that a reset left empty.
fn prune_empty(table: &mut toml::Table) {
    for (_, v) in table.iter_mut() {
        if let toml::Value::Table(t) = v {
            prune_empty(t);
        }
    }
    table.retain(|_, v| !matches!(v, toml::Value::Table(t) if t.is_empty()));
}

/// Apply `changes` (key to value; null resets to the default) to the file as it is on disk now,
/// so a concurrent `setu setup` that wrote the PATH is kept. Every change is checked first; one
/// bad value writes nothing. Comments in the file are not kept.
pub fn apply(path: &Path, changes: &Map<String, Json>) -> Result<Json> {
    if changes.is_empty() {
        bail!("no settings to change");
    }
    let mut table = read_table(path).context("config.toml does not parse; fix it by hand first")?;
    let before = resolve(&table);
    for (key, v) in changes {
        let spec = find(key).ok_or_else(|| anyhow!("unknown setting {key}"))?;
        let value = if v.is_null() { None } else { Some(from_json(spec, v).context(spec.label)?) };
        set_path(&mut table, key, value)?;
    }
    prune_empty(&mut table);
    let text = toml::to_string_pretty(&table)?;
    // The typed settings must still load, or the daemon would fall back to all of its defaults.
    toml::from_str::<GlobalConfig>(&text).context("the new settings would not load")?;
    globalcfg::write_atomic_private(path, &text)?;
    let after = resolve(&table);
    let restart: Vec<&str> = SPECS.iter().filter(|s| s.restart && changes.contains_key(s.key) && before.num(s.key) != after.num(s.key)).map(|s| s.key).collect();
    let mut out = describe(path)?;
    out["restart"] = json!(restart);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("setu-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("config.toml")
    }

    #[test]
    fn every_default_is_in_bounds_and_every_key_is_unique() {
        let r = resolve(&toml::Table::new());
        assert!(r.problems.is_empty());
        let mut keys: Vec<_> = SPECS.iter().map(|s| s.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), SPECS.len());
        for s in SPECS {
            if !matches!(s.kind, Kind::Bool | Kind::AutoPort) {
                assert!(s.min <= s.max && s.max > 0, "{}", s.key);
            }
        }
    }

    #[test]
    fn accessors_match_the_old_fixed_values() {
        assert_eq!(start_timeout(), Duration::from_secs(300));
        assert_eq!(stop_grace(), Duration::from_secs(5));
        assert_eq!(server_wait(), Duration::from_secs(60));
        assert_eq!(check_every(), Duration::from_secs(10));
        assert_eq!(installs_at_once(), 2);
        assert_eq!(log_max(), 20 * MIB);
        assert_eq!(log_lines_max(), 500);
        assert_eq!(min_free(), 2 * GIB);
        assert_eq!(archive_max(), 4 * GIB);
        assert_eq!(setup_step_timeout(), Duration::from_secs(1800));
        assert_eq!(git_quick_timeout(), Duration::from_secs(30));
        assert_eq!(git_timeout(), Duration::from_secs(120));
        assert_eq!(remove_timeout(), Duration::from_secs(900));
        assert_eq!(archive_timeout(), Duration::from_secs(600));
        assert_eq!(trash_deleters(), 4);
        assert_eq!(disk_clean_every(), Duration::from_secs(3600));
        assert_eq!(auto_remove_every(), Duration::from_secs(3600));
        assert_eq!(archive_keep_secs(), 30 * D);
        assert_eq!(store_min_age_secs(), 7 * D);
        assert_eq!(removal_plan_keep_secs(), D);
        assert_eq!(claim_ttl_secs(), 2 * H);
        assert_eq!(claim_ttl_without_pid_secs(), 15 * M);
    }

    #[test]
    fn typed_defaults_match_the_table() {
        let g = GlobalConfig::default();
        let r = resolve(&toml::Table::new());
        assert_eq!(r.num("dns_port"), g.dns_port as u64);
        assert_eq!(r.num("stop_runs_on_exit") == 1, g.stop_runs_on_exit);
        assert_eq!(r.num("update.auto") == 1, g.update.auto);
        assert_eq!(r.num("update.every"), parse_duration(&g.update.every).unwrap().as_secs());
        assert_eq!(r.num("heavy.slots"), g.heavy.slots as u64);
        assert_eq!(r.num("heavy.min_free_percent"), g.heavy.min_free_percent as u64);
        assert_eq!(r.num("heavy.wait_max"), parse_duration(&g.heavy.wait_max).unwrap().as_secs());
        assert_eq!(r.num("auto_remove.enabled") == 1, g.auto_remove.enabled);
        assert_eq!(r.num("auto_remove.merged_after"), parse_duration(&g.auto_remove.merged_after).unwrap().as_secs());
        assert_eq!(r.num("auto_remove.idle_after"), parse_duration(&g.auto_remove.idle_after).unwrap().as_secs());
        assert_eq!(r.num("auto_remove.grace"), parse_duration(&g.auto_remove.grace).unwrap().as_secs());
        assert_eq!(r.num("auto_remove.daily_cap"), g.auto_remove.daily_cap as u64);
    }

    #[test]
    fn typed_keys_out_of_bounds_fall_back_where_they_run() {
        let p = tmp("typed");
        std::fs::write(&p, "proxy_port = 0\ndns_port = 0\n[update]\nevery = \"30s\"\n[heavy]\nslots = 0\nmin_free_percent = 150\nwait_max = \"0s\"\n[auto_remove]\nenabled = true\nmerged_after = \"400d\"\nidle_after = \"30m\"\ngrace = \"31d\"\ndaily_cap = 10001\n").unwrap();
        let c = GlobalConfig::load_from(&p).unwrap();
        let d = GlobalConfig::default();
        assert_eq!(c.proxy_port, None);
        assert!(c.auto_remove.enabled, "valid keys keep their value");
        assert_eq!(GlobalConfig { auto_remove: crate::globalcfg::AutoRemoveCfg { enabled: false, ..c.auto_remove.clone() }, ..c.clone() }, d);
        // Every key outside the tables settings.rs reads itself is covered here.
        let typed: Vec<_> = SPECS.iter().filter(|s| !["runs", "worktrees", "cleanup", "claims", "usage", "git"].contains(&s.key.split('.').next().unwrap_or("")) && s.kind != Kind::Bool).map(|s| s.key).collect();
        let t: toml::Table = toml::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let flagged: Vec<_> = resolve(&t).problems.into_iter().map(|p| p.key).collect();
        assert_eq!(flagged, typed);
    }

    #[test]
    fn a_bad_value_falls_back_alone() {
        let t: toml::Table = toml::from_str("[runs]\nstop_grace = \"0s\"\nstart_timeout = \"10m\"\ncheck_every = 5\n[cleanup]\narchive_keep = \"1h\"\n").unwrap();
        let r = resolve(&t);
        assert_eq!(r.num("runs.start_timeout"), 600);
        assert_eq!(r.num("runs.stop_grace"), 5);
        assert_eq!(r.num("runs.check_every"), 10);
        assert_eq!(r.num("cleanup.archive_keep"), 30 * D);
        let keys: Vec<_> = r.problems.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["runs.stop_grace", "runs.check_every", "cleanup.archive_keep"]);
        assert!(r.problems[0].why.contains("between 1s and 2m"), "{}", r.problems[0].why);
    }

    #[test]
    fn apply_keeps_other_keys_and_rejects_bad_values_without_writing() {
        let p = tmp("apply");
        std::fs::write(&p, "path = \"/usr/bin:/bin\"\npath_captured_at = 42\n[heavy]\nslots = 3\n").unwrap();
        let mut ch = Map::new();
        ch.insert("runs.stop_grace".into(), json!("10s"));
        ch.insert("worktrees.archive_max".into(), json!("8GiB"));
        ch.insert("proxy_port".into(), json!(8080));
        let out = apply(&p, &ch).unwrap();
        assert_eq!(out["restart"], json!(["proxy_port"]));
        let g = GlobalConfig::load_from(&p).unwrap();
        assert_eq!((g.path.as_deref(), g.path_captured_at, g.heavy.slots, g.proxy_port), (Some("/usr/bin:/bin"), Some(42), 3, Some(8080)));
        let t = read_table(&p).unwrap();
        assert_eq!(resolve(&t).num("worktrees.archive_max"), 8 * GIB);

        // One bad value writes nothing.
        let before = std::fs::read_to_string(&p).unwrap();
        let mut bad = Map::new();
        bad.insert("runs.start_timeout".into(), json!("20m"));
        bad.insert("claims.ttl".into(), json!("1m"));
        let e = apply(&p, &bad).unwrap_err();
        assert!(format!("{e:#}").contains("between 5m and 7d"), "{e:#}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
        bad.clear();
        bad.insert("nope".into(), json!(1));
        assert!(apply(&p, &bad).is_err());
        bad.clear();
        bad.insert("runs.installs_at_once".into(), json!(0));
        assert!(apply(&p, &bad).is_err());

        // null resets: the key and any table it leaves empty go away.
        let mut reset = Map::new();
        reset.insert("runs.stop_grace".into(), Json::Null);
        reset.insert("proxy_port".into(), Json::Null);
        apply(&p, &reset).unwrap();
        let t = read_table(&p).unwrap();
        assert!(lookup(&t, "runs.stop_grace").is_none() && t.get("runs").is_none() && t.get("proxy_port").is_none());
        assert_eq!(GlobalConfig::load_from(&p).unwrap().path.as_deref(), Some("/usr/bin:/bin"));
    }

    #[test]
    fn describe_lists_every_setting_with_its_problem() {
        let p = tmp("describe");
        std::fs::write(&p, "[worktrees]\ntrash_deleters = 0\n").unwrap();
        let d = describe(&p).unwrap();
        let items = d["settings"].as_array().unwrap();
        assert_eq!(items.len(), SPECS.len());
        let td = items.iter().find(|i| i["key"] == "worktrees.trash_deleters").unwrap();
        assert_eq!((td["value"].clone(), td["default"].clone(), td["min"].clone()), (json!(0), json!(4), json!("1")));
        assert!(td["problem"].as_str().unwrap().contains("between 1 and 32"));
        let pp = items.iter().find(|i| i["key"] == "proxy_port").unwrap();
        assert_eq!((pp["kind"].clone(), pp["default"].clone(), pp["restart"].clone()), (json!("auto_port"), Json::Null, json!(true)));

        std::fs::write(&p, "proxy_port = [").unwrap();
        assert!(describe(&p).unwrap()["file_error"].as_str().is_some());
        let mut ch = Map::new();
        ch.insert("runs.stop_grace".into(), json!("10s"));
        assert!(apply(&p, &ch).is_err(), "a corrupt file is never overwritten");
    }

    #[test]
    fn show_picks_the_largest_exact_unit() {
        assert_eq!(show(Kind::Duration, 90), "90s");
        assert_eq!(show(Kind::Duration, 7200), "2h");
        assert_eq!(show(Kind::Duration, 30 * D), "30d");
        assert_eq!(show(Kind::Size, 4 * GIB), "4GiB");
        assert_eq!(show(Kind::Size, 0), "0 bytes");
    }
}

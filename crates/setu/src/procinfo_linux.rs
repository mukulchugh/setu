//! Linux process adapter. Identity is boot time + /proc start ticks, never PID alone.
use super::Ident;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const PROC_PGRP_ONLY: u32 = 2;
pub const PROC_PPID_ONLY: u32 = 6;

struct Stat { state: char, ppid: i32, pgid: i32, ticks: u64, rss: u64, flags: u64 }

fn parse_stat(text: &str) -> Option<Stat> {
    // comm can contain spaces and parentheses; fields after the LAST closing paren are stable.
    let (_, fields) = text.rsplit_once(") ")?;
    let f: Vec<_> = fields.split_whitespace().collect();
    Some(Stat { state: f.first()?.chars().next()?, ppid: f.get(1)?.parse().ok()?, pgid: f.get(2)?.parse().ok()?,
        flags: f.get(6)?.parse().ok()?, ticks: f.get(19)?.parse().ok()?, rss: f.get(21)?.parse().ok()? })
}

fn stat(pid: i32) -> Option<Stat> {
    parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

fn live(s: &Stat) -> bool { !matches!(s.state, 'Z' | 'X') }
pub fn is_zombie(pid: i32) -> bool { stat(pid).is_some_and(|s| !live(&s)) }

fn incarnation(ticks: u64) -> Option<u64> {
    static UNITS: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
    let &(boot, hz) = UNITS.get_or_init(|| {
        let boot = std::fs::read_to_string("/proc/stat").ok()?.lines().find_map(|l| l.strip_prefix("btime ").and_then(|s| s.parse::<u64>().ok()))?;
        // SAFETY: sysconf only reads a system constant.
        let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|h| *h > 0)?;
        Some((boot, hz))
    }).as_ref()?;
    boot.checked_mul(1_000_000)?.checked_add(ticks.checked_mul(1_000_000)? / hz)
}

pub fn ident(pid: i32) -> Option<Ident> {
    let s = stat(pid).filter(live)?;
    Some(Ident { ppid: s.ppid, pgid: s.pgid, start: incarnation(s.ticks)? })
}
pub fn start_time(pid: i32) -> Option<u64> { ident(pid).map(|i| i.start) }
pub fn cwd(pid: i32) -> Option<PathBuf> { std::fs::read_link(format!("/proc/{pid}/cwd")).ok() }
pub fn exe_path(pid: i32) -> Option<String> { Some(std::fs::read_link(format!("/proc/{pid}/exe")).ok()?.to_string_lossy().into_owned()) }
pub fn exe_name(pid: i32) -> Option<String> { Some(Path::new(&exe_path(pid)?).file_name()?.to_string_lossy().into_owned()) }
/// `/proc/<pid>/cmdline`: NUL-separated arguments.
pub fn args(pid: i32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
}
/// The usage ledger reads Darwin's rusage counters; not collected on Linux yet.
pub fn usage(_pid: i32) -> Option<super::Usage> {
    None
}

pub fn footprint(pid: i32) -> Option<u64> {
    let s = stat(pid).filter(live)?;
    // Linux reports RSS, not Darwin's physical footprint. Shared pages can count more than once.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    s.rss.checked_mul(page)
}

fn pids(root: &Path) -> Result<Vec<i32>, String> {
    let entries = std::fs::read_dir(root).map_err(|_| "cannot enumerate procfs; cleanup requires a readable /proc".to_string())?;
    let mut out = Vec::new();
    for e in entries {
        let e = e.map_err(|_| "procfs enumeration failed".to_string())?;
        if let Some(p) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()).filter(|p| *p > 0) { out.push(p); }
    }
    Ok(out)
}
pub fn all_pids() -> Vec<i32> { pids(Path::new("/proc")).unwrap_or_default() }
pub fn list(kind: u32, arg: i32) -> Vec<i32> {
    all_pids().into_iter().filter(|p| stat(*p).is_some_and(|s| live(&s) && match kind {
        PROC_PGRP_ONLY => s.pgid == arg, PROC_PPID_ONLY => s.ppid == arg, _ => false,
    })).collect()
}

fn proc_mount_coverage(mountinfo: &str) -> Result<(), String> {
    let mut found = false;
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else { return Err("cannot parse procfs mount evidence".into()) };
        let fields: Vec<_> = before.split_whitespace().collect();
        if fields.get(4) != Some(&"/proc") { continue; }
        let fs: Vec<_> = after.split_whitespace().collect();
        if fs.first() != Some(&"proc") || fields.get(3) != Some(&"/") { return Err("/proc is not a complete procfs root".into()); }
        let options = fields.get(5).into_iter().chain(fs.get(2)).flat_map(|s| s.split(','));
        for option in options {
            if let Some(value) = option.strip_prefix("hidepid=") {
                if value != "0" { return Err(format!("procfs filters process visibility ({option}); cleanup requires unfiltered evidence")); }
            }
        }
        found = true;
    }
    if !found { return Err("cannot establish procfs mount visibility; cleanup is unavailable".into()); }
    Ok(())
}

/// Strict active-use proof. Permission errors and unreadable live processes are unknown,
/// not an empty list. Namespace visibility is a documented scope, not host-wide isolation.
pub(super) fn checked_cwds(root: &Path, dir: &Path) -> Result<Vec<i32>, String> {
    if root == Path::new("/proc") {
        let mounts = std::fs::read_to_string(root.join("self/mountinfo")).map_err(|_| "cannot read procfs mount visibility".to_string())?;
        proc_mount_coverage(&mounts)?;
        let self_pid = std::fs::read_link(root.join("self")).ok().and_then(|p| p.to_str()?.parse::<u32>().ok());
        if self_pid != Some(std::process::id()) { return Err("procfs PID view differs from the current PID namespace; cleanup is unavailable".into()); }
        let release = std::fs::read_to_string(root.join("sys/kernel/osrelease")).map_err(|_| "cannot establish the Linux/WSL process boundary; keeping files".to_string())?;
        if release.to_ascii_lowercase().contains("microsoft") {
            return Err("WSL cannot prove Windows-host process use; keep files until the Windows active-use adapter is qualified".into());
        }
    }
    let dir = dir.canonicalize().map_err(|_| "cannot resolve the worktree for process inspection".to_string())?;
    let mut found = Vec::new();
    let processes = pids(root)?;
    if root == Path::new("/proc") && !processes.contains(&(std::process::id() as i32)) {
        return Err("procfs does not cover the current PID namespace; cleanup is unavailable".into());
    }
    for pid in processes {
        let base = root.join(pid.to_string());
        let read = || std::fs::read_to_string(base.join("stat"));
        let first = match read() {
            Ok(s) => parse_stat(&s).ok_or_else(|| format!("cannot parse process identity for pid {pid}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_error) => {
                #[cfg(test)]
                record_process_outcome(&base, pid, None, &_error, "stat", "refused", 0);
                return Err(format!("cannot read process identity for pid {pid}"));
            }
        };
        if !live(&first) || first.flags & 0x0020_0000 != 0 { continue; } // PF_KTHREAD has no userspace cwd
        let cwd = match std::fs::read_link(base.join("cwd")) {
            Ok(c) => c,
            Err(_error) => {
                // exit_fs can clear cwd while stat still reports a runnable process.
                // Wait at most 5 ms for positive exit evidence, only after ENOENT.
                // A persistent live/unknown process or changed identity still refuses.
                #[cfg(test)]
                let mut waited_ms = 0;
                let exited = if _error.kind() == std::io::ErrorKind::NotFound {
                    confirm_exit_after_missing_cwd(first.ticks, read, |duration| {
                        #[cfg(test)]
                        { waited_ms += duration.as_millis(); }
                        std::thread::sleep(duration);
                    })?
                } else {
                    let vanished = matches!(std::fs::metadata(&base), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
                    vanished || read().ok().and_then(|s| parse_stat(&s)).is_some_and(|s| !live(&s))
                };
                #[cfg(test)]
                record_process_outcome(&base, pid, Some(&first), &_error, "cwd", if exited { "exit-confirmed" } else { "refused" }, waited_ms);
                if exited { continue; }
                return Err(format!("cannot read cwd for live pid {pid}; use an inspectable, private PID namespace for cleanup"));
            }
        };
        let second = match read() {
            Ok(s) => parse_stat(&s).ok_or_else(|| format!("cannot recheck pid {pid}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_error) => {
                #[cfg(test)]
                record_process_outcome(&base, pid, Some(&first), &_error, "stat-recheck", "refused", 0);
                return Err(format!("cannot recheck pid {pid}"));
            }
        };
        if first.ticks != second.ticks { return Err("process table changed during inspection; retry cleanup".into()); }
        if cwd.starts_with(&dir) { found.push(pid); }
    }
    Ok(found)
}

/// ENOENT is not exit proof: require a missing stat or the same incarnation's
/// non-live state. The callback boundaries keep this small Linux race deterministic in tests.
fn confirm_exit_after_missing_cwd(
    ticks: u64,
    mut read: impl FnMut() -> std::io::Result<String>,
    mut pause: impl FnMut(std::time::Duration),
) -> Result<bool, String> {
    for delay in [0, 1, 4] {
        if delay != 0 { pause(std::time::Duration::from_millis(delay)); }
        let current = match read() {
            Ok(text) => match parse_stat(&text) { Some(s) => s, None => return Ok(false) },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(_) => return Ok(false),
        };
        if current.ticks != ticks { return Err("process table changed during inspection; retry cleanup".into()); }
        if !live(&current) { return Ok(true); }
    }
    Ok(false)
}

/// Opt-in fixture diagnostics. Never records cwd targets, comm, executable, argv or env.
/// Sampling occurs only AFTER the guard decides its outcome and cannot authorize deletion.
#[cfg(test)]
fn record_process_outcome(base: &Path, pid: i32, first: Option<&Stat>, error: &std::io::Error, operation: &str, outcome: &str, waited_ms: u128) {
    if std::env::var_os("SETU_TEST_PROC_EVIDENCE").is_none() { return; }
    let began = std::time::Instant::now();
    let mut samples = Vec::new();
    for delay in [0, 1, 4, 15] {
        if delay != 0 { std::thread::sleep(std::time::Duration::from_millis(delay)); }
        let current = std::fs::read_to_string(base.join("stat"));
        let parsed = current.as_ref().ok().and_then(|s| parse_stat(s));
        let cwd_errno = std::fs::read_link(base.join("cwd")).err().and_then(|e| e.raw_os_error());
        let status = std::fs::read_to_string(base.join("status")).ok();
        let uids = status.as_deref().and_then(|s| s.lines().find_map(|l| l.strip_prefix("Uid:")))
            .map(|s| s.split_whitespace().filter_map(|n| n.parse::<u32>().ok()).collect::<Vec<_>>());
        samples.push(serde_json::json!({
            "elapsed_us": began.elapsed().as_micros(),
            "stat_errno": current.as_ref().err().and_then(|e| e.raw_os_error()),
            "state": parsed.as_ref().map(|s| s.state.to_string()),
            "start_ticks": parsed.as_ref().map(|s| s.ticks),
            "same_incarnation": parsed.as_ref().zip(first).map(|(s, f)| s.ticks == f.ticks),
            "ppid": parsed.as_ref().map(|s| s.ppid), "uids": uids,
            "cwd_errno": cwd_errno,
        }));
    }
    eprintln!("SETU_PROC_CWD_EVIDENCE {}", serde_json::json!({
        "test": std::thread::current().name(), "scanner_pid": std::process::id(),
        "observed_pid": pid, "first_state": first.map(|s| s.state.to_string()),
        "first_start_ticks": first.map(|s| s.ticks), "first_ppid": first.map(|s| s.ppid),
        "operation": operation, "errno": error.raw_os_error(), "guard_outcome": outcome, "waited_ms": waited_ms, "samples": samples,
    }));
}

/// Match LISTEN socket inodes owned by this PID, in this PID's network namespace.
pub fn listening_ports(pid: i32) -> Vec<u16> {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { return Vec::new() };
    let sockets: BTreeSet<String> = fds.flatten().filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|p| p.to_str()?.strip_prefix("socket:[")?.strip_suffix(']').map(str::to_owned)).collect();
    let mut ports = BTreeSet::new();
    for name in ["tcp", "tcp6"] {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/net/{name}")) else { continue };
        for line in text.lines().skip(1) {
            let f: Vec<_> = line.split_whitespace().collect();
            if f.get(3) != Some(&"0A") || !f.get(9).is_some_and(|inode| sockets.contains(*inode)) { continue; }
            if let Some(p) = f.get(1).and_then(|s| s.rsplit_once(':')).and_then(|(_, p)| u16::from_str_radix(p, 16).ok()) { ports.insert(p); }
        }
    }
    ports.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifies_self_and_its_listener() {
        let pid = std::process::id() as i32;
        let i = ident(pid).expect("Linux process identity");
        assert_eq!(i.ppid, unsafe { libc::getppid() });
        assert_eq!(i.start, start_time(pid).unwrap());
        assert!(cwd(pid).is_some() && footprint(pid).is_some_and(|n| n > 0));
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        assert!(listening_ports(pid).contains(&listener.local_addr().unwrap().port()));
    }
    #[test]
    fn missing_cwd_is_unknown_and_missing_procfs_is_not_empty() {
        let root = std::env::temp_dir().join(format!("setu-proc-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("123")).unwrap();
        let mut fields = vec!["0"; 22]; fields[0] = "S"; fields[19] = "42";
        std::fs::write(root.join("123/stat"), format!("123 (name with ) parentheses) {}", fields.join(" "))).unwrap();
        assert!(checked_cwds(&root, &root).unwrap_err().contains("cannot read cwd"));
        std::os::unix::fs::symlink(&root, root.join("123/cwd")).unwrap();
        assert_eq!(checked_cwds(&root, &root).unwrap(), vec![123]);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(checked_cwds(&root, Path::new("/tmp")).is_err());
    }

    fn fixture_stat(state: char, ticks: u64) -> String {
        let mut fields = vec!["0".to_owned(); 22];
        fields[0] = state.to_string(); fields[19] = ticks.to_string();
        format!("123 (fixture) {}", fields.join(" "))
    }

    #[test]
    fn missing_cwd_waits_briefly_for_same_incarnation_exit_proof() {
        let mut states = ['R', 'R', 'Z'].into_iter();
        let mut waits = Vec::new();
        assert!(confirm_exit_after_missing_cwd(42,
            || Ok(fixture_stat(states.next().unwrap(), 42)),
            |d| waits.push(d.as_millis())).unwrap());
        assert_eq!(waits, vec![1, 4]);
        let mut reads = 0;
        assert!(confirm_exit_after_missing_cwd(42, || {
            reads += 1;
            if reads == 1 { Ok(fixture_stat('R', 42)) }
            else { Err(std::io::Error::from(std::io::ErrorKind::NotFound)) }
        }, |_| {}).unwrap());
        assert_eq!(reads, 2);
    }

    #[test]
    fn missing_cwd_never_excuses_live_unknown_or_reused_processes() {
        let mut reads = 0;
        assert!(!confirm_exit_after_missing_cwd(42, || {
            reads += 1; Ok(fixture_stat('R', 42))
        }, |_| {}).unwrap());
        assert_eq!(reads, 3, "persistent live evidence stays unknown after the bounded retry");
        assert!(!confirm_exit_after_missing_cwd(42,
            || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)), |_| {}).unwrap());
        assert!(!confirm_exit_after_missing_cwd(42, || Ok("malformed".into()), |_| {}).unwrap());
        assert!(confirm_exit_after_missing_cwd(42, || Ok(fixture_stat('Z', 43)), |_| {}).is_err(),
            "even a non-live replacement must not stand in for the original identity");
    }

    #[test]
    fn filtered_or_unidentified_proc_mount_never_proves_empty_coverage() {
        let normal = "12 1 0:9 / /proc rw,nosuid,nodev,noexec - proc proc rw\n";
        assert!(proc_mount_coverage(normal).is_ok());
        for hide in ["1", "2", "4", "invisible", "ptraceable"] {
            let filtered = normal.replace("proc proc rw", &format!("proc proc rw,hidepid={hide}"));
            assert!(proc_mount_coverage(&filtered).unwrap_err().contains("filters process visibility"));
        }
        assert!(proc_mount_coverage("").is_err());
        assert!(proc_mount_coverage(&normal.replace("/ /proc", "/123 /proc")).is_err());
    }
}

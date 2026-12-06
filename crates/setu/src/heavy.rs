//! `setu heavy -- <cmd>`: machine-wide slots for memory-heavy jobs, shared by every terminal and
//! agent session. A job that would run alone always starts. A job that would run next to another
//! one waits until macOS reports normal memory pressure and enough free memory.
//! `setu mem`: what each agent session, worktree and app holds, so it is clear what to stop.
//!
//! Slots are `flock`ed files: the kernel drops a lock when its holder exits, so a killed job never
//! leaves a stale slot. Lock files are opened close-on-exec, so a daemon a job leaves behind
//! (a build daemon, a watcher) does not keep the slot. SIGTERM, SIGHUP and SIGINT sent to
//! `setu heavy` are passed on to the job, so stopping the wrapper stops the job; SIGKILL cannot be
//! passed on, and then the job runs on outside the slot.

use crate::disk::human_bytes;
use crate::globalcfg::{GlobalConfig, HeavyCfg};
use crate::procinfo;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Set for the job's own processes to the slots directory it holds a slot in: a `setu heavy`
/// inside that job runs straight through instead of waiting for a slot its parent holds.
const NESTED_ENV: &str = "SETU_HEAVY";
const POLL: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------- memory state

/// Darwin pressure/sysctls, or Linux available headroom under visible cgroup v2 limits.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemState {
    /// `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4 critical.
    pub level: Option<i32>,
    /// `kern.memorystatus_level`: percent of memory available.
    pub free_percent: Option<u32>,
    pub swap_used: Option<u64>,
    pub swap_total: Option<u64>,
    pub ram: Option<u64>,
}

pub fn level_name(level: i32) -> &'static str {
    match level {
        1 => "normal",
        2 => "warning",
        4 => "critical",
        _ => "unknown",
    }
}

#[cfg(target_os = "macos")]
fn sysctl<T: Copy>(name: &str) -> Option<T> {
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: T is plain data (ints, xsw_usage); all-zero is valid.
    let mut v: T = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<T>();
    // SAFETY: v is writable for len bytes; no new value is set.
    let r = unsafe { libc::sysctlbyname(c.as_ptr(), &mut v as *mut T as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) };
    (r == 0 && len == std::mem::size_of::<T>()).then_some(v)
}

/// `SETU_TEST_PRESSURE=<level>` replaces the pressure reading (and reports 100% free), so e2e
/// scripts do not depend on the machine they run on.
pub fn mem_state() -> MemState {
    let mut m = read_mem_state();
    if let Some(l) = std::env::var("SETU_TEST_PRESSURE").ok().and_then(|v| v.parse().ok()) {
        m.level = Some(l);
        m.free_percent = Some(100);
    }
    m
}

#[cfg(target_os = "macos")]
fn read_mem_state() -> MemState {
    let swap = sysctl::<libc::xsw_usage>("vm.swapusage");
    MemState {
        level: sysctl::<i32>("kern.memorystatus_vm_pressure_level"),
        free_percent: sysctl::<i32>("kern.memorystatus_level").and_then(|v| u32::try_from(v).ok()),
        swap_used: swap.map(|s| s.xsu_used),
        swap_total: swap.map(|s| s.xsu_total),
        ram: sysctl::<u64>("hw.memsize"),
    }
}

#[cfg(target_os = "linux")]
#[path = "heavy_linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
fn read_mem_state() -> MemState { linux::read() }

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_mem_state() -> MemState {
    MemState::default()
}

/// Why a job that would share the machine with another heavy job must wait; `None` = it may start.
/// A concurrent job requires known normal pressure and a valid free-memory reading.
pub fn hold_reason(m: &MemState, min_free_percent: u32) -> Option<String> {
    if m.level != Some(1) {
        let Some(l @ (2 | 4)) = m.level else { return Some("memory pressure is unknown".into()) };
        return Some(format!("memory pressure is {}", level_name(l)));
    }
    let Some(f) = m.free_percent.filter(|f| *f <= 100) else { return Some("free memory is unknown".into()) };
    if f < min_free_percent {
        return Some(format!("only {f}% of memory is free (need {min_free_percent}%)"));
    }
    None
}

pub fn mem_line(m: &MemState) -> String {
    let mut parts = vec![format!("pressure {}", m.level.map(level_name).unwrap_or("unknown"))];
    if let Some(f) = m.free_percent {
        parts.push(format!("{f}% free"));
    }
    if let (Some(u), Some(t)) = (m.swap_used, m.swap_total) {
        parts.push(format!("swap {} of {}", human_bytes(u), human_bytes(t)));
    }
    if let Some(r) = m.ram {
        parts.push(format!("{} RAM", human_bytes(r)));
    }
    if cfg!(target_os = "linux") { parts.push("Linux headroom: host + visible cgroup v2 limits".into()); }
    parts.join(", ")
}

// ---------------------------------------------------------------- slots

pub fn slots_dir() -> PathBuf {
    crate::paths::state_dir().join("heavy")
}

/// A held slot. Dropping it (or the process exiting) frees the slot.
pub struct Slot {
    #[cfg_attr(not(test), expect(dead_code, reason = "tests check which slot a job got"))]
    pub index: usize,
    file: File,
}

fn slot_path(dir: &Path, i: usize) -> PathBuf {
    dir.join(format!("slot-{i}.lock"))
}

/// Lock slot `i` without waiting. `Ok(None)` when someone else holds it.
pub fn try_slot(dir: &Path, i: usize) -> Result<Option<Slot>> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let p = slot_path(dir, i);
    lock_file(&p, false).map(|file| file.map(|file| Slot { index: i, file }))
}

fn lock_file(p: &Path, wait: bool) -> Result<Option<File>> {
    // std opens with O_CLOEXEC, so the job's children never inherit the lock.
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(p).with_context(|| format!("opening {}", p.display()))?;
    // SAFETY: a valid fd for the life of `file`; flock locks the open file description.
    let r = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB }) };
    if r == 0 {
        return Ok(Some(file));
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(anyhow!(e).context(format!("locking {}", p.display())))
    }
}

impl Slot {
    /// Record who holds the slot, for `setu heavy` (status) and for waiters' messages.
    fn describe(&mut self, cmd: &[String], cwd: &Path) -> Result<()> {
        let line = format!("{}\t{}\t{}\t{}\n", std::process::id(), crate::globalcfg::now_secs(), cwd.display(), cmd.join(" "));
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.file.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// A slot someone holds right now.
#[derive(Debug, Clone, PartialEq)]
pub struct Holder {
    pub slot: usize,
    pub pid: Option<i32>,
    pub since: Option<u64>,
    pub cwd: String,
    pub cmd: String,
}

fn parse_holder(slot: usize, s: &str) -> Holder {
    let mut it = s.trim_end_matches('\n').splitn(4, '\t');
    let pid = it.next().and_then(|v| v.parse().ok());
    let since = it.next().and_then(|v| v.parse().ok());
    Holder { slot, pid, since, cwd: it.next().unwrap_or("").to_string(), cmd: it.next().unwrap_or("").to_string() }
}

/// Include slots created under an older, larger limit. Never unlink lock files: an existing
/// holder must keep locking the same inode even after resizing.
fn slot_indices(dir: &Path, slots: usize) -> Result<BTreeSet<usize>> {
    std::fs::create_dir_all(dir)?;
    let mut indices: BTreeSet<usize> = (0..slots).collect();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name();
        if let Some(i) = name.to_str().and_then(|s| s.strip_prefix("slot-")).and_then(|s| s.strip_suffix(".lock")).and_then(|s| s.parse::<usize>().ok()) {
            indices.insert(i);
        }
    }
    Ok(indices)
}

/// Slots in use, including holders above the current configured range.
pub fn holders(dir: &Path, slots: usize) -> Result<Vec<Holder>> {
    let mut out = Vec::new();
    for i in slot_indices(dir, slots)? {
        if try_slot(dir, i)?.is_some() {
            continue;
        }
        let mut s = String::new();
        if let Ok(mut f) = File::open(slot_path(dir, i)) {
            let _ = f.read_to_string(&mut s);
        }
        out.push(parse_holder(i, &s));
    }
    Ok(out)
}

/// One pass of admission: lock the first free slot and keep it if the job may start now.
/// A job that would run alone always starts, so stale swap or a busy desktop never blocks all
/// work. Returns the slot, or why it waits.
pub fn try_admit(dir: &Path, cfg: &HeavyCfg, mem: &MemState) -> Result<std::result::Result<Slot, String>> {
    let slots = cfg.slots.max(1);
    std::fs::create_dir_all(dir)?;
    // Serialize count + admission across CLI processes, including simultaneous resizes.
    let _gate = lock_file(&dir.join("admission.lock"), true)?;
    let mut got = None;
    let mut busy = 0;
    for i in slot_indices(dir, slots)? {
        match try_slot(dir, i)? {
            Some(s) if i < slots && got.is_none() => got = Some(s),
            Some(_) => {} // free too; released at once
            None => busy += 1,
        }
    }
    if busy >= slots {
        return Ok(Err(format!("all heavy slots are busy ({slots})")));
    }
    let Some(slot) = got else {
        return Ok(Err(format!("all heavy slots are busy ({slots})")));
    };
    if busy == 0 {
        return Ok(Ok(slot));
    }
    match hold_reason(mem, cfg.min_free_percent) {
        None => Ok(Ok(slot)),
        Some(why) => Ok(Err(format!("{busy} heavy job(s) running and {why}"))),
    }
}

// ---------------------------------------------------------------- setu heavy

pub fn main(args: &[String]) -> Result<()> {
    let cmd: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => args[i + 1..].to_vec(),
        None if args.is_empty() || args == ["--json"] => return status(args.iter().any(|a| a == "--json")),
        None => args.to_vec(),
    };
    if cmd.is_empty() {
        bail!("usage: setu heavy -- <command> [args...]   (or `setu heavy` for the slots in use)");
    }
    let dir = slots_dir();
    if nested_in(std::env::var_os(NESTED_ENV).as_deref(), &dir) {
        return exec(&cmd, None, &dir);
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let started = Instant::now();
    let mut said = String::new();
    // The first read must succeed; later polls keep the last good settings when the file is
    // unreadable for a moment (an editor mid-save), so a waiting job is not failed by it.
    let mut good = GlobalConfig::load()?.heavy;
    loop {
        // Existing waiters honor changes to slots, thresholds and wait_max on every poll.
        if let Ok(c) = GlobalConfig::load() {
            if crate::config::parse_duration(&c.heavy.wait_max).is_ok() {
                good = c.heavy;
            }
        }
        let cfg = good.clone();
        let wait_max = crate::config::parse_duration(&cfg.wait_max).context("[heavy] wait_max")?;
        match try_admit(&dir, &cfg, &mem_state())? {
            Ok(mut slot) => {
                let _ = slot.describe(&cmd, &cwd);
                if !said.is_empty() {
                    eprintln!("setu heavy: starting after {}s", started.elapsed().as_secs());
                }
                return exec(&cmd, Some(slot), &dir);
            }
            Err(why) => {
                if started.elapsed() >= wait_max {
                    bail!("waited {} for a heavy slot ({why}); see `setu heavy` and `setu mem`", cfg.wait_max);
                }
                if why != said {
                    let running: Vec<String> = holders(&dir, cfg.slots.max(1))?.iter().map(|h| format!("pid {} {}", h.pid.unwrap_or(0), short(&h.cmd, 60))).collect();
                    eprintln!("setu heavy: waiting: {why}{}", if running.is_empty() { String::new() } else { format!(" [{}]", running.join("; ")) });
                    said = why;
                }
                std::thread::sleep(POLL);
            }
        }
    }
}

/// Is this process already inside a heavy job on these slots? Only the same slots directory
/// counts: a sandbox with its own SETU_HOME (a test, a second install) run from inside a real job
/// takes its own slots. A value with no `/` was written by Setu 0.1.16 or older (the slot
/// index), and still counts, so a job started before an upgrade is never made to wait on itself.
fn nested_in(marker: Option<&std::ffi::OsStr>, dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    marker.is_some_and(|v| !v.as_bytes().contains(&b'/') || Path::new(v) == dir)
}

/// The running job, for the signal handler.
static JOB: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn pass_on(sig: libc::c_int) {
    let pid = JOB.load(std::sync::atomic::Ordering::Relaxed);
    if pid > 0 {
        // SAFETY: kill(2) is async-signal-safe.
        unsafe { libc::kill(pid, sig) };
    }
}

/// Run the job in the foreground with the slot held, pass stop signals on to it, and exit with its status.
fn exec(cmd: &[String], slot: Option<Slot>, dir: &Path) -> Result<()> {
    let mut child = std::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .env(NESTED_ENV, dir)
        .spawn()
        .with_context(|| format!("running {}", cmd[0]))?;
    JOB.store(child.id() as i32, std::sync::atomic::Ordering::Relaxed);
    for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: pass_on only reads an atomic and calls kill(2).
        unsafe { libc::signal(sig, pass_on as *const () as libc::sighandler_t) };
    }
    let status = child.wait().context("waiting for the job")?;
    drop(slot);
    use std::os::unix::process::ExitStatusExt;
    std::process::exit(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
}

fn status(json_out: bool) -> Result<()> {
    let cfg = GlobalConfig::load()?.heavy;
    let mem = mem_state();
    let hs = holders(&slots_dir(), cfg.slots.max(1))?;
    if json_out {
        let v = json!({
            "slots": cfg.slots.max(1),
            "running": hs.iter().map(|h| json!({"slot": h.slot, "pid": h.pid, "since": h.since, "cwd": h.cwd, "cmd": h.cmd})).collect::<Vec<_>>(),
            "memory": mem_json(&mem),
            "would_wait": hold_reason(&mem, cfg.min_free_percent),
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    println!("heavy slots: {} of {} in use; memory: {}", hs.len(), cfg.slots.max(1), mem_line(&mem));
    let now = crate::globalcfg::now_secs();
    for h in &hs {
        let age = h.since.map(|s| crate::disk::human_secs(now.saturating_sub(s))).unwrap_or_default();
        println!("  slot {}  pid {}  {age}  {}  ({})", h.slot, h.pid.unwrap_or(0), short(&h.cmd, 80), tilde(&h.cwd));
    }
    if let Some(why) = hold_reason(&mem, cfg.min_free_percent) {
        println!("a second job would wait now: {why}");
    }
    Ok(())
}

fn mem_json(m: &MemState) -> Value {
    json!({
        "pressure": m.level.map(level_name),
        "free_percent": m.free_percent,
        "swap_used": m.swap_used,
        "swap_total": m.swap_total,
        "ram": m.ram,
        "basis": if cfg!(target_os = "linux") { "host MemAvailable constrained by visible cgroup v2 memory limits; capacity-derived level, optional PSI" } else { "Darwin memory pressure and available memory" },
    })
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn tilde(p: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && p.starts_with(&h) => format!("~{}", &p[h.len()..]),
        _ => p.to_string(),
    }
}

// ---------------------------------------------------------------- setu mem

/// One process as `setu mem` sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub path: String,
    pub cwd: Option<PathBuf>,
    pub footprint: u64,
}

/// An agent CLI process (Claude Code, Codex). Claude Code's native binary is named after its
/// version (`~/.local/share/claude/versions/2.1.x`), so match the path, not the name.
pub fn is_agent(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    (path.contains("/claude/versions/") || name == "claude" || name == "codex") && !path.contains("/Claude.app/")
}

/// "Chat" for `/Applications/Chat.app/Contents/Frameworks/Chat Helper.app/...`: the outermost bundle.
pub fn app_name(path: &str) -> Option<String> {
    let i = path.find(".app/")?;
    let start = path[..i].rfind('/').map(|j| j + 1).unwrap_or(0);
    Some(path[start..i].to_string())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Group {
    pub name: String,
    pub footprint: u64,
    pub procs: usize,
    /// Largest process in the group: (name, footprint).
    pub top: Option<(String, u64)>,
}

impl Group {
    fn add(&mut self, p: &Proc) {
        self.footprint += p.footprint;
        self.procs += 1;
        let n = p.path.rsplit('/').next().unwrap_or(&p.path).to_string();
        if self.top.as_ref().is_none_or(|(_, f)| p.footprint > *f) {
            self.top = Some((n, p.footprint));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub sessions: Vec<Group>,
    pub worktrees: Vec<Group>,
    pub apps: Vec<Group>,
    pub other: u64,
    pub total: u64,
}

/// Each process counts once: inside an agent session's process tree first, else in the git
/// worktree holding its working directory, else in its app bundle, else "other".
/// `repo_of` maps a working directory to its worktree root.
pub fn partition(procs: &[Proc], repo_of: &mut dyn FnMut(&Path) -> Option<PathBuf>) -> Report {
    let by_pid: HashMap<i32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    // The session a process belongs to: its nearest agent ancestor whose parent is not an agent.
    let mut session_of: HashMap<i32, Option<i32>> = HashMap::new();
    fn root(pid: i32, by_pid: &HashMap<i32, &Proc>, memo: &mut HashMap<i32, Option<i32>>, depth: u32) -> Option<i32> {
        if let Some(r) = memo.get(&pid) {
            return *r;
        }
        let p = by_pid.get(&pid)?;
        let up = if p.ppid > 1 && p.ppid != pid && depth < 64 { root(p.ppid, by_pid, memo, depth + 1) } else { None };
        let r = up.or_else(|| is_agent(&p.path).then_some(pid));
        memo.insert(pid, r);
        r
    }
    let mut sessions: BTreeMap<i32, Group> = BTreeMap::new();
    let mut worktrees: BTreeMap<PathBuf, Group> = BTreeMap::new();
    let mut apps: BTreeMap<String, Group> = BTreeMap::new();
    let mut rep = Report::default();
    for p in procs {
        rep.total += p.footprint;
        if let Some(s) = root(p.pid, &by_pid, &mut session_of, 0) {
            let g = sessions.entry(s).or_default();
            if g.name.is_empty() {
                let r = by_pid[&s];
                g.name = format!("pid {s} in {}", r.cwd.as_deref().map(|c| tilde(&c.display().to_string())).unwrap_or_else(|| "?".into()));
            }
            g.add(p);
        } else if let Some(w) = p.cwd.as_deref().and_then(&mut *repo_of) {
            let g = worktrees.entry(w.clone()).or_default();
            g.name = tilde(&w.display().to_string());
            g.add(p);
        } else if let Some(a) = app_name(&p.path) {
            let g = apps.entry(a.clone()).or_default();
            g.name = a;
            g.add(p);
        } else {
            rep.other += p.footprint;
        }
    }
    let sorted = |v: Vec<Group>| {
        let mut v = v;
        v.sort_by_key(|g| std::cmp::Reverse(g.footprint));
        v
    };
    rep.sessions = sorted(sessions.into_values().collect());
    rep.worktrees = sorted(worktrees.into_values().collect());
    rep.apps = sorted(apps.into_values().collect());
    rep
}

/// The nearest ancestor of `dir` holding a `.git` entry, below `$HOME` (so a dotfiles repo in
/// `$HOME` does not swallow everything).
fn git_root(dir: &Path, cache: &mut HashMap<PathBuf, Option<PathBuf>>) -> Option<PathBuf> {
    if let Some(r) = cache.get(dir) {
        return r.clone();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let r = if home.as_deref() == Some(dir) || dir.parent().is_none() {
        None
    } else if dir.join(".git").exists() {
        Some(dir.to_path_buf())
    } else {
        dir.parent().and_then(|p| git_root(p, cache))
    };
    cache.insert(dir.to_path_buf(), r.clone());
    r
}

pub fn snapshot() -> Vec<Proc> {
    procinfo::all_pids()
        .into_iter()
        .filter_map(|pid| {
            let footprint = procinfo::footprint(pid)?;
            let ppid = procinfo::ident(pid).map(|i| i.ppid).unwrap_or(0);
            Some(Proc { pid, ppid, path: procinfo::exe_path(pid).unwrap_or_default(), cwd: procinfo::cwd(pid), footprint })
        })
        .collect()
}

pub fn mem_main(args: &[String]) -> Result<()> {
    let json_out = args.iter().any(|a| a == "--json");
    let all = args.iter().any(|a| a == "--all");
    if let Some(a) = args.iter().find(|a| *a != "--json" && *a != "--all") {
        bail!("unknown argument {a:?}; usage: setu mem [--all] [--json]");
    }
    let mem = mem_state();
    let mut cache = HashMap::new();
    let rep = partition(&snapshot(), &mut |d| git_root(d, &mut cache));
    if json_out {
        let g = |v: &[Group]| v.iter().map(|g| json!({"name": g.name, "footprint": g.footprint, "procs": g.procs, "top": g.top.as_ref().map(|(n, f)| json!({"name": n, "footprint": f}))})).collect::<Vec<_>>();
        let v = json!({"memory": mem_json(&mem), "total": rep.total, "sessions": g(&rep.sessions), "worktrees": g(&rep.worktrees), "apps": g(&rep.apps), "other": rep.other});
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    println!("memory: {}", mem_line(&mem));
    println!("{} of readable processes: {}", if cfg!(target_os = "linux") { "RSS (shared pages may count more than once)" } else { "footprint" }, human_bytes(rep.total));
    let n = if all { usize::MAX } else { 12 };
    let section = |title: &str, v: &[Group]| {
        let sum: u64 = v.iter().map(|g| g.footprint).sum();
        println!("\n{title} ({}, {}):", v.len(), human_bytes(sum));
        for g in v.iter().take(n) {
            let top = g.top.as_ref().filter(|_| g.procs > 1).map(|(t, f)| format!(", largest {t} {}", human_bytes(*f))).unwrap_or_default();
            println!("  {:>9}  {}  ({} procs{top})", human_bytes(g.footprint), g.name, g.procs);
        }
        if v.len() > n {
            println!("  … {} more (--all)", v.len() - n);
        }
    };
    section("agent sessions, with everything they started", &rep.sessions);
    section("git checkouts, processes working there outside agent sessions", &rep.worktrees);
    section("apps", &rep.apps);
    println!("\nother: {}", human_bytes(rep.other));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// True once `ok` holds, polling for up to 2 s. A released slot's flock lives on the open
    /// file description, so a test in another thread that forks before its child execs briefly
    /// holds it too (O_CLOEXEC acts at exec); checks right after a drop wait for that.
    fn soon(mut ok: impl FnMut() -> bool) -> bool {
        (0..100).any(|_| ok() || {
            std::thread::sleep(Duration::from_millis(20));
            false
        })
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("setu-heavy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    const CALM: MemState = MemState { level: Some(1), free_percent: Some(60), swap_used: Some(0), swap_total: Some(0), ram: None };

    #[test]
    fn only_a_job_on_the_same_slots_counts_as_nested() {
        let dir = Path::new("/home/a/.local/share/setu/heavy");
        let os = |s: &str| std::ffi::OsString::from(s);
        assert!(!nested_in(None, dir));
        assert!(nested_in(Some(&os("/home/a/.local/share/setu/heavy")), dir));
        // A sandbox (own SETU_HOME) inside a real job takes its own slots.
        assert!(!nested_in(Some(&os("/tmp/sandbox/home/heavy")), dir));
        // Values from 0.1.16 and older (slot index or "nested") still count.
        assert!(nested_in(Some(&os("0")), dir));
        assert!(nested_in(Some(&os("nested")), dir));
    }

    #[test]
    fn a_second_job_waits_under_pressure_or_low_free_memory() {
        assert_eq!(hold_reason(&CALM, 30), None);
        assert_eq!(hold_reason(&MemState { level: Some(2), ..CALM }, 30).as_deref(), Some("memory pressure is warning"));
        assert_eq!(hold_reason(&MemState { free_percent: Some(20), ..CALM }, 30).as_deref(), Some("only 20% of memory is free (need 30%)"));
        // Unknown readings keep a second job waiting.
        assert_eq!(hold_reason(&MemState::default(), 30).as_deref(), Some("memory pressure is unknown"));
        assert_eq!(hold_reason(&MemState { free_percent: None, ..CALM }, 30).as_deref(), Some("free memory is unknown"));
    }

    #[test]
    fn slots_cap_jobs_and_a_lone_job_always_starts() {
        let dir = tmp("slots");
        let cfg = HeavyCfg { slots: 2, min_free_percent: 30, wait_max: "1h".into() };
        let busy = MemState { level: Some(4), free_percent: Some(5), ..CALM };
        // Alone: starts even under critical pressure.
        let a = try_admit(&dir, &cfg, &busy).unwrap().expect("a lone job starts");
        // Second: waits under pressure, starts when calm.
        let why = try_admit(&dir, &cfg, &busy).unwrap().err().expect("waits");
        assert!(why.contains("1 heavy job(s) running") && why.contains("critical"), "{why}");
        let b = try_admit(&dir, &cfg, &CALM).unwrap().expect("starts when calm");
        assert_ne!(a.index, b.index);
        // Third: no slot at all.
        assert_eq!(try_admit(&dir, &cfg, &CALM).unwrap().err().as_deref(), Some("all heavy slots are busy (2)"));
        // A finished job frees its slot.
        drop(a);
        assert!(soon(|| try_admit(&dir, &cfg, &CALM).unwrap().is_ok()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn holders_report_who_runs_and_ignore_free_slots() {
        let dir = tmp("holders");
        let mut s = try_slot(&dir, 1).unwrap().unwrap();
        s.describe(&["bun".into(), "test".into()], Path::new("/w/x")).unwrap();
        let hs = holders(&dir, 2).unwrap();
        assert_eq!(hs.len(), 1);
        assert_eq!((hs[0].slot, hs[0].pid, hs[0].cwd.as_str(), hs[0].cmd.as_str()), (1, Some(std::process::id() as i32), "/w/x", "bun test"));
        drop(s);
        assert!(soon(|| holders(&dir, 2).unwrap().is_empty()), "the slot was not released");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shrinking_counts_old_high_slots_and_unknown_memory_blocks_concurrency() {
        let dir = tmp("resize");
        let high = try_slot(&dir, 7).unwrap().unwrap();
        let mut cfg = HeavyCfg { slots: 1, min_free_percent: 30, wait_max: "1h".into() };
        assert_eq!(holders(&dir, 1).unwrap()[0].slot, 7);
        assert!(try_admit(&dir, &cfg, &CALM).unwrap().is_err());
        cfg.slots = 2;
        assert!(try_admit(&dir, &cfg, &MemState::default()).unwrap().is_err());
        let low = try_admit(&dir, &cfg, &CALM).unwrap().ok().unwrap();
        assert_eq!(low.index, 0);
        assert!(try_admit(&dir, &cfg, &CALM).unwrap().is_err());
        drop((low, high));
        assert!(soon(|| holders(&dir, 1).unwrap().is_empty()));
        assert!(try_admit(&dir, &cfg, &MemState::default()).unwrap().is_ok(), "one lone job still starts");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn simultaneous_admissions_cannot_exceed_the_cap() {
        let dir = tmp("simultaneous");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let admitted: usize = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..8 {
                let (dir, barrier) = (dir.clone(), barrier.clone());
                workers.push(scope.spawn(move || {
                    let cfg = HeavyCfg { slots: 2, min_free_percent: 30, wait_max: "1h".into() };
                    let slot = try_admit(&dir, &cfg, &CALM).unwrap().ok();
                    barrier.wait();
                    usize::from(slot.is_some())
                }));
            }
            workers.into_iter().map(|w| w.join().unwrap()).sum()
        });
        assert_eq!(admitted, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn agents_and_app_bundles_are_recognised() {
        assert!(is_agent("/Users/u/.local/share/claude/versions/2.1.334"));
        assert!(is_agent("/opt/homebrew/bin/codex"));
        assert!(!is_agent("/Applications/Claude.app/Contents/MacOS/claude"));
        assert!(!is_agent("/usr/bin/node"));
        assert_eq!(app_name("/Applications/Chat.app/Contents/Frameworks/Chat Helper (Renderer).app/Contents/MacOS/x").as_deref(), Some("Chat"));
        assert_eq!(app_name("/usr/bin/git"), None);
    }

    #[test]
    fn each_process_counts_once_session_first_then_worktree_then_app() {
        let p = |pid, ppid, path: &str, cwd: Option<&str>, mb: u64| Proc { pid, ppid, path: path.into(), cwd: cwd.map(PathBuf::from), footprint: mb << 20 };
        let procs = vec![
            p(10, 1, "/h/.local/share/claude/versions/2.1.334", Some("/w/a"), 500),
            p(11, 10, "/usr/bin/node", Some("/w/a/apps"), 3000), // tsc started by the session
            p(12, 11, "/usr/bin/node", Some("/w/a"), 100),       // its child
            p(13, 10, "/h/.local/share/claude/versions/2.1.334", Some("/w/a"), 50), // a sub-agent: same session
            p(20, 1, "/usr/bin/node", Some("/w/b"), 2000),        // a dev server started outside any session
            p(30, 1, "/Applications/Browser.app/Contents/MacOS/Browser", Some("/"), 400),
            p(31, 30, "/Applications/Browser.app/Contents/Frameworks/Browser Helper.app/Contents/MacOS/Browser Helper", Some("/"), 600),
            p(40, 1, "/usr/sbin/somed", None, 7),
        ];
        let rep = partition(&procs, &mut |d: &Path| ["/w/a", "/w/b"].iter().map(PathBuf::from).find(|w| d.starts_with(w)));
        assert_eq!(rep.sessions.len(), 1);
        assert_eq!((rep.sessions[0].footprint >> 20, rep.sessions[0].procs), (3650, 4));
        assert_eq!(rep.sessions[0].top, Some(("node".into(), 3000 << 20)));
        assert_eq!(rep.worktrees.iter().map(|g| (g.name.clone(), g.footprint >> 20)).collect::<Vec<_>>(), vec![("/w/b".into(), 2000)]);
        assert_eq!(rep.apps.iter().map(|g| (g.name.clone(), g.footprint >> 20, g.procs)).collect::<Vec<_>>(), vec![("Browser".into(), 1000, 2)]);
        assert_eq!(rep.other >> 20, 7);
        assert_eq!(rep.total >> 20, 3650 + 2000 + 1000 + 7);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_reports_memory_state_and_this_process() {
        let m = mem_state();
        assert!(matches!(m.level, Some(1 | 2 | 4)), "{m:?}");
        assert!(m.free_percent.is_some_and(|f| f <= 100) && m.ram.is_some_and(|r| r > 0), "{m:?}");
        let me = std::process::id() as i32;
        assert!(snapshot().iter().any(|p| p.pid == me && p.footprint > 0));
    }
}

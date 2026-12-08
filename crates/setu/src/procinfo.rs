//! Process inspection: libproc on macOS, procfs on Linux. Unknown proof never authorizes cleanup.

use std::collections::BTreeSet;

pub fn alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    if sys::is_zombie(pid) { return false; }
    // SAFETY: signal 0 only checks existence/permission; no signal is delivered.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Pids in process group `pgid`.
pub fn group_pids(pgid: i32) -> Vec<i32> {
    sys::list(sys::PROC_PGRP_ONLY, pgid)
}

/// Direct children of `pid`.
pub fn children(pid: i32) -> Vec<i32> {
    sys::list(sys::PROC_PPID_ONLY, pid)
}

/// Kernel start time in microseconds since the epoch.
pub fn start_time(pid: i32) -> Option<u64> {
    sys::start_time(pid)
}

/// Physical footprint in bytes.
pub fn footprint(pid: i32) -> Option<u64> {
    sys::footprint(pid)
}

/// One process's cumulative counters, as the kernel reports them. CPU in nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub cpu_ns: u64,
    /// CPU of reaped children (and their reaped descendants).
    pub child_cpu_ns: u64,
    /// Physical footprint now, the figure Activity Monitor's Memory column shows.
    pub footprint: u64,
    pub disk_read: u64,
    pub disk_written: u64,
    pub energy_nj: u64,
}

/// CPU, memory, disk and energy counters of a process this user may read (macOS only: other
/// users' processes, and other platforms, give None).
pub fn usage(pid: i32) -> Option<Usage> {
    sys::usage(pid)
}

/// Group members plus all recursive descendants of each (catches children that left the group).
pub fn tree(pgid: i32) -> Vec<i32> {
    let mut seen: BTreeSet<i32> = BTreeSet::new();
    let mut stack: Vec<i32> = group_pids(pgid);
    while let Some(p) = stack.pop() {
        if p <= 0 || !seen.insert(p) {
            continue;
        }
        stack.extend(children(p));
    }
    seen.into_iter().collect()
}

pub fn tree_footprint(pgid: i32) -> u64 {
    tree(pgid).into_iter().filter_map(footprint).sum()
}

/// Current working directory of `pid` (None if gone or not permitted).
pub fn cwd(pid: i32) -> Option<std::path::PathBuf> {
    sys::cwd(pid)
}

/// TCP ports `pid` is listening on (IPv4 or IPv6), read from its sockets via libproc.
pub fn listening_ports(pid: i32) -> Vec<u16> {
    sys::listening_ports(pid)
}

/// A process whose cwd is inside `worktree` and that listens on `port`: (pid, start time).
/// This is the proof that a busy port belongs to that worktree's own dev server.
pub fn external_listener(worktree: &std::path::Path, port: u16) -> Option<(i32, u64)> {
    external_listeners(&[(worktree.to_path_buf(), port)]).pop().flatten()
}

/// `external_listener` for several (worktree, port) pairs with one scan of the process table.
pub fn external_listeners(wanted: &[(std::path::PathBuf, u16)]) -> Vec<Option<(i32, u64)>> {
    let me = std::process::id() as i32;
    let dirs: Vec<std::path::PathBuf> = wanted.iter().map(|(d, _)| std::fs::canonicalize(d).unwrap_or_else(|_| d.clone())).collect();
    let mut found: Vec<Option<(i32, u64)>> = vec![None; wanted.len()];
    for pid in all_pids() {
        if pid == me {
            continue;
        }
        let Some(c) = cwd(pid) else { continue };
        let hits: Vec<usize> = (0..wanted.len()).filter(|i| found[*i].is_none() && c.starts_with(&dirs[*i])).collect();
        if hits.is_empty() {
            continue;
        }
        let ports = listening_ports(pid);
        for i in hits {
            if ports.contains(&wanted[i].1) {
                found[i] = start_time(pid).map(|st| (pid, st));
            }
        }
    }
    found
}

/// Re-prove, right now, that this exact process incarnation still listens on `port` with its
/// cwd inside `worktree`.
pub fn listener_still_belongs(pid: i32, start: u64, worktree: &std::path::Path, port: u16) -> bool {
    let dir = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    start_time(pid) == Some(start) && cwd(pid).is_some_and(|c| c.starts_with(&dir)) && listening_ports(pid).contains(&port)
}

/// Parent, process group and start time of `pid`, from one libproc call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ident {
    pub ppid: i32,
    pub pgid: i32,
    pub start: u64,
}

pub fn ident(pid: i32) -> Option<Ident> {
    sys::ident(pid)
}

/// Executable name (basename of the path, a login shell's leading `-` removed).
pub fn exe_name(pid: i32) -> Option<String> {
    sys::exe_name(pid)
}

/// Full executable path (`proc_pidpath`).
pub fn exe_path(pid: i32) -> Option<String> {
    sys::exe_path(pid)
}

/// The process's arguments, `argv[0]` first. None when they cannot be read (another user's
/// process, or one that already exited).
pub fn args(pid: i32) -> Option<Vec<String>> {
    sys::args(pid)
}

/// Arguments from a `KERN_PROCARGS2` reply: `argc` (native i32), the executable path, NUL
/// padding, then `argc` NUL-terminated arguments. None if the buffer is cut short.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let argc = usize::try_from(i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?)).ok()?;
    let mut rest = buf.get(4..)?;
    // The executable path, then the NULs that align the argument area.
    let path_end = rest.iter().position(|b| *b == 0)?;
    rest = &rest[path_end..];
    let start = rest.iter().position(|b| *b != 0)?;
    rest = &rest[start..];
    let mut out = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = rest.iter().position(|b| *b == 0)?;
        out.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    Some(out)
}

/// Shells and login programs are never treated as v1 dev servers or sidecars.
pub fn is_shell_name(n: &str) -> bool {
    matches!(n.trim_start_matches('-'), "zsh" | "bash" | "sh" | "dash" | "ash" | "ksh" | "mksh" | "fish" | "login")
}

/// What a v1 run left running: the listener, the process group it leads (when provable) and
/// the other v1 groups (sidecars) started from the same worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V1Found {
    pub listener: Option<(i32, u64)>,
    /// (leader pid, start time) of the listener's group.
    pub leader: Option<(i32, u64)>,
    /// (leader pid, start time) of every sidecar group.
    pub sidecars: Vec<(i32, u64)>,
}

fn orphaned(ppid: i32, portal: Option<i32>) -> bool {
    ppid == 1 || portal == Some(ppid)
}

/// Detect, with one scan of the process table, the v1 groups of every (worktree, port) pair.
/// A group qualifies when its leader (pgid == pid) has its cwd inside the worktree and was
/// orphaned (ppid 1, or `portal`). Shells never qualify; sidecars exclude `git`.
pub fn v1_groups(wanted: &[(std::path::PathBuf, u16)], portal: Option<i32>) -> Vec<V1Found> {
    let me = std::process::id() as i32;
    let dirs: Vec<std::path::PathBuf> = wanted.iter().map(|(d, _)| std::fs::canonicalize(d).unwrap_or_else(|_| d.clone())).collect();
    let mut found: Vec<V1Found> = vec![V1Found::default(); wanted.len()];
    // per wanted index: (pid, ident) of every process whose cwd is inside the worktree
    let mut cands: Vec<Vec<(i32, Ident)>> = vec![Vec::new(); wanted.len()];
    let mut listener_pgid: Vec<Option<i32>> = vec![None; wanted.len()];
    for pid in all_pids() {
        if pid == me {
            continue;
        }
        let Some(c) = cwd(pid) else { continue };
        let hits: Vec<usize> = (0..wanted.len()).filter(|i| c.starts_with(&dirs[*i])).collect();
        if hits.is_empty() {
            continue;
        }
        let Some(id) = ident(pid) else { continue };
        let ports = listening_ports(pid);
        for i in hits {
            cands[i].push((pid, id));
            if found[i].listener.is_none() && ports.contains(&wanted[i].1) {
                found[i].listener = Some((pid, id.start));
                listener_pgid[i] = Some(id.pgid);
            }
        }
    }
    for i in 0..wanted.len() {
        if found[i].listener.is_none() {
            continue;
        }
        let qualifies = |pid: i32, id: &Ident| id.pgid == pid && orphaned(id.ppid, portal) && !exe_name(pid).is_some_and(|n| is_shell_name(&n));
        if let Some(g) = listener_pgid[i] {
            if let Some((pid, id)) = cands[i].iter().find(|(p, _)| *p == g) {
                if qualifies(*pid, id) {
                    found[i].leader = Some((*pid, id.start));
                }
            }
        }
        let lead = found[i].leader.map(|l| l.0);
        for (pid, id) in &cands[i] {
            if Some(*pid) == lead || !qualifies(*pid, id) {
                continue;
            }
            if exe_name(*pid).as_deref() == Some("git") {
                continue;
            }
            found[i].sidecars.push((*pid, id.start));
        }
    }
    found
}

/// `v1_groups` for a single run.
pub fn v1_group(worktree: &std::path::Path, port: u16, portal: Option<i32>) -> V1Found {
    v1_groups(&[(worktree.to_path_buf(), port)], portal).pop().unwrap_or_default()
}

/// Re-prove, right now, that `pid` is still the same incarnation, still leads its own process
/// group, still has its cwd inside `worktree`, and is not a shell.
pub fn group_leader_still_belongs(pid: i32, start: u64, worktree: &std::path::Path) -> bool {
    let dir = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    ident(pid).is_some_and(|i| i.start == start && i.pgid == pid)
        && cwd(pid).is_some_and(|c| c.starts_with(&dir))
        && !exe_name(pid).is_some_and(|n| is_shell_name(&n))
}

/// `pid` and every recursive descendant.
pub fn descendants(pid: i32) -> Vec<i32> {
    let mut seen: BTreeSet<i32> = BTreeSet::new();
    let mut stack = vec![pid];
    while let Some(p) = stack.pop() {
        if p <= 0 || !seen.insert(p) {
            continue;
        }
        stack.extend(children(p));
    }
    seen.into_iter().collect()
}

/// Every pid libproc will list.
pub fn all_pids() -> Vec<i32> {
    sys::all_pids()
}

/// Pids whose cwd is `dir` or inside it (path-component prefix). Unreadable processes are skipped.
pub fn pids_with_cwd_under(dir: &std::path::Path) -> Vec<i32> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    all_pids()
        .into_iter()
        .filter(|p| cwd(*p).is_some_and(|c| c.starts_with(&dir)))
        .collect()
}

/// Destructive callers must distinguish an empty scan from unavailable evidence.
pub fn checked_pids_with_cwd_under(dir: &std::path::Path) -> Result<Vec<i32>, String> {
    #[cfg(target_os = "linux")]
    { sys::checked_cwds(std::path::Path::new("/proc"), dir) }
    #[cfg(target_os = "macos")]
    { Ok(pids_with_cwd_under(dir)) }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { let _ = dir; Err("process inspection is unavailable on this platform".into()) }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::c_void;

    pub const PROC_PGRP_ONLY: u32 = 2;
    pub const PROC_PPID_ONLY: u32 = 6;

    pub fn list(kind: u32, arg: i32) -> Vec<i32> {
        if arg <= 0 {
            return Vec::new();
        }
        // SAFETY: a null buffer asks libproc for the required size in bytes.
        let need = unsafe { libc::proc_listpids(kind, arg as u32, std::ptr::null_mut(), 0) };
        if need <= 0 {
            return Vec::new();
        }
        // Slack for processes spawned between the two calls.
        let mut buf: Vec<i32> = vec![0; need as usize / 4 + 32];
        // SAFETY: buf is valid for buf.len()*4 writable bytes.
        let got = unsafe {
            libc::proc_listpids(kind, arg as u32, buf.as_mut_ptr() as *mut c_void, (buf.len() * 4) as i32)
        };
        if got <= 0 {
            return Vec::new();
        }
        buf.truncate(got as usize / 4);
        buf.retain(|p| *p != 0);
        buf
    }

    pub fn start_time(pid: i32) -> Option<u64> {
        // SAFETY: proc_bsdinfo is plain data; all-zero is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: info is a writable buffer of `size` bytes.
        let r = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut c_void, size)
        };
        if r != size {
            return None;
        }
        Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }

    pub fn ident(pid: i32) -> Option<super::Ident> {
        // SAFETY: proc_bsdinfo is plain data; all-zero is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: info is a writable buffer of `size` bytes.
        let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut c_void, size) };
        if r != size {
            return None;
        }
        Some(super::Ident { ppid: info.pbi_ppid as i32, pgid: info.pbi_pgid as i32, start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec })
    }

    pub fn exe_path(pid: i32) -> Option<String> {
        let mut buf = [0u8; 4096];
        // SAFETY: buf is writable for its length.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&buf[..n as usize]).to_string())
    }

    pub fn exe_name(pid: i32) -> Option<String> {
        let path = exe_path(pid)?;
        Some(path.rsplit('/').next().unwrap_or(&path).trim_start_matches('-').to_string())
    }

    pub fn args(pid: i32) -> Option<Vec<String>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size: libc::size_t = 0;
        // SAFETY: a null buffer asks the kernel for the size it needs.
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) } != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size];
        // SAFETY: buf is writable for `size` bytes, which the kernel updates to the bytes written.
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr() as *mut c_void, &mut size, std::ptr::null_mut(), 0) } != 0 {
            return None;
        }
        super::parse_procargs2(&buf[..size.min(buf.len())])
    }

    pub fn cwd(pid: i32) -> Option<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: proc_vnodepathinfo is plain data; all-zero is valid.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        // SAFETY: info is a writable buffer of `size` bytes.
        let r = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, &mut info as *mut _ as *mut c_void, size)
        };
        if r != size {
            return None;
        }
        // vip_path is declared as [[c_char; 32]; 32] (a MAXPATHLEN=1024 byte block) in libc.
        // SAFETY: the array is 1024 contiguous bytes.
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(info.pvi_cdir.vip_path.as_ptr() as *const u8, 1024) };
        let n = bytes.iter().position(|b| *b == 0)?;
        if n == 0 {
            return None;
        }
        Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..n])))
    }

    /// Listening TCP ports of `pid`. Reads `socket_fdinfo` by its documented layout
    /// (sys/proc_info.h), offsets counted from the start of the struct (24-byte proc_fileinfo
    /// header included, checked against a real listener by a test): `soi_family` at +184,
    /// `soi_kind` at +256 and, for a TCP socket, `insi_lport` at +268 and `tcpsi_state` at +344.
    pub fn listening_ports(pid: i32) -> Vec<u16> {
        const PROC_PIDFDSOCKETINFO: i32 = 3;
        const HDR: usize = 24;
        const SOCKINFO_TCP: i32 = 2;
        const TSI_S_LISTEN: i32 = 1;
        // SAFETY: a null buffer asks libproc for the required size in bytes.
        let need = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if need <= 0 {
            return Vec::new();
        }
        let n = need as usize / std::mem::size_of::<libc::proc_fdinfo>() + 16;
        // SAFETY: proc_fdinfo is plain data.
        let mut fds: Vec<libc::proc_fdinfo> = vec![unsafe { std::mem::zeroed() }; n];
        // SAFETY: fds is writable for the byte length given.
        let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr() as *mut c_void, (n * std::mem::size_of::<libc::proc_fdinfo>()) as i32) };
        if got <= 0 {
            return Vec::new();
        }
        fds.truncate(got as usize / std::mem::size_of::<libc::proc_fdinfo>());
        let rd32 = |b: &[u8], off: usize| i32::from_ne_bytes(b[off..off + 4].try_into().unwrap_or([0; 4]));
        let mut ports = Vec::new();
        for fd in fds.iter().filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32) {
            let mut buf = [0u8; 1024];
            // SAFETY: buf is writable for 1024 bytes.
            let r = unsafe { libc::proc_pidfdinfo(pid, fd.proc_fd, PROC_PIDFDSOCKETINFO, buf.as_mut_ptr() as *mut c_void, buf.len() as i32) };
            if r < 348 {
                continue;
            }
            let _ = HDR;
            let (family, kind, lport, state) = (rd32(&buf, 184), rd32(&buf, 256), rd32(&buf, 268), rd32(&buf, 344));
            if kind == SOCKINFO_TCP && state == TSI_S_LISTEN && (family == libc::AF_INET || family == libc::AF_INET6) {
                // insi_lport is a network-order port held in an int.
                let port = u16::from_be((lport & 0xffff) as u16);
                if port != 0 {
                    ports.push(port);
                }
            }
        }
        ports
    }

    pub fn all_pids() -> Vec<i32> {
        // Unlike proc_listpids (which returns bytes), proc_listallpids returns a PID COUNT,
        // both for the size probe and the filled call. Getting this wrong kept ~1/10 of PIDs
        // and let "is anything running in this worktree?" miss live processes.
        // SAFETY: a null buffer asks libproc for the current number of PIDs.
        let need = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if need <= 0 {
            return Vec::new();
        }
        let mut buf: Vec<i32> = vec![0; need as usize + 256];
        // SAFETY: buf is valid for buf.len()*4 writable bytes.
        let got = unsafe {
            libc::proc_listallpids(buf.as_mut_ptr() as *mut c_void, (buf.len() * std::mem::size_of::<i32>()) as i32)
        };
        if got <= 0 {
            return Vec::new();
        }
        buf.truncate((got as usize).min(buf.len()));
        buf.retain(|p| *p > 0);
        buf
    }

    /// `struct rusage_info_v6` from `<sys/resource.h>`: the 16-byte uuid, then 56 u64 fields
    /// (50 named, 6 reserved). The kernel writes the whole struct for `RUSAGE_INFO_V6`, so the
    /// size must match exactly; a test checks it against the header's 464 bytes.
    #[repr(C)]
    pub struct RusageInfoV6 {
        pub uuid: [u8; 16],
        pub f: [u64; 56],
    }
    pub const RUSAGE_INFO_V6: i32 = 6;
    // Field indexes into `f`, in header order.
    pub const RI_USER_TIME: usize = 0;
    pub const RI_SYSTEM_TIME: usize = 1;
    pub const RI_PHYS_FOOTPRINT: usize = 7;
    pub const RI_CHILD_USER_TIME: usize = 10;
    pub const RI_CHILD_SYSTEM_TIME: usize = 11;
    pub const RI_DISKIO_BYTESREAD: usize = 16;
    pub const RI_DISKIO_BYTESWRITTEN: usize = 17;
    pub const RI_ENERGY_NJ: usize = 40;

    /// Mach time units to nanoseconds: rusage CPU times are in mach units, which are not
    /// nanoseconds on Apple silicon (125/3 per unit).
    // libc marks mach_timebase_info deprecated in favour of another crate; it is the same call.
    #[allow(deprecated)]
    fn mach_to_ns(t: u64) -> u64 {
        static TB: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
        let (n, d) = *TB.get_or_init(|| {
            let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
            // SAFETY: tb is a writable mach_timebase_info.
            let ok = unsafe { libc::mach_timebase_info(&mut tb) } == 0 && tb.denom != 0;
            if ok { (tb.numer as u64, tb.denom as u64) } else { (1, 1) }
        });
        ((t as u128) * (n as u128) / (d as u128)) as u64
    }

    pub fn usage(pid: i32) -> Option<super::Usage> {
        // SAFETY: RusageInfoV6 is plain data; all-zero is valid.
        let mut info: RusageInfoV6 = unsafe { std::mem::zeroed() };
        // SAFETY: info is a writable buffer the size of rusage_info_v6, which flavor V6 fills.
        let r = unsafe { libc::proc_pid_rusage(pid, RUSAGE_INFO_V6, &mut info as *mut _ as *mut libc::rusage_info_t) };
        if r != 0 {
            return None;
        }
        let f = &info.f;
        Some(super::Usage {
            cpu_ns: mach_to_ns(f[RI_USER_TIME].saturating_add(f[RI_SYSTEM_TIME])),
            child_cpu_ns: mach_to_ns(f[RI_CHILD_USER_TIME].saturating_add(f[RI_CHILD_SYSTEM_TIME])),
            footprint: f[RI_PHYS_FOOTPRINT],
            disk_read: f[RI_DISKIO_BYTESREAD],
            disk_written: f[RI_DISKIO_BYTESWRITTEN],
            energy_nj: f[RI_ENERGY_NJ],
        })
    }

    pub fn footprint(pid: i32) -> Option<u64> {
        // SAFETY: rusage_info_v4 is plain data; all-zero is valid.
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: the C parameter is declared `rusage_info_t *` but is a pointer to the
        // caller's flavor-sized struct; info is writable and outlives the call.
        let r = unsafe {
            libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t)
        };
        if r != 0 {
            return None;
        }
        Some(info.ri_phys_footprint)
    }
}

#[cfg(target_os = "linux")]
#[path = "procinfo_linux.rs"]
mod sys;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod sys {
    pub const PROC_PGRP_ONLY: u32 = 2;
    pub const PROC_PPID_ONLY: u32 = 6;
    pub fn list(_kind: u32, _arg: i32) -> Vec<i32> {
        Vec::new()
    }
    pub fn start_time(_pid: i32) -> Option<u64> {
        None
    }
    pub fn cwd(_pid: i32) -> Option<std::path::PathBuf> {
        None
    }
    pub fn ident(_pid: i32) -> Option<super::Ident> {
        None
    }
    pub fn exe_path(_pid: i32) -> Option<String> {
        None
    }
    pub fn exe_name(_pid: i32) -> Option<String> {
        None
    }
    pub fn args(_pid: i32) -> Option<Vec<String>> {
        None
    }
    pub fn all_pids() -> Vec<i32> {
        Vec::new()
    }
    pub fn listening_ports(_pid: i32) -> Vec<u16> {
        Vec::new()
    }
    pub fn footprint(_pid: i32) -> Option<u64> {
        None
    }
    pub fn usage(_pid: i32) -> Option<super::Usage> {
        None
    }
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod tests {
    /// The struct handed to the kernel must be exactly `rusage_info_v6` (464 bytes in the macOS
    /// SDK), with `ri_energy_nj` at byte 336.
    #[test]
    fn rusage_v6_layout_matches_the_sdk() {
        assert_eq!(std::mem::size_of::<super::sys::RusageInfoV6>(), 464);
        assert_eq!(16 + super::sys::RI_ENERGY_NJ * 8, 336);
    }

    /// CPU time comes back in nanoseconds (rusage reports mach units), matching getrusage.
    #[test]
    fn usage_of_self_agrees_with_getrusage() {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
        let mut x: u64 = 0;
        while std::time::Instant::now() < until {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        }
        assert!(x != 7);
        let u = super::usage(std::process::id() as i32).expect("own process is readable");
        // SAFETY: plain getrusage into a zeroed struct.
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) }, 0);
        let tv = |t: libc::timeval| t.tv_sec as u64 * 1_000_000_000 + t.tv_usec as u64 * 1_000;
        let want = tv(ru.ru_utime) + tv(ru.ru_stime);
        assert!(u.cpu_ns >= 250_000_000, "{} ns", u.cpu_ns);
        let ratio = u.cpu_ns as f64 / want as f64;
        assert!((0.8..1.25).contains(&ratio), "rusage {} ns vs getrusage {} ns", u.cpu_ns, want);
        assert!(u.footprint > 0);
        assert!(super::usage(1).is_none(), "launchd belongs to root");
    }

    use super::*;

    #[test]
    fn self_info() {
        let me = std::process::id() as i32;
        assert!(alive(me));
        assert!(start_time(me).is_some());
        assert!(footprint(me).unwrap() > 0);
        assert!(tree_footprint(unsafe { libc::getpgid(0) }) > 0);
        assert!(!alive(i32::MAX));
    }

    #[test]
    fn cwd_of_spawned_child() {
        let dir = std::env::temp_dir().join(format!("setu-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&dir).spawn().unwrap();
        let pid = child.id() as i32;
        let got = cwd(pid);
        let under = pids_with_cwd_under(&dir);
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, Some(canon));
        assert!(under.contains(&pid));
        assert!(all_pids().contains(&pid) || !alive(pid));
    }
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod listener_tests {
    use super::*;

    #[test]
    fn a_listener_in_a_directory_is_found_by_port_and_cwd_and_a_stranger_is_not() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let me = std::process::id() as i32;
        assert!(listening_ports(me).contains(&port), "own listener must be visible");
        // a child server started in a directory
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("setu-listen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let free = {
            let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            t.local_addr().unwrap().port()
        };
        let mut child = std::process::Command::new("python3").args(["-m", "http.server", &free.to_string(), "--bind", "127.0.0.1"]).current_dir(&dir).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let pid = child.id() as i32;
        let mut found = None;
        for _ in 0..100 {
            found = external_listener(&dir, free);
            if found.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let elsewhere = external_listener(&std::env::temp_dir().join("setu-listen-nowhere"), free);
        let wrong_port = external_listener(&dir, free.wrapping_add(1).max(1025));
        let proof = found.map(|(p, st)| listener_still_belongs(p, st, &dir, free));
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found.map(|f| f.0), Some(pid));
        assert_eq!(proof, Some(true));
        assert!(elsewhere.is_none(), "cwd outside the worktree is not proof");
        assert!(wrong_port.is_none() || wrong_port.map(|f| f.0) != Some(pid) || free.wrapping_add(1) == free);
        drop(l);
    }
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod all_pids_count_tests {
    #[test]
    fn all_pids_sees_every_process() {
        let ours = super::all_pids();
        let ps = std::process::Command::new("ps").arg("-A").arg("-o").arg("pid=").output().unwrap();
        let ps_count = String::from_utf8_lossy(&ps.stdout).lines().filter(|l| !l.trim().is_empty()).count();
        // Processes come and go between the two reads; allow a small difference only.
        assert!(ours.len() * 10 >= ps_count * 9, "all_pids saw {} of {} processes", ours.len(), ps_count);
        assert!(ours.contains(&(std::process::id() as i32)));
        assert!(ours.contains(&1));
    }
}

#[cfg(test)]
mod args_tests {
    use super::*;

    fn reply(argc: i32, path: &str, pad: usize, args: &[&str], env: &[&str]) -> Vec<u8> {
        let mut b = argc.to_ne_bytes().to_vec();
        b.extend_from_slice(path.as_bytes());
        b.extend(std::iter::repeat_n(0u8, 1 + pad));
        for a in args.iter().chain(env) {
            b.extend_from_slice(a.as_bytes());
            b.push(0);
        }
        b
    }

    #[test]
    fn procargs2_reply_yields_exactly_argc_arguments() {
        let r = reply(3, "/opt/bin/bun", 5, &["bunx", "tsc", "--noEmit"], &["HOME=/x", "PATH=/y"]);
        assert_eq!(parse_procargs2(&r), Some(vec!["bunx".into(), "tsc".into(), "--noEmit".into()]), "environment after argv is ignored");
        assert_eq!(parse_procargs2(&reply(1, "/b", 0, &["bun"], &[])), Some(vec!["bun".into()]));
        // Cut short: an argument without its NUL, or no arguments at all.
        let mut cut = reply(2, "/b", 2, &["bun", "install"], &[]);
        cut.pop();
        assert_eq!(parse_procargs2(&cut), None);
        assert_eq!(parse_procargs2(&[1, 0]), None);
        assert_eq!(parse_procargs2(&reply(-1, "/b", 0, &[], &[])), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn reads_a_live_child_process_arguments() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let got = (0..50).find_map(|_| {
            let a = args(child.id() as i32).filter(|a| a.len() == 2);
            if a.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            a
        });
        let _ = child.kill();
        let _ = child.wait();
        let got = got.expect("arguments of our own child");
        assert!(got[0].ends_with("sleep") && got[1] == "30", "{got:?}");
    }
}

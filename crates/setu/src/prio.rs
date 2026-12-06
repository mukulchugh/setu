//! Priority for the daemon's own chores.
//!
//! launchd runs the daemon as `Interactive` (see `setup::plist`), because most of what it does is
//! work the user is waiting on: the proxy and DNS in front of every dev server, the dev servers
//! and setup steps it starts, and the app's requests. Its own chores (the hourly disk clean and
//! auto-removal, the daily `brew upgrade`, emptying the worktree trash, updating Setu.app) should
//! not compete with that, so they run here at macOS background priority: scheduling priority 4
//! instead of 31, and throttled disk I/O.
//!
//! macOS sets that per thread, and neither new threads nor child processes inherit it, so:
//! - `spawn` and `spawn_blocking` run a chore on the chores runtime, whose threads are all lowered;
//! - a thread a chore starts itself calls `chore_thread` (or `follow`) first;
//! - `lower_child` makes a process a chore thread starts lower itself before it runs.

use std::cell::Cell;
use std::future::Future;
use std::sync::OnceLock;

thread_local! {
    static CHORE: Cell<bool> = const { Cell::new(false) };
}

/// Mark the calling thread as a chore thread and move it to background priority.
pub fn chore_thread() {
    CHORE.with(|c| c.set(true));
    #[cfg(target_os = "macos")]
    // SAFETY: setpriority only reads its integer arguments; who = 0 is the calling thread.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG);
    }
}

/// Whether the calling thread runs a chore.
pub fn is_chore() -> bool {
    CHORE.with(Cell::get)
}

/// For a thread started by `parent_was_chore`'s thread: lower it too. Use as
/// `let chore = prio::is_chore(); spawn(move || { prio::follow(chore); ... })`.
pub fn follow(parent_was_chore: bool) {
    if parent_was_chore {
        chore_thread();
    }
}

/// When called on a chore thread, the process `cmd` starts moves itself to background priority
/// before it runs. Elsewhere `cmd` is left alone, so dev servers and setup steps stay at normal
/// priority.
pub fn lower_child(cmd: &mut std::process::Command) {
    if !is_chore() {
        return;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cmd;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setpriority is async-signal-safe and the closure touches no other state.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG);
                Ok(())
            });
        }
    }
}

/// The chores runtime: one thread drives its tasks and its blocking pool runs their blocking
/// work, all at background priority. `None` when it could not be started; chores then run where
/// they were started, at normal priority.
fn chores() -> Option<&'static tokio::runtime::Handle> {
    static HANDLE: OnceLock<Option<tokio::runtime::Handle>> = OnceLock::new();
    HANDLE
        .get_or_init(|| {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().thread_name("setu-chore").on_thread_start(chore_thread).build() {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("setu: chores run at normal priority: cannot start their runtime: {e}");
                    return None;
                }
            };
            let handle = rt.handle().clone();
            let driver = std::thread::Builder::new().name("setu-chores".into()).spawn(move || {
                chore_thread();
                rt.block_on(std::future::pending::<()>());
            });
            match driver {
                Ok(_) => Some(handle),
                Err(e) => {
                    eprintln!("setu: chores run at normal priority: cannot start their thread: {e}");
                    None
                }
            }
        })
        .as_ref()
}

/// Run a chore's future on the chores runtime.
pub fn spawn<F>(f: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match chores() {
        Some(h) => h.spawn(f),
        None => tokio::spawn(f),
    }
}

/// Run a chore's blocking work on the chores runtime's blocking pool.
pub fn spawn_blocking<F, R>(f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    match chores() {
        Some(h) => h.spawn_blocking(f),
        None => tokio::task::spawn_blocking(f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scheduling priority of a process, as `ps` shows it (4 in the background, 31 by default).
    #[cfg(target_os = "macos")]
    fn pri_of_process(pid: u32) -> i32 {
        let out = std::process::Command::new("ps").args(["-o", "pri=", "-p", &pid.to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    }

    #[cfg(target_os = "macos")]
    fn darwin_bg(which: libc::c_int, who: libc::id_t) -> bool {
        // SAFETY: getpriority only reads its integer arguments.
        unsafe { libc::getpriority(which, who) == 1 }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_chore_thread_is_background_and_so_are_the_processes_it_starts() {
        std::thread::spawn(|| {
            assert!(!is_chore() && !darwin_bg(libc::PRIO_DARWIN_THREAD, 0));
            let mut plain = std::process::Command::new("sleep");
            plain.arg("5");
            lower_child(&mut plain);
            let mut plain = plain.spawn().unwrap();
            chore_thread();
            assert!(is_chore() && darwin_bg(libc::PRIO_DARWIN_THREAD, 0), "the thread is background");
            let mut low = std::process::Command::new("sleep");
            low.arg("5");
            lower_child(&mut low);
            let mut low = low.spawn().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            let (p, l) = (pri_of_process(plain.id()), pri_of_process(low.id()));
            let _ = (plain.kill(), low.kill(), plain.wait(), low.wait());
            assert!(p > 4, "a process started outside a chore keeps normal priority ({p})");
            assert_eq!(l, 4, "a process a chore starts runs at background priority");
        })
        .join()
        .unwrap();
        assert!(!is_chore(), "only the thread that asked is a chore thread");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chores_runtime_tasks_and_blocking_work_run_in_the_background() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let task = spawn(async { (is_chore(), darwin_bg(libc::PRIO_DARWIN_THREAD, 0)) }).await.unwrap();
            let blocking = spawn_blocking(|| (is_chore(), darwin_bg(libc::PRIO_DARWIN_THREAD, 0))).await.unwrap();
            assert_eq!((task, blocking), ((true, true), (true, true)));
            assert!(!is_chore() && !darwin_bg(libc::PRIO_DARWIN_THREAD, 0), "the caller's thread is untouched");
        });
    }

    #[test]
    fn follow_lowers_a_thread_only_for_a_chore() {
        let got = std::thread::spawn(|| {
            follow(false);
            let plain = is_chore();
            follow(true);
            (plain, is_chore())
        })
        .join()
        .unwrap();
        assert_eq!(got, (false, true));
    }
}

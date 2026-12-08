//! Running commands with a timeout and cooperative cancellation, and git on top of it.

use super::*;

/// Three outcomes: ok, failed (a definite non-zero exit), unknown (timeout or could not run).
#[derive(Debug)]
pub enum ExecError {
    Failed { code: Option<i32>, stderr: String },
    Unknown(String),
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecError::Failed { code, stderr } => write!(f, "exit {}: {}", code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()), stderr.trim()),
            ExecError::Unknown(m) => write!(f, "outcome unknown: {m}"),
        }
    }
}

impl std::error::Error for ExecError {}

impl ExecError {
    #[cfg(test)] // only tests use it
    pub fn is_unknown(&self) -> bool {
        matches!(self, ExecError::Unknown(_))
    }
}

pub struct Out {
    pub stdout: Vec<u8>,
}

impl Out {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Run `cmd` with piped output and a deadline. The child leads its own process group, so a
/// timeout kills it and everything it spawned.
pub fn exec(mut cmd: Command, timeout: Duration) -> std::result::Result<Out, ExecError> {
    if crate::evaluation::stopped() {
        return Err(ExecError::Unknown("evaluation cancelled or budget exhausted".into()));
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    crate::prio::lower_child(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| ExecError::Unknown(format!("could not run {:?}: {e}", cmd.get_program())))?;
    let drain = |s: Option<Box<dyn Read + Send>>| {
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let b = buf.clone();
        std::thread::spawn(move || {
            if let Some(mut s) = s {
                let mut chunk = [0u8; 8192];
                while let Ok(n) = s.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    b.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..n]);
                }
            }
            let _ = done_tx.send(());
        });
        (buf, done_rx)
    };
    let (out_buf, out_done) = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let (err_buf, err_done) = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if Instant::now() >= deadline || crate::evaluation::stopped() => {
                // SAFETY: killpg on the group we created with process_group(0).
                unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                break Err(if crate::evaluation::stopped() { "evaluation cancelled or budget exhausted".into() } else { format!("timed out after {}s", timeout.as_secs()) });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(8)),
            Err(e) => break Err(format!("waiting failed: {e}")),
        }
    };
    // The child is gone. A background descendant may still hold the pipes open, so draining
    // is bounded: the deadline applies to the output too (review #19).
    let drain_until = std::cmp::min(deadline.max(Instant::now()), Instant::now() + DRAIN_GRACE);
    for done in [&out_done, &err_done] {
        let _ = done.recv_timeout(drain_until.saturating_duration_since(Instant::now()));
    }
    let stdout = out_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let stderr = String::from_utf8_lossy(&err_buf.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
    match status {
        Ok(st) if st.success() => Ok(Out { stdout }),
        Ok(st) => Err(ExecError::Failed { code: st.code(), stderr }),
        Err(m) => Err(ExecError::Unknown(m)),
    }
}

pub(super) fn git_cmd(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    crate::repository::isolate_git_environment(&mut c);
    // Setu's own git calls never start background maintenance: `git fetch`/`commit` otherwise leave
    // a detached `git maintenance run --auto --detach` whose cwd is the worktree, which the
    // "processes" guard then counts as a live process in it (the suite's flaky failure).
    c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]).arg("-C").arg(dir).args(args);
    c
}

/// `git -C dir args...` with a timeout.
pub fn git(dir: &Path, args: &[&str], timeout: Duration) -> std::result::Result<Out, ExecError> {
    exec(git_cmd(dir, args), timeout)
}

pub(super) fn git_ok(dir: &Path, args: &[&str]) -> Result<Out> {
    git(dir, args, crate::settings::git_quick_timeout()).map_err(|e| anyhow!("git {}: {e}", args.first().copied().unwrap_or("")))
}

/// True/false for a `rev-parse --verify`-style probe; an unknown outcome is an error.
pub(super) fn git_probe(dir: &Path, args: &[&str]) -> Result<bool> {
    match git(dir, args, crate::settings::git_quick_timeout()) {
        Ok(_) => Ok(true),
        Err(ExecError::Failed { code: Some(1) | Some(128), .. }) => Ok(false),
        Err(e) => bail!("git {}: {e}", args.first().copied().unwrap_or("")),
    }
}

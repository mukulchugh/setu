//! Cooperative cancellation for blocking eligibility work. The async owner cancels on drop;
//! the worker retains its serialization lock until commands are killed and reaped.
use std::cell::RefCell;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Control {
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}

impl Control {
    pub fn new(budget: Duration) -> Self {
        Self { cancelled: Arc::new(AtomicBool::new(false)), deadline: Instant::now() + budget }
    }
    pub fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Control>> = const { RefCell::new(None) };
}

pub fn stopped() -> bool {
    CURRENT.with(|c| c.borrow().as_ref().is_some_and(Control::stopped))
}

pub fn scope<T>(control: Control, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<Control>);
    impl Drop for Reset {
        fn drop(&mut self) { CURRENT.with(|c| c.replace(self.0.take())); }
    }
    let _reset = Reset(CURRENT.with(|c| c.replace(Some(control))));
    f()
}

pub async fn run<T: Send + 'static>(budget: Duration, f: impl FnOnce() -> T + Send + 'static) -> Result<T, tokio::task::JoinError> {
    struct Cancel(Control);
    impl Drop for Cancel {
        fn drop(&mut self) { self.0.cancelled.store(true, Ordering::Relaxed); }
    }
    let control = Control::new(budget);
    let _cancel = Cancel(control.clone());
    tokio::task::spawn_blocking(move || scope(control, f)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn deadline_kills_and_reaps_slow_commands_and_clears_thread_context() {
        let started = Instant::now();
        scope(Control::new(Duration::from_millis(60)), || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 5; echo should-not-finish"]);
            let err = crate::worktree::exec(cmd, Duration::from_secs(30)).err().unwrap();
            assert!(err.is_unknown() && err.to_string().contains("budget exhausted"));
        });
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!stopped(), "blocking-pool thread context must be restored");
        assert!(crate::worktree::exec(Command::new("true"), Duration::from_secs(1)).is_ok());
    }

    #[tokio::test]
    async fn dropping_async_owner_cancels_worker_before_serialization_lock_is_released() {
        let lock = Arc::new(std::sync::Mutex::new(()));
        let worker_lock = lock.clone();
        let ready = std::env::temp_dir().join(format!("setu-cancel-ready-{}", std::process::id()));
        let _ = std::fs::remove_file(&ready);
        let worker_ready = ready.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let owner = tokio::spawn(run(Duration::from_secs(30), move || {
            let _guard = worker_lock.lock().unwrap();
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo ready > \"$1\"; sleep 5; echo escaped", "sh"]).arg(worker_ready);
            let result = crate::worktree::exec(cmd, Duration::from_secs(30));
            let _ = done_tx.send(result.is_err());
        }));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ready.exists() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.unwrap();
        assert!(lock.try_lock().is_err(), "a second evaluation cannot overlap live work");
        owner.abort();
        let _ = owner.await;
        // The proof is the value: only a killed `sleep 5` makes exec fail. The wait just has to be
        // longer than that sleep, so a busy machine (2 s was too short under load) cannot fail it.
        assert!(tokio::time::timeout(Duration::from_secs(10), done_rx).await.unwrap().unwrap());
        tokio::time::timeout(Duration::from_secs(2), async {
            while lock.try_lock().is_err() { tokio::task::yield_now().await; }
        }).await.unwrap();
        let _ = std::fs::remove_file(ready);
    }
}

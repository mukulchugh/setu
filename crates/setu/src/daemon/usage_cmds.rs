//! The usage ledger in the daemon (`ledger.rs`): one sample every `usage.sample_every`, the live
//! figures of the last sample, and the stored five-minute buckets.

use super::*;
use crate::ledger;

/// The sampler's own state. Only the sampler takes this lock, and never waits for it.
#[derive(Default)]
pub(crate) struct UsageState {
    tracker: ledger::Tracker,
    buckets: ledger::Buckets,
    /// Canonical root per registered worktree path, so a sample does no path work for old runs.
    roots: HashMap<PathBuf, PathBuf>,
    prev_at: Option<std::time::Instant>,
}

/// The last sample, published for `usage.live`: its changes, the nanoseconds they cover, and
/// when it was taken. Held only long enough to swap or clone.
pub(crate) type LiveSample = Option<(BTreeMap<String, ledger::Totals>, u64, u64)>;

impl Daemon {
    /// Take one sample (blocking: reads every readable process). A sample still running when
    /// the next is due makes that one a no-op. Closed buckets are written to the database.
    pub fn sample_usage(&self) {
        // The sampler's lock is never contended by readers; a sample still running when the
        // next is due makes that one a no-op.
        let Ok(mut u) = self.usage.try_lock() else { return };
        let runs: Vec<(String, PathBuf)> = self.lock().state.runs.iter().map(|(k, r)| (k.clone(), r.spec.worktree.clone())).collect();
        let mut roots = Vec::with_capacity(runs.len());
        for (k, wt) in runs {
            let canon = u.roots.entry(wt.clone()).or_insert_with(|| wt.canonicalize().unwrap_or(wt)).clone();
            roots.push((canon, k));
        }
        // The time is taken before reading, so a process that starts during the read is new to
        // the next sample, not lost from this one.
        let now = std::time::Instant::now();
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let procs = ledger::read_procs();
        let changes = u.tracker.step(&procs, &roots, wall.as_micros() as u64);
        let elapsed = u.prev_at.map(|p| now.duration_since(p).as_nanos() as u64).unwrap_or(0);
        u.prev_at = Some(now);
        u.buckets.add(wall.as_secs(), &changes);
        let closed = u.buckets.take_closed(wall.as_secs());
        drop(u);
        *self.usage_live.lock().unwrap_or_else(|e| e.into_inner()) = Some((changes, elapsed, wall.as_secs()));
        if let Err(e) = ledger::save(&self.db, &closed) {
            eprintln!("setu: writing the usage ledger failed: {e:#}");
        }
    }

    /// `usage.live`: what each worktree used over the last sample, as rates.
    pub fn usage_live(&self) -> Value {
        let last = self.usage_live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some((changes, elapsed, at)) = last.as_ref() else {
            return json!({ "sampled": false, "scope": "your processes", "runs": [] });
        };
        // A sample older than three intervals (ledger off, or the sampler starved) is not "now".
        let stale_after = 3 * crate::settings::usage_sample_every().as_secs().max(1);
        if !crate::settings::usage_enabled() || disk::now_secs().saturating_sub(*at) > stale_after {
            return json!({ "sampled": false, "stale": true, "at": at, "scope": "your processes", "runs": [] });
        }
        let secs = (*elapsed as f64 / 1e9).max(0.0);
        let row = |k: &str, t: &ledger::Totals| {
            let rate = |v: u64| if secs > 0.0 { v as f64 / secs } else { 0.0 };
            json!({
                "run": k,
                "cpu_percent": if secs > 0.0 { t.cpu_ns as f64 / (*elapsed as f64) * 100.0 } else { 0.0 },
                "memory": t.footprint,
                "disk_read_per_sec": rate(t.disk_read),
                "disk_written_per_sec": rate(t.disk_written),
                "watts": rate(t.energy_nj) / 1e9,
                "processes": t.procs,
            })
        };
        let mut runs: Vec<(&String, &ledger::Totals)> = changes.iter().filter(|(k, _)| !k.is_empty()).collect();
        runs.sort_by(|a, b| b.1.cpu_ns.cmp(&a.1.cpu_ns).then(b.1.footprint.cmp(&a.1.footprint)));
        let mut total = ledger::Totals::default();
        for t in changes.values() {
            total.cpu_ns += t.cpu_ns;
            total.disk_read += t.disk_read;
            total.disk_written += t.disk_written;
            total.energy_nj += t.energy_nj;
            total.footprint += t.footprint;
            total.procs += t.procs;
        }
        json!({
            "sampled": true,
            "at": at,
            "interval_ms": elapsed / 1_000_000,
            "scope": "your processes",
            "runs": runs.iter().map(|(k, t)| row(k, t)).collect::<Vec<_>>(),
            "other": changes.get("").map(|t| row("", t)),
            "total": row("", &total),
        })
    }

    /// `usage.summary`: stored totals per worktree since `since` (unix seconds).
    pub async fn usage_summary(self: &Arc<Self>, since: u64) -> Result<Value> {
        let db = self.db.clone();
        let rows = tokio::task::spawn_blocking(move || ledger::summary(&db, since)).await??;
        Ok(json!({
            "since": since,
            "scope": "your processes",
            "bucket_secs": ledger::BUCKET_SECS,
            "runs": rows.iter().map(|(k, b)| json!({
                "run": k,
                "cpu_seconds": b.cpu_ns as f64 / 1e9,
                "disk_read": b.disk_read,
                "disk_written": b.disk_written,
                "energy_joules": b.energy_nj as f64 / 1e9,
                "memory_peak": b.mem_peak,
                "processes_peak": b.procs_peak,
            })).collect::<Vec<_>>(),
        }))
    }

    /// Drop ledger rows older than `usage.keep`. Part of the hourly chore.
    pub async fn prune_usage(self: &Arc<Self>) {
        let db = self.db.clone();
        let before = disk::now_secs().saturating_sub(crate::settings::usage_keep_secs());
        match tokio::task::spawn_blocking(move || ledger::prune(&db, before)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => eprintln!("setu: pruning the usage ledger failed: {e:#}"),
            Err(e) => eprintln!("setu: pruning the usage ledger failed: {e}"),
        }
    }
}

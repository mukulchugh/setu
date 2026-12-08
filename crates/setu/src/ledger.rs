//! The per-worktree usage ledger: what every process the user owns costs (CPU, memory, disk,
//! energy), attributed to the worktree it works in.
//!
//! Each sample reads every readable process once (`procinfo::usage`, `procinfo::cwd`,
//! `procinfo::ident`); macOS refuses processes of other users, so totals are "your processes".
//! A process belongs to the worktree its working directory is in (longest root wins), else to
//! the worktree of its nearest attributed ancestor, else to no worktree ("other").
//!
//! Counters are cumulative per process, so a sample books the change since the last one:
//! - A process seen for the first time counts in full only if it started after the previous
//!   sample; one that was already running (the daemon just started) is a baseline and books 0.
//! - Children too short to be sampled still cost CPU: when a parent reaps a child, the kernel
//!   adds the child's whole CPU to the parent's children counters. A parent is credited that
//!   increase minus what was already booked for children it was seen with, so nothing counts
//!   twice. Disk bytes and energy of such children have no such counter and are not recovered.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

pub use crate::procinfo::Usage;

/// One readable process in a sample.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Start time (microseconds since the epoch): with the pid, the identity that survives pid reuse.
    pub start_us: u64,
    pub cwd: Option<PathBuf>,
    pub usage: Usage,
}

/// What one worktree (or "other", the empty key) cost over a sample, or holds now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub cpu_ns: u64,
    pub disk_read: u64,
    pub disk_written: u64,
    pub energy_nj: u64,
    /// Sum of footprints now (a level, not a change).
    pub footprint: u64,
    pub procs: u64,
}

impl Totals {
    fn add_change(&mut self, o: &Totals) {
        self.cpu_ns += o.cpu_ns;
        self.disk_read += o.disk_read;
        self.disk_written += o.disk_written;
        self.energy_nj += o.energy_nj;
    }
}

/// Every process this user may read, with what the ledger needs. Processes of other users, and
/// ones that exit mid-read, are skipped.
pub fn read_procs() -> Vec<Proc> {
    crate::procinfo::all_pids()
        .into_iter()
        .filter(|p| *p > 0)
        .filter_map(|pid| {
            let usage = crate::procinfo::usage(pid)?;
            let id = crate::procinfo::ident(pid)?;
            Some(Proc { pid, ppid: id.ppid, start_us: id.start, cwd: crate::procinfo::cwd(pid), usage })
        })
        .collect()
}

/// Run key per pid: by its own working directory (the deepest worktree root holding it), else
/// its nearest attributed ancestor's, else "". Roots are canonical. Each process costs one
/// lookup per level of its working directory, and each ancestor chain is walked once.
pub fn attribute(procs: &[Proc], roots: &[(PathBuf, String)]) -> HashMap<i32, String> {
    let index: HashMap<&Path, &str> = roots.iter().map(|(r, k)| (r.as_path(), k.as_str())).collect();
    let own: HashMap<i32, Option<&str>> = procs.iter().map(|p| (p.pid, p.cwd.as_deref().and_then(|c| c.ancestors().find_map(|a| index.get(a).copied())))).collect();
    let parent: HashMap<i32, i32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut out: HashMap<i32, String> = HashMap::with_capacity(procs.len());
    for p in procs {
        if out.contains_key(&p.pid) {
            continue;
        }
        // Walk up until a process with a key of its own, one already resolved, or the top.
        let mut chain = vec![p.pid];
        let mut cur = p.pid;
        let key: String = loop {
            if let Some(k) = own.get(&cur).copied().flatten() {
                break k.to_string();
            }
            let Some(&up) = parent.get(&cur) else { break String::new() };
            if up <= 1 || chain.len() > 64 || !parent.contains_key(&up) {
                break String::new();
            }
            if let Some(k) = out.get(&up) {
                break k.clone();
            }
            chain.push(up);
            cur = up;
        };
        // Everything on the chain without a key of its own shares the one found.
        for pid in chain {
            let k = own.get(&pid).copied().flatten().map(str::to_string).unwrap_or_else(|| key.clone());
            out.insert(pid, k);
        }
    }
    out
}

#[derive(Debug, Clone)]
struct Seen {
    ppid: i32,
    usage: Usage,
    /// The run key it was booked to.
    key: String,
}

/// What a parent's children counter still has to show for children that exited.
#[derive(Debug, Clone, Default)]
struct Owed {
    /// CPU already booked for them.
    ns: u64,
    /// The worktree they worked in, when they all worked in the same one: the rest of the rise
    /// (their CPU after the last sample) belongs there, not to the parent's worktree.
    key: Option<String>,
    mixed: bool,
    /// When this was first owed (microseconds). A reap that never shows (the parent died
    /// first) must not swallow the parent's later children, so owed CPU expires.
    since_us: u64,
}

/// How long CPU owed by exited children waits for their parent's counter to rise.
const OWED_FOR_US: u64 = 300 * 1_000_000;

/// Turns successive samples into per-worktree changes. Keep one per daemon.
#[derive(Debug, Default)]
pub struct Tracker {
    seen: HashMap<(i32, u64), Seen>,
    /// Children that exited, waiting for their parent's children counter to rise:
    /// (parent pid, parent start) -> what was booked for them and where.
    pending: HashMap<(i32, u64), Owed>,
    /// Wall clock of the previous sample, microseconds; None before the first.
    last_us: Option<u64>,
}

impl Tracker {
    /// Book one sample taken at `now_us`. Returns the change per run key since the previous
    /// sample (footprint and process count are levels), including "" for processes in no worktree.
    pub fn step(&mut self, procs: &[Proc], roots: &[(PathBuf, String)], now_us: u64) -> BTreeMap<String, Totals> {
        let keys = attribute(procs, roots);
        let starts: HashMap<i32, u64> = procs.iter().map(|p| (p.pid, p.start_us)).collect();
        // Processes gone since the last sample hand their booked CPU to their parent.
        let alive: std::collections::HashSet<(i32, u64)> = procs.iter().map(|p| (p.pid, p.start_us)).collect();
        let gone: Vec<((i32, u64), Seen)> = self.seen.iter().filter(|(k, _)| !alive.contains(k)).map(|(k, v)| (*k, v.clone())).collect();
        // Parent of each gone process, to find the nearest ancestor still alive: the one whose
        // children counter will show the gone processes' CPU.
        let gone_parent: HashMap<i32, i32> = gone.iter().map(|((pid, _), s)| (*pid, s.ppid)).collect();
        for (k, s) in gone {
            self.seen.remove(&k);
            // This process's own unsettled children pass up with it.
            let inherited = self.pending.remove(&k).unwrap_or_default();
            let mut up = s.ppid;
            let mut hops = 0;
            while !starts.contains_key(&up) && hops < 64 {
                let Some(next) = gone_parent.get(&up) else { break };
                up = *next;
                hops += 1;
            }
            let Some(ustart) = starts.get(&up) else { continue };
            let o = self.pending.entry((up, *ustart)).or_default();
            if o.since_us == 0 {
                o.since_us = now_us;
            }
            o.ns += s.usage.cpu_ns + s.usage.child_cpu_ns + inherited.ns;
            for key in std::iter::once(Some(s.key.as_str())).chain(std::iter::once(inherited.key.as_deref().filter(|_| !inherited.mixed))).flatten() {
                if key.is_empty() {
                    continue;
                }
                match &o.key {
                    None => o.key = Some(key.to_string()),
                    Some(k) if k != key => o.mixed = true,
                    _ => {}
                }
            }
            o.mixed |= inherited.mixed;
        }
        let mut out: BTreeMap<String, Totals> = BTreeMap::new();
        for p in procs {
            let id = (p.pid, p.start_us);
            let key = keys.get(&p.pid).cloned().unwrap_or_default();
            let t = out.entry(key).or_default();
            t.footprint += p.usage.footprint;
            t.procs += 1;
            let prev = match self.seen.get(&id) {
                Some(s) => Some(s.usage),
                // New: counts in full only if it started after the previous sample.
                None => match self.last_us {
                    Some(last) if p.start_us > last => Some(Usage::default()),
                    _ => None,
                },
            };
            let mut elsewhere: Option<(String, u64)> = None;
            if let Some(prev) = prev {
                let child_rise = p.usage.child_cpu_ns.saturating_sub(prev.child_cpu_ns);
                let mut rest = child_rise;
                if let Some(o) = self.pending.get_mut(&id) {
                    let settled = o.ns.min(child_rise);
                    o.ns -= settled;
                    rest -= settled;
                    // The rest of a rise that settles exited children of one worktree is theirs.
                    if rest > 0 && settled > 0 {
                        if let Some(k) = o.key.clone().filter(|_| !o.mixed) {
                            elsewhere = Some((k, rest));
                            rest = 0;
                        }
                    }
                    if o.ns == 0 && settled > 0 {
                        self.pending.remove(&id);
                    }
                }
                t.add_change(&Totals {
                    cpu_ns: p.usage.cpu_ns.saturating_sub(prev.cpu_ns) + rest,
                    disk_read: p.usage.disk_read.saturating_sub(prev.disk_read),
                    disk_written: p.usage.disk_written.saturating_sub(prev.disk_written),
                    energy_nj: p.usage.energy_nj.saturating_sub(prev.energy_nj),
                    footprint: 0,
                    procs: 0,
                });
            }
            if let Some((k, ns)) = elsewhere {
                out.entry(k).or_default().cpu_ns += ns;
            }
            self.seen.insert(id, Seen { ppid: p.ppid, usage: p.usage, key: keys.get(&p.pid).cloned().unwrap_or_default() });
        }
        self.pending.retain(|_, v| (v.ns > 0 || v.key.is_some()) && now_us.saturating_sub(v.since_us) < OWED_FOR_US);
        self.last_us = Some(now_us);
        out
    }
}

/// Five-minute buckets: what the ledger stores.
pub const BUCKET_SECS: u64 = 300;

/// One stored row: a worktree's use within one bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bucket {
    pub cpu_ns: u64,
    pub disk_read: u64,
    pub disk_written: u64,
    pub energy_nj: u64,
    pub mem_peak: u64,
    pub procs_peak: u64,
}

/// Collects sample changes into buckets until they close.
#[derive(Debug, Default)]
pub struct Buckets {
    open: BTreeMap<(String, u64), Bucket>,
}

impl Buckets {
    /// Add one sample's changes, taken at `now_secs`.
    pub fn add(&mut self, now_secs: u64, changes: &BTreeMap<String, Totals>) {
        let start = now_secs - now_secs % BUCKET_SECS;
        for (k, t) in changes {
            let b = self.open.entry((k.clone(), start)).or_default();
            b.cpu_ns += t.cpu_ns;
            b.disk_read += t.disk_read;
            b.disk_written += t.disk_written;
            b.energy_nj += t.energy_nj;
            b.mem_peak = b.mem_peak.max(t.footprint);
            b.procs_peak = b.procs_peak.max(t.procs);
        }
    }

    /// Buckets that ended by `now_secs`, removed and returned; idle ones (no CPU, disk or
    /// energy) are dropped rather than stored.
    pub fn take_closed(&mut self, now_secs: u64) -> Vec<(String, u64, Bucket)> {
        let closed: Vec<(String, u64)> = self.open.keys().filter(|(_, s)| s + BUCKET_SECS <= now_secs).cloned().collect();
        closed
            .into_iter()
            .filter_map(|k| self.open.remove(&k).map(|b| (k.0, k.1, b)))
            .filter(|(_, _, b)| b.cpu_ns > 0 || b.disk_read > 0 || b.disk_written > 0 || b.energy_nj > 0)
            .collect()
    }
}

// ---------------------------------------------------------------- storage

/// Write closed buckets in one transaction. A bucket written twice (a clock step back) keeps the
/// later figures.
pub fn save(db: &crate::db::Db, rows: &[(String, u64, Bucket)]) -> anyhow::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    db.tx(|c| {
        for (k, start, b) in rows {
            c.execute(
                "INSERT OR REPLACE INTO usage (run_key, bucket, cpu_ns, disk_read, disk_written, energy_nj, mem_peak, procs_peak) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                crate::db::params![k.clone(), as_i64(*start), as_i64(b.cpu_ns), as_i64(b.disk_read), as_i64(b.disk_written), as_i64(b.energy_nj), as_i64(b.mem_peak), as_i64(b.procs_peak)],
            )?;
        }
        Ok(())
    })
}

fn as_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Delete buckets that started before `before_secs`. Returns the rows removed.
pub fn prune(db: &crate::db::Db, before_secs: u64) -> anyhow::Result<u64> {
    db.with(|c| c.execute("DELETE FROM usage WHERE bucket < ?1", crate::db::params![as_i64(before_secs)]))
}

/// Totals per run key over buckets starting at or after `since_secs`, most CPU first. Memory and
/// process counts are the peak of any bucket.
pub fn summary(db: &crate::db::Db, since_secs: u64) -> anyhow::Result<Vec<(String, Bucket)>> {
    db.with(|c| {
        c.query(
            "SELECT run_key, SUM(cpu_ns), SUM(disk_read), SUM(disk_written), SUM(energy_nj), MAX(mem_peak), MAX(procs_peak) FROM usage WHERE bucket >= ?1 GROUP BY run_key ORDER BY SUM(cpu_ns) DESC",
            crate::db::params![as_i64(since_secs)],
            |r| {
                let n = |i: usize| -> anyhow::Result<u64> { Ok(u64::try_from(r.get::<i64>(i)?).unwrap_or(0)) };
                Ok((r.get::<String>(0)?, Bucket { cpu_ns: n(1)?, disk_read: n(2)?, disk_written: n(3)?, energy_nj: n(4)?, mem_peak: n(5)?, procs_peak: n(6)? }))
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact SQL the ledger runs, on the real engine: composite key, replace, sums, prune.
    #[test]
    fn ledger_rows_round_trip_through_the_database() {
        let (db, d) = crate::db::tests::temp_db("ledger");
        let b = |cpu: u64, mem: u64| Bucket { cpu_ns: cpu, disk_read: 1, disk_written: 2, energy_nj: 3, mem_peak: mem, procs_peak: 4 };
        save(&db, &[("app/a".into(), 600, b(10, 100)), ("app/a".into(), 900, b(5, 300)), ("".into(), 900, b(50, 7))]).unwrap();
        // The same bucket again keeps the later figures, not both.
        save(&db, &[("app/a".into(), 900, b(6, 300))]).unwrap();
        let all = summary(&db, 0).unwrap();
        assert_eq!(all[0], ("".into(), b(50, 7)));
        assert_eq!(all[1], ("app/a".into(), Bucket { cpu_ns: 16, disk_read: 2, disk_written: 4, energy_nj: 6, mem_peak: 300, procs_peak: 4 }));
        assert_eq!(summary(&db, 900).unwrap().iter().find(|r| r.0 == "app/a").unwrap().1.cpu_ns, 6, "since filters by bucket start");
        assert_eq!(prune(&db, 900).unwrap(), 1);
        assert_eq!(summary(&db, 0).unwrap().iter().find(|r| r.0 == "app/a").unwrap().1.cpu_ns, 6);
        drop(db);
        let _ = std::fs::remove_dir_all(d);
    }

    fn roots() -> Vec<(PathBuf, String)> {
        vec![(PathBuf::from("/w/app/feat-a"), "app/feat-a".into()), (PathBuf::from("/w/app"), "app/main".into())]
    }

    fn p(pid: i32, ppid: i32, start_us: u64, cwd: Option<&str>, cpu_ms: u64) -> Proc {
        Proc { pid, ppid, start_us, cwd: cwd.map(PathBuf::from), usage: Usage { cpu_ns: cpu_ms * 1_000_000, ..Default::default() } }
    }

    #[test]
    fn longest_root_wins_and_children_inherit() {
        let procs = vec![
            p(10, 1, 1, Some("/w/app/feat-a/web"), 0),
            p(11, 10, 1, Some("/"), 0),
            p(12, 11, 1, Some("/tmp"), 0),
            p(13, 1, 1, Some("/w/app/lib"), 0),
            p(14, 13, 1, Some("/w/app/feat-a"), 0),
            p(15, 1, 1, Some("/elsewhere"), 0),
            p(16, 1, 1, None, 0),
        ];
        let k = attribute(&procs, &roots());
        assert_eq!(k[&10], "app/feat-a");
        assert_eq!(k[&11], "app/feat-a", "a child working elsewhere belongs to its parent's worktree");
        assert_eq!(k[&12], "app/feat-a", "grandchildren too");
        assert_eq!(k[&13], "app/main");
        assert_eq!(k[&14], "app/feat-a", "its own folder beats its parent's");
        assert_eq!(k[&15], "");
        assert_eq!(k[&16], "");
    }

    /// A real machine: ~600 worktrees, ~900 processes, chains of children. One sample must stay
    /// cheap even in a debug build.
    #[test]
    fn a_sample_at_real_scale_is_cheap() {
        let roots: Vec<(PathBuf, String)> = (0..600).map(|i| (PathBuf::from(format!("/w/app/wt-{i}")), format!("app/wt-{i}"))).collect();
        let procs: Vec<Proc> = (0..900)
            .map(|i| {
                let pid = 100 + i;
                // Every third process works in a worktree; the rest descend from one.
                let cwd = if i % 3 == 0 { format!("/w/app/wt-{}/apps/web", i % 600) } else { "/tmp".into() };
                let ppid = if i % 3 == 0 { 1 } else { pid - 1 };
                p(pid, ppid, 50, Some(&cwd), i as u64)
            })
            .collect();
        let mut t = Tracker::default();
        t.step(&procs, &roots, 1_000);
        let started = std::time::Instant::now();
        let out = t.step(&procs, &roots, 2_000);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_millis(50), "one sample took {took:?}");
        assert_eq!(out.values().map(|t| t.procs).sum::<u64>(), 900);
        assert!(!out.contains_key(""), "every process descends from a worktree process");
    }

    #[test]
    fn running_processes_are_a_baseline_and_new_ones_count_in_full() {
        let mut t = Tracker::default();
        // Daemon starts: a long-running process books nothing, however much CPU it has.
        let first = t.step(&[p(10, 1, 100, Some("/w/app/feat-a"), 50_000)], &roots(), 1_000);
        assert_eq!(first["app/feat-a"].cpu_ns, 0);
        assert_eq!(first["app/feat-a"].procs, 1);
        // Next sample: its change, plus a process that started after the first sample, in full.
        let second = t.step(&[p(10, 1, 100, Some("/w/app/feat-a"), 50_300), p(20, 1, 1_500, Some("/w/app/feat-a"), 40)], &roots(), 2_000);
        assert_eq!(second["app/feat-a"].cpu_ns, 340 * 1_000_000);
        assert_eq!(second["app/feat-a"].procs, 2);
        // A process first seen now but started long ago (unreadable before) is a baseline too.
        let third = t.step(&[p(10, 1, 100, Some("/w/app/feat-a"), 50_300), p(30, 1, 200, Some("/w/app/feat-a"), 9_000)], &roots(), 3_000);
        assert_eq!(third["app/feat-a"].cpu_ns, 0);
    }

    #[test]
    fn a_reused_pid_is_a_new_process() {
        let mut t = Tracker::default();
        t.step(&[p(10, 1, 100, Some("/w/app/feat-a"), 500)], &roots(), 1_000);
        // Same pid, later start, lower counters: not a negative change but a fresh process.
        let out = t.step(&[p(10, 1, 1_500, Some("/w/app/feat-a"), 20)], &roots(), 2_000);
        assert_eq!(out["app/feat-a"].cpu_ns, 20 * 1_000_000);
    }

    #[test]
    fn short_children_are_credited_once_through_the_parent() {
        let mut t = Tracker::default();
        let shell = |cpu: u64, child: u64| Proc { usage: Usage { cpu_ns: cpu, child_cpu_ns: child, ..Default::default() }, ..p(10, 1, 100, Some("/w/app/feat-a"), 0) };
        t.step(&[shell(0, 0)], &roots(), 1_000);
        // A compiler ran and exited between samples: only the parent's children counter shows it.
        let a = t.step(&[shell(1_000, 700_000)], &roots(), 2_000);
        assert_eq!(a["app/feat-a"].cpu_ns, 701_000);
        // A child seen alive with 300 µs, which then exits with 500 µs in total.
        let child = |cpu: u64| Proc { usage: Usage { cpu_ns: cpu, ..Default::default() }, ..p(20, 10, 2_500, Some("/w/app/feat-a"), 0) };
        let b = t.step(&[shell(1_000, 700_000), child(300_000)], &roots(), 3_000);
        assert_eq!(b["app/feat-a"].cpu_ns, 300_000, "new since the last sample: counted in full");
        let c = t.step(&[shell(1_000, 1_200_000)], &roots(), 4_000);
        assert_eq!(c["app/feat-a"].cpu_ns, 200_000, "only the 200 µs not seen while it was alive");
        // Exit seen before the reap: what is owed waits for the counter to rise.
        let d = t.step(&[shell(1_000, 1_200_000), child2(&p(21, 10, 4_500, Some("/w/app/feat-a"), 0), 100_000)], &roots(), 5_000);
        assert_eq!(d["app/feat-a"].cpu_ns, 100_000);
        let e = t.step(&[shell(1_000, 1_200_000)], &roots(), 6_000);
        assert_eq!(e["app/feat-a"].cpu_ns, 0, "a zombie not yet reaped");
        let f = t.step(&[shell(1_000, 1_300_000)], &roots(), 7_000);
        assert_eq!(f["app/feat-a"].cpu_ns, 0, "the reap settles what was owed, nothing more");
    }

    /// A short subtree working in a worktree exits between samples: its CPU surfaces only in a
    /// surviving parent outside any worktree, and still belongs to the worktree it worked in.
    #[test]
    fn a_subtree_that_exits_between_samples_stays_with_its_worktree() {
        let mut t = Tracker::default();
        let script = |child: u64| Proc { usage: Usage { cpu_ns: 1_000, child_cpu_ns: child, ..Default::default() }, ..p(10, 1, 100, Some("/tmp"), 0) };
        let sub = Proc { usage: Usage { cpu_ns: 100_000, ..Default::default() }, ..p(20, 10, 1_500, Some("/w/app/feat-a"), 0) };
        t.step(&[script(0)], &roots(), 1_000);
        let seen = t.step(&[script(0), sub], &roots(), 2_000);
        assert_eq!(seen["app/feat-a"].cpu_ns, 100_000);
        // Gone, reaped by the script: 700 µs in all, 100 µs of it already booked.
        let after = t.step(&[script(700_000)], &roots(), 3_000);
        assert_eq!(after.get("app/feat-a").map(|x| x.cpu_ns), Some(600_000), "{after:?}");
        assert_eq!(after[""].cpu_ns, 0);
        // A later rise with no worktree child behind it is the script's own.
        let later = t.step(&[script(900_000)], &roots(), 4_000);
        assert_eq!(later[""].cpu_ns, 200_000);
        assert_eq!(later.get("app/feat-a").map(|x| x.cpu_ns).unwrap_or(0), 0);
    }

    /// The e2e's case: a whole chain (subshell, time, sh, perl) seen in one sample, then all gone
    /// before the next. The survivor's counter shows the chain's total once; what was already
    /// booked for every process in the chain is subtracted, not just the outermost one.
    #[test]
    fn a_whole_chain_exiting_together_counts_once() {
        let mut t = Tracker::default();
        let script = |child: u64| Proc { usage: Usage { cpu_ns: 0, child_cpu_ns: child, ..Default::default() }, ..p(10, 1, 100, Some("/tmp"), 0) };
        let w = Some("/w/app/feat-a");
        let q = |pid: i32, ppid: i32, cpu: u64| Proc { usage: Usage { cpu_ns: cpu, ..Default::default() }, ..p(pid, ppid, 1_500, w, 0) };
        t.step(&[script(0)], &roots(), 1_000);
        let seen = t.step(&[script(0), q(20, 10, 10), q(21, 20, 20), q(22, 21, 30), q(23, 22, 200)], &roots(), 2_000);
        assert_eq!(seen["app/feat-a"].cpu_ns, 260);
        // All reaped: 1_000 in total for the chain, 260 of it already booked.
        let after = t.step(&[script(1_000)], &roots(), 3_000);
        assert_eq!(after.get("app/feat-a").map(|x| x.cpu_ns), Some(740), "{after:?}");
        assert_eq!(after[""].cpu_ns, 0);
    }

    fn child2(base: &Proc, cpu: u64) -> Proc {
        Proc { usage: Usage { cpu_ns: cpu, ..Default::default() }, ..base.clone() }
    }

    #[test]
    fn disk_and_energy_are_changes_and_memory_is_a_level() {
        let mut t = Tracker::default();
        let q = |r: u64, w: u64, e: u64, fp: u64| Proc { usage: Usage { disk_read: r, disk_written: w, energy_nj: e, footprint: fp, ..Default::default() }, ..p(10, 1, 100, Some("/w/app/feat-a"), 0) };
        t.step(&[q(10, 10, 10, 5)], &roots(), 1_000);
        let out = t.step(&[q(15, 40, 110, 7)], &roots(), 2_000);
        let a = out["app/feat-a"];
        assert_eq!((a.disk_read, a.disk_written, a.energy_nj, a.footprint), (5, 30, 100, 7));
    }

    #[test]
    fn buckets_close_after_five_minutes_and_idle_ones_are_dropped() {
        let mut b = Buckets::default();
        let ch = |k: &str, cpu: u64, fp: u64| BTreeMap::from([(k.to_string(), Totals { cpu_ns: cpu, footprint: fp, procs: 2, ..Default::default() })]);
        b.add(600, &ch("a", 5, 100));
        b.add(610, &ch("a", 7, 300));
        b.add(610, &ch("idle", 0, 900));
        assert!(b.take_closed(899).is_empty(), "the 600..900 bucket is still open");
        let got = b.take_closed(900);
        assert_eq!(got, vec![("a".to_string(), 600, Bucket { cpu_ns: 12, mem_peak: 300, procs_peak: 2, ..Default::default() })]);
        assert!(b.take_closed(900).is_empty());
    }
}

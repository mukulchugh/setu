//! The daemon: owns state, starts and stops runs, answers the proxy and the socket API.

use crate::activity::ActivityTracker;
use crate::autoremove;
use crate::globalcfg;
use crate::claims;
use crate::config;
use crate::deps;
use crate::store_prune;
use crate::worktree;
use crate::model::{self, Lookup, ProjectConfig, RunId, RunRecord, RunSpec, RunStatus, Routes};
use crate::disk;
use crate::env;
use crate::disk_measure;
use crate::naming;
use crate::paths;
use crate::ports;
use crate::procinfo;
use crate::db::{self, Db};
use crate::state::{self, State};
use crate::supervisor::{self, ExitEvent, ExitTx};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod spec;
mod lifecycle;
mod env_cmds;
mod logs;
mod disk_cmds;
mod usage_cmds;
mod git_cmds;
mod app_cmds;
pub(crate) use app_cmds::{app_restart, app_status, update_check};
mod worktrees;
mod autoremove_cmds;
#[cfg(test)]
mod tests;
#[allow(unused_imports)]
use self::{spec::*, lifecycle::*, env_cmds::*, logs::*, disk_cmds::*, worktrees::*, autoremove_cmds::*};

/// Only this much of a log file's end is read for `logs`.
const LOG_TAIL_BYTES: u64 = 512 * 1024;
const LOG_FOLLOW_BYTES: usize = 256 * 1024;
const LOG_FOLLOW_FILES: usize = 64;

pub struct Daemon {
    inner: Mutex<Inner>,
    /// The one database; used only from blocking threads.
    db: Arc<Db>,
    /// Highest state version written to disk; older snapshots are skipped.
    written: Arc<Mutex<u64>>,
    pub activity: Arc<ActivityTracker>,
    exits: ExitTx,
    /// One auto-remove evaluation at a time (hourly tick vs `setu autoremove`).
    ar_lock: Mutex<()>,
    active_apply: Mutex<Option<autoremove_cmds::ActiveApply>>,
    /// One start or stop of a run at a time (review #7).
    life: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Dependency installs running at once, daemon-wide (a burst of on-demand starts must not fork 20 installs).
    install_slots: Arc<tokio::sync::Semaphore>,
    /// Store path -> (measured at, logical bytes). A shared store holds hundreds of thousands of
    /// files and changes slowly, so `disk.report` reuses a measurement for `STORE_TTL`.
    store_sizes: Arc<Mutex<HashMap<std::path::PathBuf, StoreSize>>>,
    /// The usage ledger's sampler state (`usage_cmds.rs`).
    usage: Mutex<usage_cmds::UsageState>,
    /// The last usage sample, for `usage.live`.
    usage_live: Mutex<usage_cmds::LiveSample>,
    /// Test hook: make `persist_durable` fail.
    #[cfg(test)]
    fail_persist: std::sync::atomic::AtomicBool,
    /// Test hook: runs after `disk_clean` took its snapshot, before it deletes.
    #[cfg(test)]
    clean_hook: Mutex<Option<Box<dyn Fn() + Send>>>,
}

struct Inner {
    configs: Vec<ProjectConfig>,
    state: State,
    /// host -> run key
    hosts: HashMap<String, String>,
    version: u64,
    /// Bumped by every stop of a run; a start that sees it change was cancelled.
    gens: HashMap<String, u64>,
    /// Runs whose start is installing missing dependencies right now (not persisted).
    installing: std::collections::HashSet<String>,
    /// (mtime ns, length) of each project's config file when `configs` last took it from disk.
    cfg_stamps: HashMap<String, (u128, u64)>,
}

/// After a stop attempt: the records whose processes are still alive when the stop failed.
/// A successful stop leaves nothing; a failed one never forgets a live process.
fn retained_after_stop(procs: &[crate::model::ProcRecord], stop_failed: bool, unresolved: &dyn Fn(&crate::model::ProcRecord) -> bool) -> Vec<crate::model::ProcRecord> {
    if !stop_failed {
        return Vec::new();
    }
    procs.iter().filter(|p| unresolved(p)).cloned().collect()
}

/// What `up`, `start` and `restart` say about a project with no procs.
fn no_server_msg(run: &str, project: &str) -> String {
    format!("{run} has no dev server configured. Add a [procs.web] to ~/.config/setu/projects/{project}.toml")
}

fn key(id: &RunId) -> String {
    id.to_string()
}

impl Inner {
    fn rebuild_hosts(&mut self) {
        self.hosts = self.state.runs.iter().map(|(k, r)| (r.spec.host.clone(), k.clone())).collect();
        // Aliases never displace a run's own host.
        for (k, r) in &self.state.runs {
            for a in &r.spec.aliases {
                self.hosts.entry(a.clone()).or_insert_with(|| k.clone());
            }
        }
        for (k, r) in &self.state.runs {
            for a in &r.custom_aliases {
                self.hosts.entry(a.clone()).or_insert_with(|| k.clone());
            }
        }
    }
    /// Which run owns `host`, and how ("the main URL", "a config alias" or "a custom alias").
    fn host_owner(&self, host: &str) -> Option<(String, &'static str)> {
        let k = self.hosts.get(host)?;
        let r = self.state.runs.get(k)?;
        let how = if r.spec.host == host {
            "the main URL"
        } else if r.spec.aliases.iter().any(|a| a == host) {
            "a config alias"
        } else {
            "a custom alias"
        };
        Some((k.clone(), how))
    }
    /// True when Setu itself answers DNS for `host`: `localhost`, or under a project domain.
    fn host_is_served(&self, host: &str) -> bool {
        host == "localhost"
            || host.ends_with(".localhost")
            || self.configs.iter().map(|c| c.domain.to_lowercase()).chain(self.state.runs.values().filter_map(|r| r.spec.host.split_once('.').map(|(_, d)| d.to_string()))).any(|d| host == d || host.ends_with(&format!(".{d}")))
    }
    fn config(&self, project: &str) -> Result<ProjectConfig> {
        self.configs
            .iter()
            .find(|c| c.project == project)
            .cloned()
            .ok_or_else(|| anyhow!("no project config named {project}"))
    }
    /// A run whose project config declares no procs: there is nothing to start, ever. Judged from
    /// the config the daemon holds (refreshed by `ls`, `up` and `start`), so adding a `[procs.web]`
    /// takes effect without a restart. Runs that are preparing, failed setup or are being stopped
    /// keep their own status.
    fn no_server(&self, r: &RunRecord) -> bool {
        if !r.procs.is_empty() || !matches!(r.status, RunStatus::Stopped | RunStatus::Crashed | RunStatus::Running | RunStatus::Starting) {
            return false;
        }
        match self.configs.iter().find(|c| c.project == r.spec.id.project) {
            Some(c) => c.procs.is_empty(),
            None => r.spec.procs.is_empty(),
        }
    }
    fn up_count(&self, project: &str) -> usize {
        self.state
            .runs
            .values()
            .filter(|r| r.spec.id.project == project && matches!(r.status, RunStatus::Running | RunStatus::Starting))
            .count()
    }
    /// Exact `project/run`, or a run name that is unique across projects.
    fn resolve_key(&self, wanted: &str) -> Result<String> {
        if self.state.runs.contains_key(wanted) {
            return Ok(wanted.to_string());
        }
        let hits: Vec<&String> = self.state.runs.iter().filter(|(_, r)| r.spec.id.run == wanted).map(|(k, _)| k).collect();
        match hits.as_slice() {
            [one] => Ok((*one).clone()),
            [] => bail!("no run named {wanted}; see `setu ls`"),
            _ => bail!("{wanted} matches several projects; use project/run"),
        }
    }
}

impl Daemon {
    pub fn new(exits: ExitTx) -> Result<Arc<Self>> {
        let configs = config::load_all()?;
        let db = db::global().context("the state database could not be opened or imported; refusing to start")?;
        let mut state = state::load(&db).context("the state database is unreadable; refusing to start")?;
        let stamped = state::stamp_unknown_ages(&mut state, crate::disk::now_secs());
        // Finish deleting checkouts a previous daemon moved to a trash but did not get to delete.
        for cfg in &configs {
            worktree::request_sweep(&cfg.repo);
        }
        let d = Self::with_parts(configs, state, db, exits);
        if stamped > 0 {
            d.persist();
        }
        Ok(d)
    }

    fn with_parts(configs: Vec<ProjectConfig>, state: State, db: Arc<Db>, exits: ExitTx) -> Arc<Self> {
        let mut inner = Inner { configs, state, hosts: HashMap::new(), version: 0, gens: HashMap::new(), installing: Default::default(), cfg_stamps: HashMap::new() };
        inner.rebuild_hosts();
        Arc::new(Self {
            inner: Mutex::new(inner),
            db,
            written: Arc::new(Mutex::new(0)),
            activity: ActivityTracker::new(),
            exits,
            ar_lock: Mutex::new(()),
            active_apply: Mutex::new(None),
            life: Mutex::new(HashMap::new()),
            install_slots: Arc::new(tokio::sync::Semaphore::new(crate::settings::installs_at_once())),
            store_sizes: Arc::default(),
            usage: Mutex::default(),
            usage_live: Mutex::default(),
            #[cfg(test)]
            fail_persist: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            clean_hook: Mutex::new(None),
        })
    }

    /// Journal config `[env]` secret values that an edit changed or removed, so logs written while
    /// they were current stay redactable (review B5). Fails the refresh if it cannot be recorded.
    fn journal_config_changes(&self, fresh: &[ProjectConfig]) -> Result<()> {
        let old: Vec<ProjectConfig> = self.lock().configs.clone();
        for o in &old {
            let new = fresh.iter().find(|c| c.project == o.project);
            for (name, value) in o.env.iter().filter(|(n, v)| env::looks_secret(n, v)) {
                if new.is_none_or(|c| c.env.get(name) != Some(value)) {
                    env::remember_superseded(name, value)?;
                }
            }
        }
        Ok(())
    }

    /// Blocking (reads the config file; never call under the state lock). The project's config as
    /// it is on disk now, so Restart, effective env and stale-env reporting never use the copy
    /// cached at registration (review B9). An invalid edit is an error, not a silent fallback to
    /// the old copy. Unchanged files (same mtime and length) reuse the cached parse.
    fn fresh_config(&self, project: &str) -> Result<ProjectConfig> {
        let path = paths::projects_dir().join(format!("{project}.toml"));
        let stamp = std::fs::metadata(&path).ok().map(|m| {
            let ns = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            (ns, m.len())
        });
        {
            let inner = self.lock();
            if let (Some(now), Some(then)) = (stamp, inner.cfg_stamps.get(project)) {
                if now == *then {
                    if let Ok(c) = inner.config(project) {
                        return Ok(c);
                    }
                }
            }
        }
        let direct = if stamp.is_some() { Some(config::load_project(&path)?) } else { None };
        let cfg = match direct.filter(|c| c.project == project) {
            Some(c) => c,
            None => match config::load_all()?.into_iter().find(|c| c.project == project) {
                Some(c) => c,
                // No file on disk: keep what the daemon already has.
                None => return self.lock().config(project),
            },
        };
        let mut all = self.lock().configs.clone();
        match all.iter_mut().find(|c| c.project == project) {
            Some(slot) => *slot = cfg.clone(),
            None => all.push(cfg.clone()),
        }
        self.journal_config_changes(&all)?;
        let mut inner = self.lock();
        inner.configs = all;
        if let Some(st) = stamp {
            inner.cfg_stamps.insert(project.to_string(), st);
        }
        domains_refresh(&inner.configs);
        Ok(cfg)
    }

    /// Mark a run whose web port is held by its own worktree's dev server (not started by Setu)
    /// as Running. Only a Stopped or Crashed run with no recorded processes is eligible, and the
    /// state is checked again when the change is applied. Returns whether it was applied.
    #[cfg(test)]
    fn mark_external(&self, k: &str, pid: i32, start_time: u64, port: u16) -> bool {
        self.mark_external_found(k, &procinfo::V1Found { listener: Some((pid, start_time)), ..Default::default() }, port)
    }

    /// `mark_external` for what a v1 run left behind: the listener's whole group (leader record,
    /// listener as evidence) when it was proven, else the bare listener, plus one record per sidecar group.
    fn mark_external_found(&self, k: &str, f: &procinfo::V1Found, port: u16) -> bool {
        let Some((lpid, lst)) = f.listener else { return false };
        let mut applied = false;
        self.set(k, |r| {
            if matches!(r.status, RunStatus::Stopped | RunStatus::Crashed) && r.procs.is_empty() && r.spec.web_port == Some(port) {
                let rec = |name: &str, pid: i32, start_time: u64, members: Vec<(i32, u64)>| crate::model::ProcRecord { name: name.into(), pid, start_time, escaped: vec![], members };
                r.status = RunStatus::Running;
                r.procs = vec![match f.leader {
                    Some((g, gst)) => rec(supervisor::EXTERNAL_PROC, g, gst, vec![(lpid, lst)]),
                    None => rec(supervisor::EXTERNAL_PROC, lpid, lst, vec![]),
                }];
                r.procs.extend(f.sidecars.iter().map(|&(p, st)| rec(supervisor::EXTERNAL_SIDECAR, p, st, vec![])));
                let side = if f.sidecars.is_empty() { String::new() } else { format!(" and {} sidecar group(s)", f.sidecars.len()) };
                r.note = Some(format!("already running outside Setu (pid {lpid} on port {port}, started from this worktree{side}); Down or Restart stops it, and a restart makes Setu its owner"));
                applied = true;
            }
        });
        applied
    }

    /// Blocking: look for external listeners for every eligible run (one scan of the process table).
    fn detect_external_all(&self) -> Vec<String> {
        let eligible: Vec<(String, std::path::PathBuf, u16)> = self
            .lock()
            .state
            .runs
            .iter()
            .filter(|(_, r)| matches!(r.status, RunStatus::Stopped | RunStatus::Crashed) && r.procs.is_empty())
            .filter_map(|(k, r)| Some((k.clone(), r.spec.worktree.clone(), r.spec.web_port?)))
            .collect();
        if eligible.is_empty() {
            return Vec::new();
        }
        let wanted: Vec<(std::path::PathBuf, u16)> = eligible.iter().map(|(_, w, p)| (w.clone(), *p)).collect();
        let found = procinfo::v1_groups(&wanted, None);
        let mut out = Vec::new();
        for ((k, _, port), hit) in eligible.into_iter().zip(found) {
            if self.mark_external_found(&k, &hit, port) {
                out.push(k);
            }
        }
        out
    }

    fn life_lock(&self, k: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.life.lock().unwrap_or_else(|e| e.into_inner()).entry(k.to_string()).or_default().clone()
    }

    fn generation(&self, k: &str) -> u64 {
        self.lock().gens.get(k).copied().unwrap_or(0)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// After a restart: keep runs whose processes are provably ours and alive; stop the rest.
    pub async fn adopt(self: &Arc<Self>) {
        let runs: Vec<(String, RunRecord)> = self.lock().state.runs.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
        for (k, rec) in runs {
            if rec.procs.is_empty() {
                // A transitional state with nothing to supervise can never finish on its own: the
                // daemon died before the first process was recorded (or after the last one left).
                // Turn it into an explicit Stopped state the user can act on (review B11).
                if matches!(rec.status, RunStatus::Starting | RunStatus::Stopping | RunStatus::Running | RunStatus::Preparing) {
                    let was = rec.status;
                    self.set(&k, |r| {
                        // Setup died with the daemon: the checkout may be half installed, so it is not startable.
                        r.status = if was == RunStatus::Preparing { RunStatus::SetupFailed } else { RunStatus::Stopped };
                        r.stopped_at = Some(crate::disk::now_secs());
                        r.note = Some(match was {
                            RunStatus::Preparing => "the daemon restarted while setup was running; run `setu retry-setup` to finish it".to_string(),
                            RunStatus::Starting => "the daemon restarted while this run was starting, before any process was recorded; start it again".to_string(),
                            RunStatus::Stopping => "the daemon restarted while this run was stopping; no processes are recorded, so it is stopped".to_string(),
                            _ => "the daemon restarted and this run had no recorded processes; start it again".to_string(),
                        });
                    });
                }
                continue;
            }
            // A server Setu adopted but did not start (a v1 dev server) is kept as external while any
            // part of it lives; it is never signalled here. The watchdog re-proves and stops it on request.
            if rec.status == RunStatus::Running && rec.procs.iter().all(supervisor::is_external) {
                if rec.procs.iter().any(supervisor::external_alive) {
                    self.activity.touch(&rec.spec.id);
                } else {
                    self.set(&k, |r| {
                        r.status = RunStatus::Stopped;
                        r.procs.clear();
                        r.stopped_at = Some(crate::disk::now_secs());
                        r.note = Some("the external server exited while the daemon was down".into());
                    });
                }
                continue;
            }
            let all_alive = rec.procs.iter().all(supervisor::owned_and_alive);
            if all_alive && rec.status == RunStatus::Running {
                self.activity.touch(&rec.spec.id);
                continue;
            }
            let res = supervisor::stop_procs(&rec.procs, crate::settings::stop_grace()).await;
            // Processes that could not be stopped stay recorded, so a later stop can retry (review #9).
            let left = retained_after_stop(&rec.procs, res.is_err(), &supervisor::unresolved);
            self.set(&k, |r| {
                r.status = if left.is_empty() { RunStatus::Stopped } else { RunStatus::Crashed };
                r.procs = left.clone();
                if left.is_empty() {
                    r.stopped_at = Some(crate::disk::now_secs());
                    r.note = Some("stopped after a daemon restart".into());
                } else {
                    r.note = Some(match &res {
                        Err(e) => format!("after a daemon restart some processes could not be stopped or proven to be this run's: {e:#}"),
                        Ok(()) => "some processes survived the stop after a daemon restart; stop the run again".to_string(),
                    });
                }
            });
        }
        // Reconciled states are on disk before the daemon serves its first request.
        if let Err(e) = self.persist_durable().await {
            eprintln!("setu: saving reconciled run states failed: {e:#}");
        }
    }

    fn set(&self, k: &str, f: impl FnOnce(&mut RunRecord)) {
        {
            let mut inner = self.lock();
            if let Some(r) = inner.state.runs.get_mut(k) {
                f(r);
            }
        }
        self.persist();
    }

    /// Snapshot under the lock, write on the blocking pool in one transaction. Snapshots are
    /// versioned so a slow older write can never overwrite a newer one.
    fn persist(&self) {
        let (snap, ver) = self.snapshot_state();
        let (written, db) = (self.written.clone(), self.db.clone());
        let job = move || {
            if let Err(e) = write_snapshot(&db, &written, &snap, ver, &mut |_| Ok(())) {
                eprintln!("setu: saving state failed: {e:#}");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(job);
            }
            Err(_) => job(),
        }
    }

    /// Like `persist`, but awaited: a failure is returned, so a lifecycle step is only reported
    /// done once its ownership records are on disk (review #15).
    async fn persist_durable(self: &Arc<Self>) -> Result<()> {
        #[cfg(test)]
        if self.fail_persist.load(std::sync::atomic::Ordering::SeqCst) {
            bail!("injected persistence failure");
        }
        let (snap, ver) = self.snapshot_state();
        let (written, db) = (self.written.clone(), self.db.clone());
        tokio::task::spawn_blocking(move || write_snapshot(&db, &written, &snap, ver, &mut |_| Ok(()))).await?
    }

    fn snapshot_state(&self) -> (State, u64) {
        let mut inner = self.lock();
        inner.version += 1;
        (inner.state.clone(), inner.version)
    }

    /// Register (or refresh) the run record for a worktree and return its key and spec.
    /// Shared by `up`, `worktree.new`, `worktree.adopt` and `worktree.restore`.
    fn register(&self, cfg: &ProjectConfig, worktree: &Path, run: &str) -> Result<(String, RunSpec)> {
        self.register_seeded(cfg, worktree, run, None, RunStatus::Stopped).map(|(k, s, _)| (k, s))
    }

    /// `register`, optionally pre-leasing `seed` as the run's `web` port (import of a v1 port).
    /// The third value says whether the seed was used. A seed is refused when the run already
    /// has a lease, the port is outside 1024..=65535, reserved, leased to another run, or busy.
    fn register_seeded(&self, cfg: &ProjectConfig, worktree: &Path, run: &str, seed: Option<u16>, initial: RunStatus) -> Result<(String, RunSpec, Option<bool>)> {
        // Probing the port is slow-ish; do it before the state lock.
        // A busy port still counts as free for a seed when it is this worktree's own dev server.
        let seed_free = seed.map(|p| ports::port_free(p) || procinfo::external_listener(worktree, p).is_some());
        // Disk and git work happens before the state lock is taken (review #18).
        let fresh = config::load_all().ok();
        if let Some(f) = &fresh {
            self.journal_config_changes(f)?;
        }
        let id = RunId { project: cfg.project.clone(), run: run.to_string() };
        let layers = read_layers(&cfg.project, &id)?;
        let mut inner = self.lock();
        if let Some(fresh) = fresh {
            domains_refresh(&fresh);
            inner.cfg_stamps.clear();
            inner.configs = fresh;
        }
        let mut leases = inner.state.leases.clone();
        let k0 = key(&id);
        let mut seeded = None;
        if let Some(p) = seed {
            let wants_web = cfg.ports.iter().any(|n| n == "web");
            let sane = (1024..=65535).contains(&p) && ![80, 7777, 15353].contains(&p);
            let taken = leases.iter().any(|(rk, m)| *rk != k0 && m.values().any(|x| *x == p));
            if !wants_web || leases.contains_key(&k0) {
                seeded = Some(leases.get(&k0).and_then(|m| m.get("web")) == Some(&p));
            } else if sane && !taken && seed_free == Some(true) {
                leases.insert(k0.clone(), BTreeMap::from([("web".to_string(), p)]));
                seeded = Some(true);
            } else {
                seeded = Some(false);
            }
        }
        let spec = build_spec_reclaiming(&inner, cfg, worktree, run, &mut leases, &layers)?;
        inner.state.leases = leases;
        let k = key(&spec.id);
        for host in std::iter::once(&spec.host).chain(spec.aliases.iter()) {
            if let Some(other) = inner.hosts.get(host) {
                if other != &k {
                    bail!("host {host} already belongs to run {other}");
                }
            }
        }
        if let Some(existing) = inner.state.runs.get(&k) {
            if existing.spec.worktree != worktree {
                bail!("run name {k} already belongs to {}; rename one of the worktrees", existing.spec.worktree.display());
            }
        }
        let rec = inner.state.runs.entry(k.clone()).or_insert_with(|| RunRecord {
            spec: spec.clone(),
            status: initial,
            pinned: false,
            procs: vec![],
            note: None,
            // A new run is stopped when Setu first sees it; recording that gives disk clean and
            // auto-removal an age to work from even if Setu never starts it.
            stopped_at: Some(crate::disk::now_secs()),
            env_hash: None,
            last_started_at: None,
            last_request_at: None,
            custom_aliases: vec![],
        });
        rec.spec = spec.clone();
        inner.rebuild_hosts();
        drop(inner);
        self.persist();
        Ok((k, spec, seeded))
    }

    /// `setu import-v1`: register one existing worktree (no install, no start), keeping its v1
    /// port when `port` is free and sane. Idempotent.
    pub async fn import_adopt(self: &Arc<Self>, actor: &str, project: &str, path: &Path, port: Option<u16>) -> Result<Value> {
        let (p, name) = (path.to_path_buf(), project.to_string());
        let me = Arc::clone(self);
        let (k, spec, seeded) = tokio::task::spawn_blocking(move || -> Result<(String, RunSpec, Option<bool>)> {
            let configs = config::load_all()?;
            let cfg = configs.iter().find(|c| c.project == name).ok_or_else(|| anyhow!("no project config named {name}"))?;
            let (wt, run) = worktree::adopt_check(cfg, &p)?;
            me.register_seeded(cfg, &wt, &run, port, RunStatus::Stopped)
        })
        .await??;
        // A v1 dev server that is still up on the kept port becomes a running (external) run right away.
        if let (Some(port), true) = (spec.web_port, seeded == Some(true)) {
            let (me, k2, wt) = (Arc::clone(self), k.clone(), spec.worktree.clone());
            let _ = tokio::task::spawn_blocking(move || {
                me.mark_external_found(&k2, &procinfo::v1_group(&wt, port, None), port);
            })
            .await;
        }
        worktree::audit(actor, None, "adopt", &k, json!({ "path": spec.worktree, "import_v1": true }));
        Ok(json!({ "run": k, "url": spec.url, "port": spec.ports.get("web"), "port_kept": seeded.unwrap_or(false), "worktree": spec.worktree }))
    }

    /// Copy each run's last proxied-request time from the in-memory tracker into its record,
    /// at most once a minute per run (the record is persisted on every change).
    fn record_request_times(&self) {
        let updates: Vec<(String, u64)> = {
            let inner = self.lock();
            inner
                .state
                .runs
                .iter()
                .filter_map(|(k, r)| {
                    let t = self.activity.last_request_unix(&r.spec.id)?;
                    let due = r.last_request_at.is_none_or(|p| t >= p + 60);
                    due.then(|| (k.clone(), t))
                })
                .collect()
        };
        for (k, t) in updates {
            self.set(&k, |r| r.last_request_at = Some(t));
        }
    }

    /// Blocking. The unix second before which no log file and no live process can still hold a
    /// value that was superseded then: the oldest of every log's data floor (rotation retires the
    /// bytes) and the start of every run that still has processes.
    fn history_horizon(&self) -> u64 {
        fn walk(dir: &Path, h: &mut u64) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                match e.file_type() {
                    Ok(t) if t.is_dir() => walk(&p, h),
                    Ok(t) if t.is_file() => *h = (*h).min(supervisor::log_data_floor(&p)),
                    _ => {}
                }
            }
        }
        let mut h = crate::db::now_secs();
        for r in self.lock().state.runs.values() {
            if !r.procs.is_empty() || matches!(r.status, RunStatus::Starting | RunStatus::Running | RunStatus::Stopping) {
                h = h.min(r.last_started_at.unwrap_or(0));
            }
        }
        walk(&paths::logs_dir(), &mut h);
        h
    }

    /// Retire redaction-history values that no existing log or live process can still hold.
    pub async fn prune_redaction_history(self: &Arc<Self>) {
        let me = Arc::clone(self);
        match tokio::task::spawn_blocking(move || env::prune_history(me.history_horizon())).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => eprintln!("setu: pruning the redaction history failed: {e:#}"),
            Err(e) => eprintln!("setu: pruning the redaction history failed: {e}"),
        }
    }

    /// Every `runs.check_every` (10 s by default): idle stop, crash detection for adopted procs, log rotation.
    pub async fn sweep(self: &Arc<Self>) {
        self.record_request_times();
        // Runs whose own dev server is already up outside Setu show as running (external).
        let me = Arc::clone(self);
        let _ = tokio::task::spawn_blocking(move || me.detect_external_all()).await;
        let runs: Vec<(String, RunRecord)> = self.lock().state.runs.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
        for (k, r) in runs {
            for p in &r.spec.procs {
                let _ = supervisor::rotate_log(&p.log_path, crate::settings::log_max());
            }
            if r.status != RunStatus::Running {
                continue;
            }
            // A run with no procs (a project with no dev server) is not a crash.
            if r.procs.is_empty() && r.spec.procs.is_empty() {
                self.set(&k, |x| {
                    if x.status == RunStatus::Running && x.procs.is_empty() {
                        x.status = RunStatus::Stopped;
                        x.note = None;
                    }
                });
                continue;
            }
            // An external server is never crash-stopped or idle-stopped by Setu; if it exits the run is simply stopped.
            if r.procs.iter().any(supervisor::is_external) {
                // The run lives while the listener's group (or bare listener) lives.
                let listener_alive = r.procs.iter().any(|p| p.name == supervisor::EXTERNAL_PROC && supervisor::external_alive(p));
                if !listener_alive {
                    // Remaining v1 sidecar groups are stopped with the same re-proof as Down.
                    let mut stuck = false;
                    for p in r.procs.iter().filter(|p| p.name == supervisor::EXTERNAL_SIDECAR) {
                        if supervisor::stop_external(p, &r.spec.worktree, r.spec.web_port.unwrap_or(0), crate::settings::stop_grace()).await.is_err() {
                            stuck = true;
                        }
                    }
                    if !stuck {
                        self.set(&k, |x| {
                            if x.status == RunStatus::Running && x.procs.iter().all(supervisor::is_external) {
                                x.status = RunStatus::Stopped;
                                x.procs.clear();
                                x.stopped_at = Some(crate::disk::now_secs());
                                x.note = Some("the server that was running outside Setu exited".into());
                            }
                        });
                    }
                }
                continue;
            }
            // Track children that left their group, so stop can still reach them.
            let mut procs = r.procs.clone();
            procs.iter_mut().for_each(supervisor::refresh_escaped);
            if procs != r.procs {
                self.set(&k, |x| {
                    if x.procs.iter().map(|p| p.pid).eq(procs.iter().map(|p| p.pid)) {
                        x.procs = procs.clone();
                    }
                });
            }
            // Adopted runs have no exit watcher: a dead web proc means the run is down.
            let web_name = r.spec.procs.iter().find(|p| p.port.is_some() && p.port == r.spec.web_port).map(|p| p.name.clone());
            let web_dead = match &web_name {
                Some(n) => !r.procs.iter().any(|p| &p.name == n && supervisor::owned_and_alive(p)),
                // Without a web proc the run lives while an autostart proc does; a run whose procs are
                // all on-demand has nothing that must stay alive.
                None => r.spec.procs.iter().any(|p| p.autostart) && !r.procs.iter().any(supervisor::owned_and_alive),
            };
            if web_dead {
                let _ = self.stop(&k, RunStatus::Crashed).await;
                self.set(&k, |x| x.note = Some("the web process is gone".into()));
                continue;
            }
            if r.pinned {
                continue;
            }
            if self.activity.claim_idle_stop(&r.spec.id, r.spec.idle) {
                let _ = self.stop(&k, RunStatus::Stopped).await;
                self.set(&k, |x| x.note = Some("stopped after idle".into()));
                self.activity.release_idle_stop(&r.spec.id);
            }
        }
    }

    pub fn describe(&self, k: &str) -> Result<Value> {
        let inner = self.lock();
        let r = inner.state.runs.get(k).ok_or_else(|| anyhow!("unknown run {k}"))?;
        Ok(run_json(&self.db, k, r, inner.no_server(r)))
    }

    /// `describe` on the blocking pool (it reads the claim from the database).
    pub async fn describe_async(self: &Arc<Self>, k: &str) -> Result<Value> {
        let (me, k) = (Arc::clone(self), k.to_string());
        tokio::task::spawn_blocking(move || me.describe(&k)).await?
    }

    pub fn list(&self) -> Value {
        let gcfg = globalcfg::GlobalConfig::load().ok();
        let auto = autoremove::load_state(&self.db).ok();
        // Configs are read from disk first (never under the state lock): staleness is judged
        // against what a start would use now, and an invalid edit is reported, not hidden (review B9).
        let projects: std::collections::BTreeSet<String> = self.lock().state.runs.values().map(|r| r.spec.id.project.clone()).collect();
        let fresh: BTreeMap<String, Result<ProjectConfig, String>> = projects.into_iter().map(|p| (p.clone(), self.fresh_config(&p).map_err(|e| format!("{e:#}")))).collect();
        let inner = self.lock();
        let mut leases = inner.state.leases.clone();
        Value::Array(
            inner
                .state
                .runs
                .iter()
                .map(|(k, r)| {
                    // A running run whose env would differ if started now needs a restart.
                    let live = matches!(r.status, RunStatus::Running | RunStatus::Starting) && r.env_hash.is_some();
                    let (stale, config_error) = if !live {
                        (false, None)
                    } else {
                        match fresh.get(&r.spec.id.project) {
                            Some(Ok(cfg)) => match build_spec(cfg, &r.spec.worktree, &r.spec.id.run, &mut leases) {
                                Ok(spec) => (Some(env::env_hash(&spec.env)) != r.env_hash, None),
                                Err(e) => (true, Some(format!("{e:#}"))),
                            },
                            Some(Err(e)) => (true, Some(e.clone())),
                            None => (false, None),
                        }
                    };
                    let mut v = run_json(&self.db, k, r, inner.no_server(r));
                    v["stale_env"] = json!(stale);
                    v["config_error"] = json!(config_error);
                    v["removal"] = match (&gcfg, &auto) {
                        (Some(g), Some(a)) => autoremove::removal_json(a, k, &g.auto_remove, r.pinned),
                        _ => Value::Null,
                    };
                    v
                })
                .collect(),
        )
    }

    /// `setu alias <run> <host>`: route one more hostname to a run (any run, branches included).
    /// Persisted with the run; dropped when the run is removed or forgotten. Returns warnings
    /// (for example that nothing resolves the name yet).
    pub async fn alias_add(self: &Arc<Self>, actor: &str, client: Option<&str>, k: &str, raw: &str) -> Result<Value> {
        let host = config::validate_custom_host(raw)?;
        let (url, warnings, added) = {
            let mut inner = self.lock();
            let r = inner.state.runs.get(k).ok_or_else(|| anyhow!("{k} is not registered; run `setu up` in its worktree first"))?;
            let url = r.spec.url.replacen(&r.spec.host, &host, 1);
            if let Some((owner, how)) = inner.host_owner(&host) {
                if owner == k && how == "a custom alias" {
                    return Ok(json!({ "run": k, "host": host, "url": url, "added": false, "warnings": [] }));
                }
                bail!("{host} is already {how} of run {owner}{}", if owner == k { " (it already routes there)" } else { "" });
            }
            let mut warnings = Vec::new();
            if !inner.host_is_served(&host) {
                warnings.push(format!(
                    "nothing resolves {host} yet: add its domain as a project `domain`, or run `setu setup` to install a resolver for it (`.test` is recommended over `.local`)"
                ));
            }
            if let Some(r) = inner.state.runs.get_mut(k) {
                r.custom_aliases.push(host.clone());
            }
            inner.rebuild_hosts();
            (url, warnings, true)
        };
        if let Err(e) = self.persist_durable().await {
            let mut inner = self.lock();
            if let Some(r) = inner.state.runs.get_mut(k) {
                r.custom_aliases.retain(|a| *a != host);
            }
            inner.rebuild_hosts();
            return Err(e.context("saving the alias"));
        }
        worktree::audit(actor, client, "alias-add", k, json!({ "host": host }));
        Ok(json!({ "run": k, "host": host, "url": url, "added": added, "warnings": warnings }))
    }

    /// `setu alias rm <run> <host>`: drop a custom alias. Config aliases come from the project file.
    pub async fn alias_remove(self: &Arc<Self>, actor: &str, client: Option<&str>, k: &str, raw: &str) -> Result<Value> {
        let host = raw.trim().to_lowercase();
        {
            let mut inner = self.lock();
            let r = inner.state.runs.get_mut(k).ok_or_else(|| anyhow!("{k} is not registered"))?;
            if !r.custom_aliases.contains(&host) {
                if r.spec.aliases.contains(&host) {
                    bail!("{host} is a config alias of {k}; remove it from `aliases` in the project config");
                }
                bail!("{host} is not a custom alias of {k}; see `setu alias ls {k}`");
            }
            r.custom_aliases.retain(|a| *a != host);
            inner.rebuild_hosts();
        }
        self.persist_durable().await?;
        worktree::audit(actor, client, "alias-remove", k, json!({ "host": host }));
        Ok(json!({ "run": k, "host": host, "removed": true }))
    }

    /// Every extra host (config and custom) of one run, or of all runs.
    pub fn alias_list(&self, k: Option<&str>) -> Result<Value> {
        let inner = self.lock();
        if let Some(k) = k {
            if !inner.state.runs.contains_key(k) {
                bail!("{k} is not registered");
            }
        }
        let mut out = Vec::new();
        for (key, r) in &inner.state.runs {
            if k.is_some_and(|k| k != key) {
                continue;
            }
            for (host, source) in alias_sources(r) {
                out.push(json!({ "run": key, "host": host, "source": source, "url": r.spec.url.replacen(&r.spec.host, &host, 1) }));
            }
        }
        Ok(Value::Array(out))
    }

    pub fn pin(&self, wanted: &str, on: bool) -> Result<Value> {
        let k = self.lock().resolve_key(wanted)?;
        self.set(&k, |r| r.pinned = on);
        self.describe(&k)
    }

    pub fn resolve(&self, wanted: &str) -> Result<String> {
        self.lock().resolve_key(wanted)
    }

    pub fn run_for_path(&self, path: &Path) -> Result<String> {
        let configs = self.lock().configs.clone();
        let (cfg, worktree) = naming::find_worktree(&configs, path)?
            .ok_or_else(|| anyhow!("{} is not inside a configured worktree", path.display()))?;
        let run = naming::run_for(cfg, &worktree);
        Ok(format!("{}/{run}", cfg.project))
    }

    /// Every worktree of every configured project, with what Setu knows about it.
    fn snapshot(&self) -> (Vec<ProjectConfig>, BTreeMap<String, RunRecord>) {
        let inner = self.lock();
        (inner.configs.clone(), inner.state.runs.clone())
    }

    // ------------------------------------------------------------ slice 7: worktrees and claims

    /// A run whose processes are all servers Setu took over rather than started.
    pub fn is_external_run(&self, k: &str) -> bool {
        self.lock().state.runs.get(k).is_some_and(|r| !r.procs.is_empty() && r.procs.iter().all(supervisor::is_external))
    }

    pub fn running_keys(&self) -> Vec<String> {
        self.lock()
            .state
            .runs
            .iter()
            .filter(|(_, r)| !r.procs.is_empty())
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// Every worktree of every project, paired with Setu's record of it (blocking: runs git).
/// Add the MCP client name (from its initialize handshake) to an audit entry.
fn with_client(mut extra: Value, client: Option<&str>) -> Value {
    if let (Some(c), Some(o)) = (client, extra.as_object_mut()) {
        o.insert("client".into(), json!(c));
    }
    extra
}

/// `{holder, stale, pid, since}` for the run's claim, or null.
fn claim_json(db: &Db, k: &str) -> Value {
    match claims::get(db, k) {
        Ok(Some(c)) => json!({ "holder": c.holder, "stale": claims::is_stale(&c, claims::now()), "pid": c.pid, "since": c.created, "heartbeat": c.heartbeat, "start_time_unknown": claims::start_unknown(&c) }),
        Ok(None) => Value::Null,
        Err(_) => json!({ "holder": "(unreadable)", "stale": false }),
    }
}

/// (host, "config" | "custom") for every extra host of a run.
fn alias_sources(r: &RunRecord) -> Vec<(String, &'static str)> {
    r.spec.aliases.iter().map(|a| (a.clone(), "config")).chain(r.custom_aliases.iter().map(|a| (a.clone(), "custom"))).collect()
}

/// Each configured proc with how it stands: `running`, `off` (on-demand and not started), `exited`
/// (it ran and is gone while the run is up) or `stopped` (the run is down).
fn proc_states(r: &RunRecord) -> Vec<Value> {
    let up = matches!(r.status, RunStatus::Running | RunStatus::Starting);
    r.spec
        .procs
        .iter()
        .map(|p| {
            let live = r.procs.iter().any(|x| x.name == p.name && supervisor::unresolved(x));
            let state = match (live, p.autostart, up) {
                (true, ..) => "running",
                (false, false, _) => "off",
                (false, true, true) if r.status == RunStatus::Starting => "starting",
                (false, true, true) => "exited",
                (false, true, false) => "stopped",
            };
            json!({ "name": p.name, "state": state, "autostart": p.autostart })
        })
        .collect()
}

fn run_json(db: &Db, k: &str, r: &RunRecord, no_server: bool) -> Value {
    let ram = if r.procs.is_empty() { 0 } else { supervisor::run_footprint(&r.procs) };
    // A project with no procs has no URL to open: its status is `no-server` and the note says what to add.
    let (status, url, note) = if no_server {
        (json!("no-server"), Value::Null, Some(no_server_msg(k, &r.spec.id.project)))
    } else {
        (json!(r.status), json!(r.spec.url), r.note.clone())
    };
    json!({
        "run": k,
        "url": url,
        "aliases": alias_sources(r).into_iter().map(|(h, _)| h).collect::<Vec<_>>(),
        "alias_sources": alias_sources(r).into_iter().map(|(host, source)| json!({ "host": host, "source": source })).collect::<Vec<_>>(),
        "external": r.procs.iter().any(supervisor::is_external),
        "status": status,
        "pinned": r.pinned,
        "profile": env::get_value(&env::Scope::Worktree(r.spec.id.clone()), env::PROFILE_VAR).ok().flatten(),
        "ram_bytes": ram,
        "ports": r.spec.ports,
        "worktree": r.spec.worktree,
        "procs": r.procs.iter().map(|p| json!({"name": p.name, "pid": p.pid})).collect::<Vec<_>>(),
        "proc_states": proc_states(r),
        "note": note,
        "claim": claim_json(db, k),
    })
}

impl Routes for Daemon {
    fn lookup(&self, host: &str) -> Lookup {
        let inner = self.lock();
        let Some(k) = inner.hosts.get(host) else { return Lookup::Unknown };
        let Some(r) = inner.state.runs.get(k) else { return Lookup::Unknown };
        let run = r.spec.id.clone();
        if inner.no_server(r) {
            return Lookup::NoServer { run };
        }
        match (r.status, r.spec.web_port) {
            (RunStatus::Running, Some(port)) => Lookup::Up { run, port },
            // Procs without a port: it runs, but there is nothing for a browser to reach.
            (RunStatus::Running, None) => Lookup::NoHttp { run },
            (RunStatus::Starting, _) | (RunStatus::Stopping, _) => Lookup::Starting { run },
            (RunStatus::Preparing, _) => Lookup::Preparing { installing: inner.installing.contains(k.as_str()), run },
            (RunStatus::SetupFailed, _) => Lookup::SetupFailed { run },
            _ => Lookup::Down { run },
        }
    }

    fn request_start(&self, run: &RunId) -> std::result::Result<(), String> {
        // Needs an Arc to spawn; the daemon registers itself in `handle()` at startup.
        let k = key(run);
        {
            let inner = self.lock();
            let r = inner.state.runs.get(&k).ok_or("unknown run")?;
            if inner.no_server(r) {
                return Err(no_server_msg(&k, &run.project));
            }
            match r.status {
                RunStatus::Preparing => return Err(format!("{k} is still being prepared (setup is running)")),
                RunStatus::SetupFailed => return Err(format!("setup failed for {k}; run `setu retry-setup {k}`")),
                _ => {}
            }
            if !matches!(r.status, RunStatus::Running | RunStatus::Starting) {
                let cfg = inner.config(&run.project).map_err(|e| e.to_string())?;
                if inner.up_count(&run.project) >= cfg.max_running {
                    return Err(format!(
                        "{} already has {} runs up. Stop one with `setu down <run>` first.",
                        run.project, cfg.max_running
                    ));
                }
            }
        }
        let me = SELF.get().cloned().ok_or("daemon not ready")?;
        tokio::spawn(async move {
            if let Err(e) = me.start(&k).await {
                eprintln!("setu: on-demand start of {k} failed: {e:#}");
            }
        });
        Ok(())
    }
}

/// Plugs the daemon's state into `worktree::rm`. Runs on the blocking pool; `stop` re-enters the runtime.
struct DaemonHost {
    d: Arc<Daemon>,
    key: String,
    rt: tokio::runtime::Handle,
}

impl worktree::RmHost for DaemonHost {
    fn stop(&self) -> Result<()> {
        if !self.d.lock().state.runs.contains_key(&self.key) {
            return Ok(());
        }
        self.rt.block_on(self.d.stop(&self.key, RunStatus::Stopped))
    }
    fn claim_holder(&self) -> Option<String> {
        claims::live_holder(&self.d.db, &self.key, claims::now())
    }
    fn running(&self) -> Option<String> {
        let inner = self.d.lock();
        match inner.state.runs.get(&self.key).map(|r| r.status) {
            Some(st @ (RunStatus::Running | RunStatus::Starting | RunStatus::Stopping | RunStatus::Preparing)) => Some(format!("{st:?}").to_lowercase()),
            _ => None,
        }
    }
    /// In memory only; `commit_teardown` writes the result together with the lease and marker.
    fn drop_state(&self) -> Result<()> {
        let id = {
            let mut inner = self.d.lock();
            let id = inner.state.runs.remove(&self.key).map(|r| r.spec.id);
            inner.rebuild_hosts();
            id
        };
        if let Some(id) = id {
            self.d.activity.forget(&id);
        }
        Ok(())
    }
    fn release_lease(&self) -> Result<()> {
        self.d.lock().state.leases.remove(&self.key);
        Ok(())
    }
    fn commit_teardown(&self, db: &Db, extra: &mut dyn FnMut(&crate::db::Conn) -> Result<()>) -> Result<()> {
        let (snap, ver) = self.d.snapshot_state();
        write_snapshot(db, &self.d.written, &snap, ver, extra)
    }
}

/// Write a state snapshot (if it is newer than the last one written) and `extra`, in one transaction.
/// `extra` always runs: it is the part of a change that must not be skipped when a newer snapshot already landed.
fn write_snapshot(db: &Db, written: &Mutex<u64>, snap: &State, ver: u64, extra: &mut dyn FnMut(&crate::db::Conn) -> Result<()>) -> Result<()> {
    let mut w = written.lock().unwrap_or_else(|e| e.into_inner());
    db.tx(|tx| {
        if ver > *w {
            state::save_tx(tx, snap)?;
        }
        extra(tx)
    })?;
    if ver > *w {
        *w = ver;
    }
    Ok(())
}

static SELF: std::sync::OnceLock<Arc<Daemon>> = std::sync::OnceLock::new();

/// Domains the built-in DNS answers for: every project domain except *.localhost.
fn dns_domains() -> Arc<std::sync::RwLock<Vec<String>>> {
    static D: std::sync::OnceLock<Arc<std::sync::RwLock<Vec<String>>>> = std::sync::OnceLock::new();
    D.get_or_init(|| Arc::new(std::sync::RwLock::new(Vec::new()))).clone()
}

fn domains_refresh(configs: &[ProjectConfig]) {
    let list: Vec<String> = configs.iter().map(|c| c.domain.to_lowercase()).filter(|d| !d.ends_with("localhost")).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    if let Ok(mut w) = dns_domains().write() {
        *w = list;
    }
}

/// flock(2) on state_dir/daemon.lock; released by the kernel when the daemon exits.
fn single_instance_lock() -> Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let dir = paths::state_dir();
    std::fs::create_dir_all(&dir)?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("daemon.lock"))?;
    // SAFETY: flock on a valid fd we own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        bail!("another setu daemon is already running");
    }
    Ok(f)
}

/// Who listens on a TCP port, for the log line and doctor: "caddy (pid 123)". Best effort.
pub fn port_holder(port: u16) -> Option<String> {
    let out = std::process::Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut pid, mut name) = (None, None);
    for l in text.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid.get_or_insert(p.to_string());
        } else if let Some(c) = l.strip_prefix('c') {
            name.get_or_insert(c.to_string());
        }
    }
    Some(match (name, pid) {
        (Some(n), Some(p)) => format!("{n} (pid {p})"),
        (None, Some(p)) => format!("pid {p}"),
        _ => return None,
    })
}

/// Bind the proxy. Config `proxy_port` wins and must succeed. Otherwise try the wildcard :80
/// (IPv4 and IPv6 sockets, so both work as with v1's Caddy; loopback-only peers
/// are enforced by the proxy) and fall back to loopback :7777 on both 127.0.0.1 and ::1.
async fn bind_proxy() -> Result<(Vec<tokio::net::TcpListener>, &'static str, u16, globalcfg::ProxyBinding)> {
    if crate::cloud::enabled() {
        let port = globalcfg::GlobalConfig::load()?.proxy_port.unwrap_or(globalcfg::FALLBACK_PROXY_PORT);
        let ls = crate::proxy::bind_loopback(port).with_context(|| format!("binding cloud proxy on 127.0.0.1:{port}; choose a free proxy_port in local config"))?;
        return Ok((ls, "127.0.0.1", port, globalcfg::ProxyBinding { port, fallback_reason: None }));
    }
    if let Some(p) = globalcfg::GlobalConfig::load().ok().and_then(|c| c.proxy_port) {
        let (ls, ip) = if p < 1024 {
            (crate::proxy::bind_wildcard(p).with_context(|| format!("binding the proxy on port {p}"))?, "*")
        } else {
            (crate::proxy::bind_loopback(p).with_context(|| format!("binding the proxy on 127.0.0.1:{p}"))?, "127.0.0.1")
        };
        return Ok((ls, ip, p, globalcfg::ProxyBinding { port: p, fallback_reason: None }));
    }
    let want = globalcfg::DEFAULT_PROXY_PORT;
    match crate::proxy::bind_wildcard(want) {
        Ok(ls) => Ok((ls, "*", want, globalcfg::ProxyBinding { port: want, fallback_reason: None })),
        Err(e) => {
            let why = match port_holder(want) {
                Some(h) => format!("port {want} is held by {h}"),
                None => format!("port {want} is not available ({e})"),
            };
            let fb = globalcfg::FALLBACK_PROXY_PORT;
            eprintln!("setu daemon: {why}; serving the proxy on 127.0.0.1:{fb} instead. Free port {want} and restart the daemon to use it.");
            let ls = crate::proxy::bind_loopback(fb).with_context(|| format!("{why}, and the fallback 127.0.0.1:{fb} failed"))?;
            Ok((ls, "127.0.0.1", fb, globalcfg::ProxyBinding { port: fb, fallback_reason: Some(why) }))
        }
    }
}

/// Setu.app update after an upgrade, off the async threads. `true` = the app is running, so try again later.
async fn update_app(first: bool) -> bool {
    use crate::app::{self, AutoUpdate};
    let res = tokio::task::spawn_blocking(|| {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
        Some(app::auto_update(&app::Ctx { home, bundled: app::find_bundled(), running: &app::is_running }))
    })
    .await;
    match res {
        Ok(Some(AutoUpdate::Updated(v))) => {
            eprintln!("setu daemon: updated ~/Applications/Setu.app to {v}");
            false
        }
        Ok(Some(AutoUpdate::Pending)) => {
            if first {
                eprintln!("setu daemon: Setu.app update pending; it finishes once Setu.app is quit");
            }
            true
        }
        Ok(Some(AutoUpdate::Failed(e))) => {
            eprintln!("setu daemon: Setu.app update failed: {e}");
            false
        }
        _ => false,
    }
}

/// Run the daemon until SIGINT/SIGTERM or until its own binary is replaced (an upgrade). Stops every run
/// it started on the way out when `stop_runs_on_exit` is set. Returns the process exit code: 0, or
/// `selfupdate::RESTART_EXIT_CODE` so launchd restarts the daemon from the new binary.
pub async fn run() -> Result<i32> {
    // One daemon only: hold an exclusive lock for our lifetime, before touching state.
    let _lock = single_instance_lock()?;
    let (listeners, bind_ip, proxy_port, binding) = bind_proxy().await?;
    globalcfg::set_effective_proxy_port(proxy_port);
    if let Ok(text) = serde_json::to_string(&binding) {
        let _ = std::fs::write(globalcfg::proxy_binding_path(), text);
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ExitEvent>();
    let daemon = tokio::task::spawn_blocking(move || Daemon::new(tx)).await??;
    let _ = SELF.set(Arc::clone(&daemon));
    daemon.adopt().await;
    let routes: Arc<dyn Routes> = daemon.clone();
    let activity = daemon.activity.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::proxy::serve_all(listeners, routes, activity).await {
            eprintln!("setu: proxy stopped: {e:#}");
        }
    });
    let api_daemon = daemon.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::api::serve(api_daemon).await {
            eprintln!("setu: api stopped: {e:#}");
        }
    });
    let exit_daemon = daemon.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            exit_daemon.on_exit(ev).await;
        }
    });
    // DNS for custom project domains (not *.localhost), for /etc/resolver/<domain>.
    let dns_port = crate::globalcfg::GlobalConfig::load().map(|c| c.dns_port).unwrap_or(15353);
    let domains = dns_domains();
    domains_refresh(&daemon.lock().configs);
    if !crate::cloud::enabled() {
        tokio::spawn(async move {
            if let Err(e) = crate::dns::serve(dns_port, domains).await {
                eprintln!("setu: DNS on 127.0.0.1:{dns_port} unavailable: {e:#}");
            }
        });
    }
    eprintln!("setu daemon: proxy on http://{bind_ip}:{proxy_port}, socket {}", paths::socket_path().display());
    // Serving now: bring an installed Setu.app up to the bundled version (never quits or opens it).
    let app_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if !crate::cloud::enabled() {
        let pending = app_pending.clone();
        crate::prio::spawn(async move { pending.store(update_app(true).await, std::sync::atomic::Ordering::SeqCst) });
    }
    let watch = (!crate::cloud::enabled()).then(crate::selfupdate::Watch::from_env).flatten();
    if let Some(w) = &watch {
        eprintln!("setu daemon: watching {} for an upgrade", w.path().display());
    }
    let maint_every = crate::selfupdate::maintenance_every();
    // Self-upgrade: only a daemon Homebrew started (the watched opt link), never a sandbox.
    let brew = watch.as_ref().and_then(|w| crate::selfupdate::brew_for(w.path())).filter(|_| std::env::var_os("SETU_HOME").is_none());
    let upgrading = &crate::selfupdate::UPGRADING;
    let started = std::time::Instant::now();
    let mut maint = tokio::time::interval_at(tokio::time::Instant::now() + maint_every, maint_every);
    let mut exit_code = 0;

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // The three periods are settings: each loop turn re-reads them and restarts a timer whose
    // period changed, counting from now.
    let mut sweep_every = crate::settings::check_every();
    let mut tick = tokio::time::interval(sweep_every);
    // Hourly by default: clean regenerable items of stopped, Setu-managed runs past their policy.
    let mut disk_every = crate::settings::disk_clean_every();
    let mut disk_tick = tokio::time::interval(disk_every);
    let hourly_busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Hourly by default, and not at startup: opt-in auto-removal of merged or long-idle worktrees.
    let mut ar_every = crate::settings::auto_remove_every();
    let mut ar_tick = tokio::time::interval_at(tokio::time::Instant::now() + ar_every, ar_every);
    // The usage ledger's sampler, off the runtime thread.
    let mut usage_every = crate::settings::usage_sample_every();
    let mut usage_tick = tokio::time::interval(usage_every);
    // Git maintenance for managed repos: its own timer and busy flag, since one repo's repack can
    // take minutes and must not hold up disk clean or adoption. The first pass waits one period.
    let mut git_every = crate::settings::git_maintenance_every();
    let mut git_tick = tokio::time::interval_at(tokio::time::Instant::now() + git_every, git_every);
    let git_busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Owning the config keys: at start, whenever the setting flips, and again on the next turn
    // after a try that failed (git's config lock held by another git).
    let mut owning = crate::settings::git_own_maintenance();
    let reconcile_due = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let reconciling = Arc::new(std::sync::atomic::AtomicBool::new(false));
    loop {
        if crate::settings::git_own_maintenance() != owning {
            owning = !owning;
            reconcile_due.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if reconcile_due.load(std::sync::atomic::Ordering::SeqCst) && !reconciling.swap(true, std::sync::atomic::Ordering::SeqCst) {
            reconcile_due.store(false, std::sync::atomic::Ordering::SeqCst);
            let (d, due, busy) = (daemon.clone(), reconcile_due.clone(), reconciling.clone());
            crate::prio::spawn_blocking(move || {
                let (_, failed) = d.reconcile_git_maintenance();
                if failed {
                    due.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                busy.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        }
        let want_git = crate::settings::git_maintenance_every();
        if want_git != git_every {
            git_every = want_git;
            git_tick = tokio::time::interval_at(tokio::time::Instant::now() + git_every, git_every);
        }

        let want_usage = crate::settings::usage_sample_every();
        if want_usage != usage_every {
            usage_every = want_usage;
            usage_tick = tokio::time::interval(usage_every);
        }
        let (want_sweep, want_disk, want_ar) = (crate::settings::check_every(), crate::settings::disk_clean_every(), crate::settings::auto_remove_every());
        if want_sweep != sweep_every {
            sweep_every = want_sweep;
            tick = tokio::time::interval(sweep_every);
        }
        if want_disk != disk_every {
            disk_every = want_disk;
            disk_tick = tokio::time::interval_at(tokio::time::Instant::now() + disk_every, disk_every);
        }
        if want_ar != ar_every {
            ar_every = want_ar;
            ar_tick = tokio::time::interval_at(tokio::time::Instant::now() + ar_every, ar_every);
        }
        tokio::select! {
            _ = tick.tick() => {
                daemon.sweep().await;
                // Herds are checked on every sweep, from the process table alone.
                if crate::settings::git_contain_herds() {
                    let d = daemon.clone();
                    tokio::task::spawn_blocking(move || d.contain_git_herds());
                }
            }
            _ = git_tick.tick() => {
                if !git_busy.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let (d, busy) = (daemon.clone(), git_busy.clone());
                    crate::prio::spawn_blocking(move || {
                        d.reconcile_git_maintenance();
                        d.git_maintenance_pass(false);
                        busy.store(false, std::sync::atomic::Ordering::SeqCst);
                    });
                }
            }
            _ = usage_tick.tick() => {
                // Normal priority: a starved sampler would report stale figures exactly when the
                // machine is loaded. It holds no lock any request waits on.
                if crate::settings::usage_enabled() {
                    let d = daemon.clone();
                    tokio::task::spawn_blocking(move || d.sample_usage());
                }
            }
            _ = disk_tick.tick() => {
                // The daemon's own chore, at background priority (prio.rs). Never awaited here: a
                // throttled chore must not hold up the sweep. An hour still running skips the next.
                if hourly_busy.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                let busy = hourly_busy.clone();
                let daemon = daemon.clone();
                crate::prio::spawn(async move {
                    daemon.prune_redaction_history().await;
                    daemon.prune_usage().await;
                    let d = daemon.clone();
                    let adopted = tokio::task::spawn_blocking(move || config::load_all().map(|c| d.adopt_declared(&c))).await;
                    match adopted {
                        Ok(Ok(v)) if !v.is_empty() => eprintln!("setu: adopted {} worktree(s) under [worktree] adopt/scratch: {}", v.len(), v.join(", ")),
                        Ok(Err(e)) => eprintln!("setu: adopting declared worktrees failed: {e:#}"),
                        _ => {}
                    }
                    match daemon.disk_clean(true, false, false, false).await {
                        Ok(v) if v["items"].as_array().is_some_and(|a| !a.is_empty()) => eprintln!("setu: auto disk clean: {v}"),
                        Err(e) => eprintln!("setu: auto disk clean failed: {e:#}"),
                        _ => {}
                    }
                    busy.store(false, std::sync::atomic::Ordering::SeqCst);
                });
            }
            _ = ar_tick.tick() => {
                if globalcfg::GlobalConfig::load().is_ok_and(|c| c.auto_remove.enabled) {
                    let d = daemon.clone();
                    crate::prio::spawn(async move {
                        match d.autoremove(false).await {
                            Ok(v) if v["decisions"].as_array().is_some_and(|a| !a.is_empty()) => eprintln!("setu: auto-remove: {}", v["decisions"]),
                            Err(e) => eprintln!("setu: auto-remove failed: {e:#}"),
                            _ => {}
                        }
                    });
                }
            }
            _ = maint.tick() => {
                if app_pending.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    // A background chore like the others; still pending if it could not finish.
                    let pending = app_pending.clone();
                    crate::prio::spawn(async move { pending.store(update_app(false).await, std::sync::atomic::Ordering::SeqCst) });
                }
                // Not before 10 minutes of uptime (a restart loop never hammers brew), at most once per
                // `[update] every` (the last attempt is kept on disk), one at a time.
                if let (Some(brew), false) = (brew.clone(), upgrading.load(std::sync::atomic::Ordering::SeqCst)) {
                    let cfg = globalcfg::GlobalConfig::load().unwrap_or_default();
                    let every = config::parse_duration(&cfg.update.every).map(|d| d.as_secs()).unwrap_or(86_400);
                    let now = crate::disk::now_secs();
                    if cfg.update.auto && started.elapsed() >= Duration::from_secs(600) && crate::selfupdate::upgrade_due(crate::selfupdate::last_check(), now, every) {
                        crate::selfupdate::record_check(now);
                        upgrading.store(true, std::sync::atomic::Ordering::SeqCst);
                        crate::prio::spawn_blocking(move || {
                            match crate::selfupdate::upgrade_via(&brew) {
                                Ok(last) => eprintln!("setu daemon: auto-update checked ({last})"),
                                Err(e) => eprintln!("setu daemon: auto-update failed: {e:#}"),
                            }
                            crate::selfupdate::UPGRADING.store(false, std::sync::atomic::Ordering::SeqCst);
                        });
                    }
                }
                // Never restart while brew is still upgrading: it would be killed with the daemon.
                if upgrading.load(std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                if let Some(code) = crate::selfupdate::restart_code(watch.as_ref()) {
                    eprintln!("setu daemon: the setu binary was replaced; restarting to run the new version");
                    exit_code = code;
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = term.recv() => break,
        }
    }
    // An upgrade restart (the binary was replaced) never stops dev servers, whatever
    // `stop_runs_on_exit` says: the next daemon adopts them.
    let mut shutdown_failed = false;
    if exit_code == 0 && (crate::cloud::enabled() || globalcfg::GlobalConfig::load().is_ok_and(|c| c.stop_runs_on_exit)) {
        eprintln!("setu daemon: stopping Setu-started runs (stop_runs_on_exit)");
        for k in daemon.running_keys() {
            if daemon.is_external_run(&k) {
                continue;
            }
            if let Err(e) = daemon.stop(&k, RunStatus::Stopped).await {
                eprintln!("setu: could not stop owned run {k}: {e:#}");
                shutdown_failed = true;
            }
        }
    } else {
        eprintln!("setu daemon: exiting; running dev servers stay up and are adopted by the next daemon");
    }
    // Fold the WAL into the main file so the next start opens a small, clean database.
    if let Err(e) = daemon.db.with_async(|c| c.query("PRAGMA wal_checkpoint(TRUNCATE)", (), |_| Ok(())).map(|_| ())).await {
        eprintln!("setu: final checkpoint failed: {e:#}");
    }
    let _ = std::fs::remove_file(globalcfg::proxy_binding_path());
    let _ = std::fs::remove_file(paths::socket_path());
    if crate::cloud::enabled() && shutdown_failed { bail!("foreground shutdown could not stop every owned run; the task supervisor must reap the task namespace"); }
    Ok(exit_code)
}

//! Starting and stopping runs and their procs, dependency auto-install on start, and process exits.

use super::*;

impl Daemon {
    /// Register the run for a worktree path (if new) and start it.
    pub async fn up(self: &Arc<Self>, path: &Path) -> Result<Value> {
        // Config reads and `git worktree list` run on the blocking pool, never under the lock.
        let p = path.to_path_buf();
        let (cfg, worktree) = tokio::task::spawn_blocking(move || -> Result<(ProjectConfig, std::path::PathBuf)> {
            let configs = config::load_all()?;
            let (cfg, wt) = naming::find_worktree(&configs, &p)?
                .ok_or_else(|| anyhow!("{} is not inside a worktree of any configured project", p.display()))?;
            Ok((cfg.clone(), wt))
        })
        .await??;
        let run = naming::run_for(&cfg, &worktree);
        let me = Arc::clone(self);
        let (c2, w2, r2) = (cfg.clone(), worktree.clone(), run.clone());
        let (k, _) = tokio::task::spawn_blocking(move || me.register(&c2, &w2, &r2)).await??;
        self.start(&k).await?;
        self.describe_async(&k).await
    }

    /// Refuse a run whose project declares no procs, before anything is stopped.
    pub async fn require_server(self: &Arc<Self>, k: &str) -> Result<()> {
        let project = self.lock().state.runs.get(k).map(|r| r.spec.id.project.clone()).ok_or_else(|| anyhow!("unknown run {k}"))?;
        let (me, p) = (Arc::clone(self), project.clone());
        let cfg = tokio::task::spawn_blocking(move || me.fresh_config(&p)).await??;
        if cfg.procs.is_empty() {
            bail!("{}", no_server_msg(k, &project));
        }
        Ok(())
    }

    /// Start a registered run: spawn every proc, then wait for the web port.
    /// Start and stop of one run never overlap: a stop that arrives mid-start cancels it, and
    /// any process spawned after that is stopped before start lets go (review #7).
    pub async fn start(self: &Arc<Self>, k: &str) -> Result<()> {
        let (db, key) = (self.db.clone(), k.to_string());
        if tokio::task::spawn_blocking(move || worktree::pending_removal(&db, &key)).await? {
            bail!("a removal of {k} is pending; retry `setu rm {k}` to finish it");
        }
        let life = self.life_lock(k);
        let _life = life.lock().await;
        // The run's own dev server may already be listening on its port (a v1 server, or one
        // started by hand): adopt it instead of starting a second one (and instead of failing on the busy port).
        let probe = self.lock().state.runs.get(k).filter(|r| matches!(r.status, RunStatus::Stopped | RunStatus::Crashed) && r.procs.is_empty()).and_then(|r| Some((r.spec.worktree.clone(), r.spec.web_port?)));
        if let Some((wt, port)) = probe {
            let f = tokio::task::spawn_blocking(move || procinfo::v1_group(&wt, port, None)).await?;
            if self.mark_external_found(k, &f, port) {
                return Ok(());
            }
        }
        let (id, wt_path) = {
            let inner = self.lock();
            let r = inner.state.runs.get(k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            (r.spec.id.clone(), r.spec.worktree.clone())
        };
        // The layer files are read off the runtime thread and outside the state lock (review #18).
        // The project config is re-read too, so a restart picks up edits made since registration (review B9).
        let me = Arc::clone(self);
        let (layers, fresh_cfg, need) = tokio::task::spawn_blocking(move || -> Result<(Layers, ProjectConfig, deps::Need)> {
            let cfg = me.fresh_config(&id.project)?;
            // Declared links (shared env files such as .env.local) are repaired before every start:
            // only missing ones are created, nothing existing is ever replaced.
            match worktree::link_files(&cfg, &wt_path) {
                Ok(w) => w.iter().filter(|w| !w.contains("already exists")).for_each(|w| eprintln!("setu: {id}: {w}")),
                Err(e) => eprintln!("setu: {id}: linking declared files failed: {e:#}"),
            }
            // Missing dependencies (cheap directory check) are restored before the procs start.
            let need = deps::plan(&cfg, &wt_path);
            Ok((read_layers(&id.project, &id)?, cfg, need))
        })
        .await??;
        let (spec, gen, install) = {
            let mut inner = self.lock();
            let rec = inner.state.runs.get(k).ok_or_else(|| anyhow!("unknown run {k}"))?.clone();
            if fresh_cfg.procs.is_empty() {
                // Nothing to run. A legacy Running/Starting/Crashed record without processes is
                // settled to Stopped so it never reads as a crash.
                if rec.procs.is_empty() && matches!(rec.status, RunStatus::Running | RunStatus::Starting | RunStatus::Crashed) {
                    if let Some(r) = inner.state.runs.get_mut(k) {
                        r.status = RunStatus::Stopped;
                        r.note = None;
                    }
                    drop(inner);
                    self.persist();
                } else {
                    drop(inner);
                }
                bail!("{}", no_server_msg(k, &rec.spec.id.project));
            }
            match rec.status {
                RunStatus::Running | RunStatus::Starting => return Ok(()),
                RunStatus::Stopping => bail!("{k} is stopping; try again in a moment"),
                RunStatus::Preparing => bail!("{k} is still being prepared (setup is running); it can start once setup succeeds"),
                RunStatus::SetupFailed => bail!("setup failed for {k}{}; fix the cause, then run `setu retry-setup {k}`", rec.note.as_deref().map(|n| format!(" ({n})")).unwrap_or_default()),
                _ => {}
            }
            if let Some(p) = rec.procs.iter().find(|p| supervisor::unresolved(p)) {
                bail!("{k} still has a process from an earlier run that could not be stopped (pid {}); run `setu down {k}` again, or end it by hand", p.pid);
            }
            if let deps::Need::Blocked(why) = &need {
                let note = format!("setup failed: {why}");
                if let Some(r) = inner.state.runs.get_mut(k) {
                    r.status = RunStatus::SetupFailed;
                    r.note = Some(note.clone());
                }
                inner.rebuild_hosts();
                drop(inner);
                self.persist();
                bail!("{k}: {note}");
            }
            let cfg = fresh_cfg;
            if inner.up_count(&cfg.project) >= cfg.max_running {
                bail!("{} already has {} runs up (max_running); stop one first", cfg.project, cfg.max_running);
            }
            let mut leases = inner.state.leases.clone();
            let spec = build_spec_reclaiming(&inner, &cfg, &rec.spec.worktree, &rec.spec.id.run, &mut leases, &layers)?;
            inner.state.leases = leases;
            let gen = inner.gens.get(k).copied().unwrap_or(0);
            let installing = matches!(need, deps::Need::Install(_));
            if installing {
                inner.installing.insert(k.to_string());
            }
            if let Some(r) = inner.state.runs.get_mut(k) {
                r.spec = spec.clone();
                r.env_hash = Some(env::env_hash(&spec.env));
                // Missing dependencies: the proxy shows the Preparing page until the install is done.
                r.status = if installing { RunStatus::Preparing } else { RunStatus::Starting };
                r.last_started_at = Some(crate::disk::now_secs());
                r.note = None;
                r.procs.clear();
            }
            inner.rebuild_hosts();
            drop(inner);
            self.persist();
            let install = match need {
                deps::Need::Install(steps) => Some(steps),
                _ => None,
            };
            (spec, gen, install)
        };
        if let Some(steps) = install {
            if let Err(e) = self.run_auto_install(k, &spec, steps).await {
                let note = format!("setup failed: {e:#}");
                self.set(k, |r| {
                    r.status = RunStatus::SetupFailed;
                    r.note = Some(note);
                });
                return Err(e.context(format!("installing dependencies for {k} failed; fix the cause, then run `setu retry-setup {k}`")));
            }
            let admitted = {
                let mut inner = self.lock();
                let cancelled = inner.gens.get(k).copied().unwrap_or(0) != gen;
                let (max, others) = match inner.config(&spec.id.project) {
                    Ok(c) => (c.max_running, inner.up_count(&spec.id.project)),
                    Err(_) => (usize::MAX, 0),
                };
                match inner.state.runs.get_mut(k) {
                    Some(r) if r.status == RunStatus::Preparing && cancelled => {
                        r.status = RunStatus::Stopped;
                        r.stopped_at = Some(crate::disk::now_secs());
                        r.note = Some("start was cancelled during dependency installation".into());
                        false
                    }
                    Some(r) if r.status == RunStatus::Preparing && others < max => {
                        r.status = RunStatus::Starting;
                        r.last_started_at = Some(crate::disk::now_secs());
                        true
                    }
                    Some(r) if r.status == RunStatus::Preparing => {
                        r.status = RunStatus::Stopped;
                        r.note = Some(format!("dependencies were installed, but {} already has {max} runs up (max_running); start it again once one is stopped", spec.id.project));
                        false
                    }
                    _ => false,
                }
            };
            self.persist();
            if !admitted {
                bail!("{k} was not started after its install: it was stopped or {} is at max_running", spec.id.project);
            }
        }
        for port in spec.ports.values() {
            if !ports::port_free(*port) {
                self.set(k, |r| {
                    r.status = RunStatus::Crashed;
                    r.note = Some(format!("port {port} is in use by another process"));
                });
                bail!("port {port} for {k} is in use by another process");
            }
        }
        self.activity.touch(&spec.id);
        // On-demand procs (autostart = false) keep their env and ports but do not run until
        // `setu start <run> <proc>`; readiness below only ever waits on the web port.
        for proc in spec.procs.iter().filter(|p| p.autostart) {
            if self.generation(k) != gen {
                return self.cancel_start(k).await;
            }
            match supervisor::spawn_proc(&spec, proc, self.exits.clone()).await {
                Ok(rec) => {
                    let pushed = {
                        let mut inner = self.lock();
                        if inner.gens.get(k).copied().unwrap_or(0) != gen {
                            false
                        } else {
                            if let Some(r) = inner.state.runs.get_mut(k) {
                                r.procs.push(rec.clone());
                            }
                            true
                        }
                    };
                    if !pushed {
                        let _ = supervisor::stop_procs(std::slice::from_ref(&rec), crate::settings::stop_grace()).await;
                        return self.cancel_start(k).await;
                    }
                    // The new process is only reported started once its ownership record is saved.
                    if let Err(e) = self.persist_durable().await {
                        let procs = self.lock().state.runs.get(k).map(|r| r.procs.clone()).unwrap_or_default();
                        let _ = supervisor::stop_procs(&procs, crate::settings::stop_grace()).await;
                        self.set(k, |r| {
                            r.status = RunStatus::Crashed;
                            r.procs.clear();
                            r.note = Some(format!("could not save the process record for {}: {e:#}", proc.name));
                        });
                        return Err(e.context(format!("could not save the process record for {}; its processes were stopped", proc.name)));
                    }
                }
                Err(e) => {
                    let procs = self.lock().state.runs.get(k).map(|r| r.procs.clone()).unwrap_or_default();
                    let _ = supervisor::stop_procs(&procs, crate::settings::stop_grace()).await;
                    self.set(k, |r| {
                        r.status = RunStatus::Crashed;
                        r.procs.clear();
                        r.note = Some(format!("could not start {}: {e:#}", proc.name));
                    });
                    return Err(e);
                }
            }
        }
        let me = Arc::clone(self);
        let k2 = k.to_string();
        // This waiter belongs to this incarnation only; a stop or restart in between makes it a no-op.
        let generation: Vec<i32> = self.lock().state.runs.get(k).map(|r| r.procs.iter().map(|p| p.pid).collect()).unwrap_or_default();
        tokio::spawn(async move {
            let ready = match spec.web_port {
                Some(p) => supervisor::wait_port(&spec.id, p, crate::settings::start_timeout()).await,
                None => true,
            };
            // A sidecar that exited meanwhile leaves `procs` (see `on_exit`), so the pid set may only have
            // shrunk. Stale means a stop happened since (`gens` moved) or a pid this start did not spawn exists.
            let current: Vec<i32> = me.lock().state.runs.get(&k2).map(|r| r.procs.iter().map(|p| p.pid).collect()).unwrap_or_default();
            if me.generation(&k2) != gen || !current.iter().all(|p| generation.contains(p)) {
                return;
            }
            me.set(&k2, |r| {
                if r.status == RunStatus::Starting {
                    if ready {
                        r.status = RunStatus::Running;
                    } else {
                        r.note = Some("web port never opened; see `setu logs`".into());
                    }
                }
            });
            if !ready {
                let _ = me.stop(&k2, RunStatus::Crashed).await;
            }
        });
        Ok(())
    }

    /// Run the auto-install steps for `spec`'s worktree: at most `settings::installs_at_once` at once
    /// daemon-wide (callers wait for a slot while their run shows as preparing). The output goes to
    /// the run's setup log; an error carries a redacted tail of it.
    pub(super) async fn run_auto_install(self: &Arc<Self>, k: &str, spec: &RunSpec, steps: Vec<model::SetupStep>) -> Result<()> {
        // The proxy's Preparing page says "installing dependencies" while this runs.
        struct Installing(Arc<Daemon>, String);
        impl Drop for Installing {
            fn drop(&mut self) {
                self.0.lock().installing.remove(&self.1);
            }
        }
        self.lock().installing.insert(k.to_string());
        let _installing = Installing(Arc::clone(self), k.to_string());
        let _slot = self.install_slots.clone().acquire_owned().await.map_err(|_| anyhow!("the install queue is closed"))?;
        let (wt, env) = (spec.worktree.clone(), spec.env.clone());
        let log = paths::logs_dir().join(&spec.id.project).join(&spec.id.run).join("setup.log");
        let l2 = log.clone();
        let res = tokio::task::spawn_blocking(move || worktree::run_steps(&steps, &wt, &env, &l2)).await?;
        match res {
            Ok(_) => Ok(()),
            Err(e) => {
                let me = Arc::clone(self);
                let key = k.to_string();
                let tail = tokio::task::spawn_blocking(move || -> Option<String> {
                    let lines = tail_lines(&log, 8).ok()?;
                    // Redaction failing means the tail is withheld, never shown raw.
                    let secrets = me.redaction_set(&key).ok()?;
                    let text = redact(&lines.join("\n"), &secrets);
                    Some(text.chars().take(1500).collect())
                })
                .await
                .ok()
                .flatten();
                match tail {
                    Some(t) if !t.trim().is_empty() => Err(anyhow!("{e:#}\n--- setup log tail ---\n{t}")),
                    _ => Err(e),
                }
            }
        }
    }

    /// A stop arrived while start was spawning: stop what this start created and give way.
    pub(super) async fn cancel_start(self: &Arc<Self>, k: &str) -> Result<()> {
        let procs = self.lock().state.runs.get(k).map(|r| r.procs.clone()).unwrap_or_default();
        let res = supervisor::stop_procs(&procs, crate::settings::stop_grace()).await;
        let left = retained_after_stop(&procs, res.is_err(), &supervisor::unresolved);
        self.set(k, |r| {
            r.status = RunStatus::Stopped;
            r.procs = left.clone();
            r.note = Some("start was cancelled by a stop".into());
        });
        bail!("the start of {k} was cancelled by a stop")
    }

    pub async fn stop(self: &Arc<Self>, k: &str, end: RunStatus) -> Result<()> {
        {
            let mut inner = self.lock();
            let Some(r) = inner.state.runs.get(k) else { bail!("unknown run {k}") };
            if r.status == RunStatus::SetupFailed {
                return Ok(());
            }
            if r.status == RunStatus::Preparing {
                if inner.installing.contains(k) {
                    // Let the installer finish safely, then refuse to launch the run.
                    *inner.gens.entry(k.to_string()).or_default() += 1;
                    return Ok(());
                }
                bail!("{k} is preparing and its setup cannot be stopped yet");
            }
            // Tells an in-flight start to give way, then wait for it to finish.
            *inner.gens.entry(k.to_string()).or_default() += 1;
        }
        let life = self.life_lock(k);
        let _life = life.lock().await;
        let procs = {
            let mut inner = self.lock();
            let r = inner.state.runs.get_mut(k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            if r.status == RunStatus::Stopping {
                return Ok(());
            }
            r.status = RunStatus::Stopping;
            let procs = r.procs.clone();
            drop(inner);
            self.persist();
            procs
        };
        // A server Setu adopted but did not start is stopped only after its claim is proven again.
        let (ext, procs): (Vec<_>, Vec<_>) = procs.into_iter().partition(supervisor::is_external);
        let (ext_wt, ext_port) = self.lock().state.runs.get(k).map(|r| (r.spec.worktree.clone(), r.spec.web_port)).unwrap_or_default();
        let mut result = supervisor::stop_procs(&procs, crate::settings::stop_grace()).await;
        let mut ext_left: Vec<crate::model::ProcRecord> = Vec::new();
        let mut ext_note: Option<String> = None;
        for e in &ext {
            let Some(port) = ext_port else { continue };
            match supervisor::stop_external(e, &ext_wt, port, crate::settings::stop_grace()).await {
                Ok(true) => {}
                Ok(false) => ext_note = Some(format!("{} (pid {}, port {port}) no longer matches this worktree, so it was not signalled", e.name, e.pid)),
                Err(er) => {
                    ext_left.push(e.clone());
                    if result.is_ok() {
                        result = Err(er);
                    }
                }
            }
        }
        let id = self.lock().state.runs.get(k).map(|r| r.spec.id.clone());
        // The tracker is forgotten below; keep its last request time (auto-removal's idle age).
        let last_req = id.as_ref().and_then(|id| self.activity.last_request_unix(id));
        // A failed stop keeps ownership of whatever is still alive and does not claim "stopped" (review #9).
        let mut left = retained_after_stop(&procs, result.is_err(), &supervisor::unresolved);
        left.extend(ext_left);
        self.set(k, |r| {
            r.procs = left.clone();
            if let Some(n) = &ext_note {
                r.note = Some(n.clone());
            }
            if left.is_empty() {
                r.status = end;
                r.stopped_at = Some(crate::disk::now_secs());
            } else {
                r.status = RunStatus::Crashed;
            }
            if let Some(t) = last_req {
                r.last_request_at = Some(r.last_request_at.map_or(t, |p| p.max(t)));
            }
            if let Err(e) = &result {
                r.note = Some(format!("stop incomplete: {e:#}"));
            }
        });
        if let Some(id) = id {
            self.activity.forget(&id);
        }
        result
    }

    /// Start one proc of a run that is already up: the way to run an on-demand proc
    /// (`autostart = false`), or to bring back a worker that was stopped or crashed.
    pub async fn start_proc(self: &Arc<Self>, k: &str, name: &str) -> Result<()> {
        let life = self.life_lock(k);
        let _life = life.lock().await;
        let (spec, proc, gen) = {
            let inner = self.lock();
            let r = inner.state.runs.get(k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            if !matches!(r.status, RunStatus::Running | RunStatus::Starting) {
                bail!("{k} is not running (status {}); start the run first with `setu start {k}`", serde_json::to_value(r.status).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default());
            }
            if r.procs.iter().any(supervisor::is_external) {
                bail!("{k} is a server Setu adopted, not one it started, so it cannot start single procs; restart the run first");
            }
            let proc = r.spec.procs.iter().find(|p| p.name == name).cloned().ok_or_else(|| anyhow!("{k} has no proc {name:?} (procs: {})", r.spec.procs.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")))?;
            if r.procs.iter().any(|p| p.name == name && supervisor::unresolved(p)) {
                bail!("{name} is already running in {k}");
            }
            (r.spec.clone(), proc, inner.gens.get(k).copied().unwrap_or(0))
        };
        let rec = supervisor::spawn_proc(&spec, &proc, self.exits.clone()).await?;
        let pushed = {
            let mut inner = self.lock();
            if inner.gens.get(k).copied().unwrap_or(0) != gen {
                false
            } else {
                if let Some(r) = inner.state.runs.get_mut(k) {
                    r.procs.retain(|p| p.name != name);
                    r.procs.push(rec.clone());
                }
                true
            }
        };
        if !pushed {
            let _ = supervisor::stop_procs(std::slice::from_ref(&rec), crate::settings::stop_grace()).await;
            bail!("{k} was stopped while {name} was starting");
        }
        if let Err(e) = self.persist_durable().await {
            let _ = supervisor::stop_procs(std::slice::from_ref(&rec), crate::settings::stop_grace()).await;
            self.set(k, |r| r.procs.retain(|p| p.pid != rec.pid));
            return Err(e.context(format!("could not save the process record for {name}; it was stopped")));
        }
        self.activity.touch(&spec.id);
        Ok(())
    }

    /// Stop one proc of a run, leaving the run up. The web proc is the run itself: stop the run instead.
    pub async fn stop_proc(self: &Arc<Self>, k: &str, name: &str) -> Result<()> {
        let life = self.life_lock(k);
        let _life = life.lock().await;
        let taken = {
            let mut inner = self.lock();
            let r = inner.state.runs.get_mut(k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            let Some(p) = r.spec.procs.iter().find(|p| p.name == name) else {
                bail!("{k} has no proc {name:?} (procs: {})", r.spec.procs.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
            };
            if p.port.is_some() && p.port == r.spec.web_port {
                bail!("{name} serves {k}; stop the whole run with `setu down {k}`");
            }
            if r.procs.iter().any(supervisor::is_external) {
                bail!("{k} is a server Setu adopted, not one it started, so it cannot stop single procs");
            }
            // Forgotten before the signal, so its exit is not reported as a crash.
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut r.procs).into_iter().partition(|p| p.name == name);
            r.procs = rest;
            mine
        };
        self.persist();
        let res = supervisor::stop_procs(&taken, crate::settings::stop_grace()).await;
        let left = retained_after_stop(&taken, res.is_err(), &supervisor::unresolved);
        if !left.is_empty() {
            self.set(k, |r| r.procs.extend(left.clone()));
        }
        self.persist();
        res
    }

    /// A proc exited on its own.
    pub async fn on_exit(self: &Arc<Self>, ev: ExitEvent) {
        let k = key(&ev.run);
        let (web, status) = {
            let inner = self.lock();
            let Some(r) = inner.state.runs.get(&k) else { return };
            if !r.procs.iter().any(|p| p.pid == ev.pid) {
                return; // an earlier incarnation
            }
            let cfg_web = inner.config(&r.spec.id.project).ok().and_then(|c| c.web_proc().map(|(n, _)| n.to_string()));
            (cfg_web, r.status)
        };
        if !matches!(status, RunStatus::Running | RunStatus::Starting) {
            return;
        }
        // The leader just died under our eyes: the group is provably ours right now, so record who is in it.
        self.set(&k, |r| {
            if let Some(p) = r.procs.iter_mut().find(|p| p.pid == ev.pid) {
                supervisor::record_members_at_exit(p);
            }
        });
        let note = format!("{} exited ({})", ev.proc, ev.code.map(|c| format!("code {c}")).unwrap_or_else(|| "signal".into()));
        if web.as_deref() == Some(ev.proc.as_str()) {
            let _ = self.stop(&k, RunStatus::Crashed).await;
            self.set(&k, |r| r.note = Some(note));
        } else {
            // A sidecar's leader is gone, but its group or escaped children may live on: the record
            // stays until they are gone too, so Stop, restart and adoption can still reach them (review #8).
            self.set(&k, |r| {
                r.procs.retain(|p| p.pid != ev.pid || supervisor::unresolved(p));
                r.note = Some(note);
            });
        }
    }
}

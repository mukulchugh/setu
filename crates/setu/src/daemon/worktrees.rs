//! Worktree commands (new, retry setup, adopt, forget, rm, restore) and writer claims.

use super::*;

impl Daemon {
    /// Refuse a destructive action by someone who is not the claim holder.
    pub fn check_holder(&self, k: &str, holder: Option<&str>) -> Result<()> {
        if let Some(h) = claims::live_holder(&self.db, k, claims::now()) {
            if holder != Some(h.as_str()) {
                bail!(
                    "{k} has a live writer claim held by {h}; only {h} can do this. Ask it to release, or run `setu release {k}` yourself"
                );
            }
        }
        Ok(())
    }

    pub(super) fn project_config(&self, project: &str) -> Result<ProjectConfig> {
        let fresh = config::load_all()?;
        fresh.into_iter().find(|c| c.project == project).ok_or_else(|| anyhow!("no project config named {project}"))
    }

    pub async fn worktree_new(self: &Arc<Self>, actor: &str, client: Option<&str>, project: &str, branch: &str, from: Option<&str>, start: bool) -> Result<Value> {
        let cfg = self.project_config(project)?;
        let has_procs = !cfg.procs.is_empty();
        let existing: std::collections::BTreeSet<String> = self.lock().state.runs.keys().cloned().collect();
        let me = Arc::clone(self);
        let (b, f) = (branch.to_string(), from.map(String::from));
        let registered: Arc<Mutex<Option<String>>> = Arc::default();
        let reg = registered.clone();
        let out = tokio::task::spawn_blocking(move || {
            worktree::create(&cfg, &b, f.as_deref(), &existing, &me.db, &paths::logs_dir(), |path, run| {
                let wt = path.canonicalize()?;
                // Registered as Preparing: no manual or on-demand start until setup succeeds (review B10).
                let initial = if cfg.setup_steps.is_empty() { RunStatus::Stopped } else { RunStatus::Preparing };
                let (k, spec, _) = me.register_seeded(&cfg, &wt, run, None, initial)?;
                *reg.lock().unwrap_or_else(|e| e.into_inner()) = Some(k);
                Ok(spec.env)
            })
        })
        .await?;
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                // A run that was registered but never finished setup stays registered, as setup-failed.
                let preparing = registered.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(pk) = preparing {
                    let note = format!("setup failed: {e:#}");
                    self.set(&pk, |r| {
                        r.status = RunStatus::SetupFailed;
                        r.note = Some(note);
                    });
                }
                worktree::audit(actor, client, "new-failed", &format!("{project}/{branch}"), json!({ "error": format!("{e:#}") }));
                return Err(e);
            }
        };
        let k = format!("{project}/{}", out.run);
        self.set(&k, |r| {
            if r.status == RunStatus::Preparing {
                r.status = RunStatus::Stopped;
                r.note = None;
            }
        });
        worktree::audit(actor, client, "new", &k, json!({ "branch": out.branch, "base": out.base, "path": out.path }));
        // A project with no dev server has nothing to start; its worktree is still created and adopted.
        if start && has_procs {
            self.start(&k).await?;
        }
        let mut v = self.describe_async(&k).await?;
        v["worktree_new"] = serde_json::to_value(&out)?;
        Ok(v)
    }

    /// `setu retry-setup`: re-run the setup steps of a run whose setup failed or was interrupted.
    /// The run stays un-startable until they succeed (review B10).
    pub async fn worktree_retry_setup(self: &Arc<Self>, actor: &str, client: Option<&str>, wanted: &str) -> Result<Value> {
        let k = self.resolve(wanted)?;
        let (project, run, wt) = {
            let mut inner = self.lock();
            let r = inner.state.runs.get_mut(&k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            match r.status {
                RunStatus::SetupFailed => {}
                RunStatus::Preparing => bail!("setup of {k} is already running"),
                _ => bail!("{k} did not fail setup (it is {:?}); retry-setup only applies to a setup-failed run", r.status),
            }
            r.status = RunStatus::Preparing;
            r.note = None;
            (r.spec.id.project.clone(), r.spec.id.run.clone(), r.spec.worktree.clone())
        };
        self.persist();
        let me = Arc::clone(self);
        let (p2, r2, w2) = (project.clone(), run.clone(), wt.clone());
        let prep = tokio::task::spawn_blocking(move || -> Result<(ProjectConfig, RunSpec, deps::Need)> {
            let cfg = me.fresh_config(&p2)?;
            let mut leases = me.lock().state.leases.clone();
            let spec = build_spec(&cfg, &w2, &r2, &mut leases)?;
            let need = deps::retry_plan(&cfg, &w2);
            Ok((cfg, spec, need))
        })
        .await?;
        let res: Result<usize> = match prep {
            Err(e) => Err(e),
            Ok((cfg, spec, need)) => match need {
                deps::Need::Blocked(why) => Err(anyhow!("{why}")),
                deps::Need::Install(steps) => {
                    let n = steps.len();
                    self.run_auto_install(&k, &spec, steps).await.map(|_| n)
                }
                deps::Need::Nothing if !cfg.setup_steps.is_empty() => {
                    let log = paths::logs_dir().join(&spec.id.project).join(&spec.id.run).join("setup.log");
                    let (steps, w) = (cfg.setup_steps.clone(), spec.worktree.clone());
                    let env = spec.env.clone();
                    tokio::task::spawn_blocking(move || worktree::run_steps(&steps, &w, &env, &log).map(|r| r.len())).await?
                }
                deps::Need::Nothing => Err(anyhow!("{k} has no configured setup steps to retry")),
            },
        };
        match res {
            Ok(steps) => {
                self.set(&k, |r| {
                    r.status = RunStatus::Stopped;
                    r.note = None;
                });
                worktree::audit(actor, client, "setup-retried", &k, json!({ "steps": steps }));
                self.describe_async(&k).await
            }
            Err(e) => {
                let note = format!("setup failed: {e:#}");
                self.set(&k, |r| {
                    r.status = RunStatus::SetupFailed;
                    r.note = Some(note);
                });
                worktree::audit(actor, client, "setup-retry-failed", &k, json!({ "error": format!("{e:#}") }));
                Err(e)
            }
        }
    }

    pub async fn worktree_adopt(self: &Arc<Self>, actor: &str, client: Option<&str>, path: &Path) -> Result<Value> {
        let p = path.to_path_buf();
        let (cfg, wt, run) = tokio::task::spawn_blocking(move || -> Result<(ProjectConfig, std::path::PathBuf, String)> {
            let configs = config::load_all()?;
            let (cfg, found) = naming::find_worktree(&configs, &p)?.ok_or_else(|| anyhow!("{} is not inside a worktree of any configured project", p.display()))?;
            let (wt, run) = worktree::adopt_check(cfg, &found)?;
            // Adopting also adds any declared links (e.g. a shared .env.local) that are missing.
            if let Err(e) = worktree::link_files(cfg, &wt) {
                eprintln!("setu: adopt {}: linking declared files failed: {e:#}", wt.display());
            }
            Ok((cfg.clone(), wt, run))
        })
        .await??;
        let me = Arc::clone(self);
        let (c2, w2, r2) = (cfg.clone(), wt.clone(), run.clone());
        let (k, _) = tokio::task::spawn_blocking(move || me.register(&c2, &w2, &r2)).await??;
        worktree::audit(actor, client, "adopt", &k, json!({ "path": wt }));
        self.describe_async(&k).await
    }

    /// Register the repo's worktrees made outside Setu whose path matches `[worktree] adopt` or
    /// `scratch`. Nothing in them changes (no links, no install); they count as idle from now.
    /// Returns the adopted run keys. Blocking (runs `git worktree list`).
    pub fn adopt_declared(&self, cfgs: &[ProjectConfig]) -> Vec<String> {
        let wanted: Vec<&ProjectConfig> = cfgs.iter().filter(|c| !c.worktree.adopt.is_empty() || !c.worktree.scratch.is_empty()).collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        let registered: BTreeSet<PathBuf> = self.lock().state.runs.values().map(|r| r.spec.worktree.clone()).collect();
        let mut out = Vec::new();
        for (project, path) in autoremove::unmanaged(cfgs, &registered) {
            let Some(cfg) = wanted.iter().find(|c| c.project == project) else { continue };
            if !worktree::path_matches(&cfg.worktree.adopt, &path) && !worktree::path_matches(&cfg.worktree.scratch, &path) {
                continue;
            }
            match worktree::adopt_check(cfg, &path).and_then(|(wt, run)| self.register(cfg, &wt, &run).map(|(k, _)| (k, wt))) {
                Ok((k, wt)) => {
                    worktree::audit("system", None, "adopt", &k, json!({ "path": wt, "declared": true }));
                    out.push(k);
                }
                Err(e) => eprintln!("setu: could not adopt {}: {e:#}", path.display()),
            }
        }
        out
    }

    /// `setu forget`: unregister a run and release its lease. The worktree's files are never touched.
    /// Refused while the run is up (or mid-setup/stop), has recorded processes, or has a live claim.
    pub async fn worktree_forget(self: &Arc<Self>, actor: &str, client: Option<&str>, wanted: &str) -> Result<Value> {
        let k = self.resolve(wanted)?;
        let life = self.life_lock(&k);
        let _life = life.lock().await;
        let (id, wt, dropped) = {
            let mut inner = self.lock();
            let r = inner.state.runs.get(&k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            if matches!(r.status, RunStatus::Running | RunStatus::Starting | RunStatus::Stopping | RunStatus::Preparing) {
                bail!("{k} is {}; stop it first (`setu down {k}`), then forget it", format!("{:?}", r.status).to_lowercase());
            }
            if !r.procs.is_empty() {
                bail!("{k} still has recorded processes; run `setu down {k}` first");
            }
            if let Some(h) = claims::live_holder(&self.db, &k, claims::now()) {
                bail!("{k} has a live writer claim held by {h}; release it first (`setu release {k}`)");
            }
            let removed = inner.state.runs.remove(&k).ok_or_else(|| anyhow!("unknown run {k}"))?;
            inner.state.leases.remove(&k);
            inner.gens.remove(&k);
            inner.rebuild_hosts();
            (removed.spec.id, removed.spec.worktree, removed.custom_aliases)
        };
        self.activity.forget(&id);
        self.persist_durable().await?;
        worktree::audit(actor, client, "forget", &k, json!({ "path": wt, "custom_aliases": dropped }));
        Ok(json!({ "run": k, "forgotten": true, "worktree": wt, "dropped_aliases": dropped }))
    }

    pub async fn worktree_rm(self: &Arc<Self>, actor: &str, client: Option<&str>, wanted: &str, force: bool) -> Result<Value> {
        // The run may already be gone from state (a retry after DropState): fall back to the record.
        let found = {
            let inner = self.lock();
            inner.resolve_key(wanted).map(|k| {
                let r = &inner.state.runs[&k];
                (k.clone(), r.spec.id.project.clone(), r.spec.id.run.clone(), r.spec.worktree.clone(), r.custom_aliases.clone())
            })
        };
        let (key, project, run, wt, aliases) = match found {
            Ok(f) => f,
            Err(e) => {
                let (db, w) = (self.db.clone(), wanted.to_string());
                match tokio::task::spawn_blocking(move || worktree::load_op(&db, &w)).await? {
                    Ok(Some(rec)) => (wanted.to_string(), rec.project, rec.run, rec.worktree, Vec::new()),
                    _ => return Err(e),
                }
            }
        };
        let db = self.db.clone();
        let cfg = self.project_config(&project)?;
        let declared = cfg.disk_items.clone();
        let host = DaemonHost { d: Arc::clone(self), key: key.clone(), rt: tokio::runtime::Handle::current() };
        let archive_root = paths::archive_dir();
        let result = tokio::task::spawn_blocking(move || {
            // Squash- and rebase-merged branches look unpushed once the remote branch is deleted;
            // a validated merge proof (re-checked at each guard) is the only way past that guard (review B8).
            let proof = |wt: &Path, fetched: bool, head: Option<&str>| autoremove::rm_proof(&cfg, wt, fetched, head, &autoremove::real_gh);
            worktree::rm(&worktree::RmCtx { project: &project, run: &run, worktree: &wt, repo: &cfg.repo, declared: &declared, archive_root: &archive_root, db: &db, force, host: &host, archive_cap: None, merge_proof: Some(&proof) })
        })
        .await?;
        match result {
            Ok(o) => {
                worktree::audit(actor, client, "rm", &key, json!({ "force": force, "archive": o.archive, "archived_files": o.archived_files, "already": o.already, "custom_aliases": aliases }));
                let mut v = serde_json::to_value(o)?;
                v["dropped_aliases"] = json!(aliases);
                Ok(v)
            }
            Err(e) => {
                worktree::audit(actor, client, "rm-refused", &key, json!({ "force": force, "error": format!("{e:#}") }));
                Err(e)
            }
        }
    }

    pub async fn worktree_restore(self: &Arc<Self>, actor: &str, client: Option<&str>, wanted: &str) -> Result<Value> {
        let configs = config::load_all()?;
        let archive_root = paths::archive_dir();
        let (db, w) = (self.db.clone(), wanted.to_string());
        let (cfg, run, out) = tokio::task::spawn_blocking(move || -> Result<(ProjectConfig, String, worktree::RestoreOutcome)> {
            let (cfg, run) = if let Some((p, r)) = w.split_once('/') {
                (configs.into_iter().find(|c| c.project == p).ok_or_else(|| anyhow!("no project config named {p}"))?, r.to_string())
            } else {
                let mut hits = configs.into_iter().filter(|c| matches!(worktree::load_op(&db, &format!("{}/{w}", c.project)), Ok(Some(_))));
                match (hits.next(), hits.next()) {
                    (Some(c), None) => (c, w.clone()),
                    (None, _) => bail!("no removal record for {w}"),
                    (Some(_), Some(_)) => bail!("{w} matches several projects; use project/run"),
                }
            };
            let out = worktree::restore(&cfg, &run, &db, &archive_root)?;
            Ok((cfg, run, out))
        })
        .await??;
        let me = Arc::clone(self);
        let (c2, p2, r2) = (cfg.clone(), out.path.clone(), run.clone());
        let (k, _) = tokio::task::spawn_blocking(move || me.register(&c2, &p2, &r2)).await??;
        worktree::audit(actor, client, "restore", &k, json!({ "branch": out.branch, "archive": out.restored_from }));
        let mut v = self.describe_async(&k).await?;
        v["restore"] = serde_json::to_value(&out)?;
        Ok(v)
    }

    pub fn claim(&self, actor: &str, client: Option<&str>, wanted: &str, holder: &str, pid: Option<i32>) -> Result<Value> {
        let k = self.resolve(wanted)?;
        let (c, outcome) = claims::claim(&self.db, &k, holder, pid, claims::now())?;
        let how = match &outcome {
            claims::Outcome::Created => "claimed",
            claims::Outcome::Refreshed => "refreshed",
            claims::Outcome::TookOver { .. } => "took over a stale claim",
        };
        let extra = match &outcome {
            claims::Outcome::TookOver { from } => json!({ "holder": holder, "took_over_from": from.holder }),
            _ => json!({ "holder": holder, "pid": pid }),
        };
        worktree::audit(actor, client, "claim", &k, extra);
        Ok(json!({ "run": k, "result": how, "claim": c }))
    }

    /// `holder = None` is a person at the CLI or app releasing whatever claim is there; MCP must name the holder.
    pub fn release(&self, actor: &str, client: Option<&str>, wanted: &str, holder: Option<&str>) -> Result<Value> {
        if actor == "mcp" && holder.is_none() {
            bail!("release needs `holder`: the name you claimed with");
        }
        let k = self.resolve(wanted)?;
        let removed = claims::release(&self.db, &k, holder, claims::now())?;
        worktree::audit(actor, client, "release", &k, json!({ "holder": removed.as_ref().map(|c| c.holder.clone()) }));
        Ok(json!({ "run": k, "released": removed.is_some(), "holder": removed.map(|c| c.holder) }))
    }

    /// `events.list`: audit events, newest first. `run` may be a short run name; a removed run is matched as written.
    pub fn events(&self, kind: Option<&str>, run: Option<&str>, since: Option<u64>, limit: usize) -> Result<Value> {
        let run = run.map(|r| self.resolve(r).unwrap_or_else(|_| r.to_string()));
        Ok(Value::Array(db::list_events(&self.db, kind, run.as_deref(), since, limit)?))
    }

    pub fn claims_list(&self) -> Value {
        let now = claims::now();
        Value::Array(
            claims::list(&self.db)
                .into_iter()
                .map(|c| json!({ "run": c.run, "holder": c.holder, "pid": c.pid, "since": c.created, "heartbeat": c.heartbeat, "stale": claims::is_stale(&c, now), "start_time_unknown": claims::start_unknown(&c) }))
                .collect(),
        )
    }

    /// Read-only: configured projects with their `[worktree] base` (null = Setu picks one).
    /// Finished removals `restore` can still work from (read from the database).
    pub fn removed(&self) -> Value {
        Value::Array(worktree::removed_list(&self.db))
    }

    pub fn projects_list(&self) -> Result<Value> {
        let mut cfgs = config::load_all()?;
        cfgs.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(Value::Array(cfgs.into_iter().map(|c| json!({ "project": c.project, "base": c.worktree.base })).collect()))
    }
}

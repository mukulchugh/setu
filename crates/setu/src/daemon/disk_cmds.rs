//! The `disk.*` commands: the report (items, stores, worktrees' own files), clean and store prune.

use super::*;

/// How long `disk.report` reuses a shared store's size.
pub(super) const STORE_TTL: u64 = 600;

/// A shared store's last measurement.
#[derive(Debug, Clone, Copy)]
pub(super) struct StoreSize {
    pub(super) at: u64,
    pub(super) logical: u64,
    pub(super) private: u64,
}

fn worktree_inventory(db: &Db, configs: &[ProjectConfig], runs: &BTreeMap<String, RunRecord>) -> (Vec<(ProjectConfig, disk::WorktreeInfo)>, Vec<Value>) {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for cfg in configs {
        let worktrees = match naming::list_worktrees(&cfg.repo) {
            Ok(paths) => paths,
            Err(err) => {
                errors.push(json!({ "project": cfg.project, "error": err.to_string() }));
                continue;
            }
        };
        for wt in worktrees {
            let run = naming::run_for(cfg, &wt);
            let key = format!("{}/{run}", cfg.project);
            let rec = runs.get(&key).filter(|r| same_checkout(&r.spec.worktree, &wt));
            out.push((
                cfg.clone(),
                disk::WorktreeInfo {
                    project: cfg.project.clone(),
                    run: run.clone(),
                    worktree: wt,
                    status: rec.map(|r| r.status),
                    stopped_at: rec.and_then(|r| r.stopped_at),
                    // A name collision must not hide a claim, even if this path is unmanaged.
                    claimed_by: claims::live_holder(db, &key, claims::now()),
                },
            ));
        }
    }
    (out, errors)
}

fn same_checkout(a: &Path, b: &Path) -> bool {
    a == b || match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn current_disk_config(previous: &ProjectConfig) -> Result<ProjectConfig> {
    let named = paths::projects_dir().join(format!("{}.toml", previous.project));
    let matches = |cfg: &ProjectConfig| cfg.project == previous.project && cfg.repo == previous.repo;
    if named.try_exists()? {
        let current = config::load_project(&named)?;
        if matches(&current) {
            return Ok(current);
        }
    }
    config::load_all()?.into_iter().find(matches)
        .ok_or_else(|| anyhow!("{} is no longer configured for {}", previous.project, previous.repo.display()))
}

fn coverage(all: &[(ProjectConfig, disk::WorktreeInfo)], runs: &BTreeMap<String, RunRecord>, errors: Vec<Value>) -> Value {
    let unmanaged: Vec<_> = all.iter().filter(|(_, wt)| wt.status.is_none()).map(|(_, wt)| {
        json!({ "project": wt.project, "run": wt.run, "path": wt.worktree })
    }).collect();
    let missing: Vec<_> = runs.iter().filter(|(_, run)| {
        std::fs::metadata(&run.spec.worktree).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }).map(|(k, run)| json!({ "run": k, "path": run.spec.worktree })).collect();
    let listed: BTreeSet<_> = all.iter().filter(|(_, wt)| wt.status.is_some())
        .map(|(_, wt)| format!("{}/{}", wt.project, wt.run)).collect();
    let unlisted: Vec<_> = runs.iter().filter(|(key, run)| {
        !listed.contains(*key) && run.spec.worktree.is_dir()
            && !errors.iter().any(|error| error["project"] == run.spec.id.project)
    }).map(|(k, run)| json!({ "run": k, "path": run.spec.worktree })).collect();
    json!({ "git_worktrees": all.len(), "registered": runs.len(), "unmanaged": unmanaged, "missing": missing, "unlisted": unlisted, "errors": errors })
}

/// `f` over `items` on up to `workers` threads, results in input order.
fn par_map<T: Sync, R: Send>(items: &[T], workers: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<R>>> = items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    // Workers for a chore (the hourly clean) run at its background priority too.
    let chore = crate::prio::is_chore();
    std::thread::scope(|s| {
        for _ in 0..workers.clamp(1, items.len().max(1)) {
            s.spawn(|| {
                crate::prio::follow(chore);
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                }
            });
        }
    });
    slots.into_iter().filter_map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner())).collect()
}

impl Daemon {
    /// `disk.report`: declared items per worktree, stores health, volume free space. With
    /// `measure_worktrees`, also each worktree's own files outside its declared items (`rest`):
    /// the source checkout and anything undeclared, which removing the worktree frees.
    pub async fn disk_report(&self, measure_deps: bool, measure_worktrees: bool) -> Result<Value> {
        let (_, runs) = self.snapshot();
        let db = self.db.clone();
        let cache = self.store_sizes.clone();
        tokio::task::spawn_blocking(move || {
            let configs = config::load_all()?;
            // One report at a time: each already uses about one thread per core, and the app
            // asks again on every visit to its Disk page. A second request waits for the first.
            static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let policy = disk::Policy { measure: true, measure_deps, ..Default::default() };
            let now = disk::now_secs();
            let uniq = disk::unique_stores(&configs);
            std::thread::scope(|s| {
                // Stores are measured alongside the worktrees, each path once, cached for STORE_TTL.
                let stores = s.spawn(|| {
                    uniq.iter()
                        .map(|(projects, st)| {
                            let hit = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&st.path).copied();
                            let StoreSize { logical, private, .. } = match hit {
                                Some(m) if now.saturating_sub(m.at) < STORE_TTL => m,
                                _ => {
                                    let size = disk_measure::measure(&st.path);
                                    let m = StoreSize { at: now, logical: size.logical, private: size.private };
                                    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(st.path.clone(), m);
                                    m
                                }
                            };
                            let low = st.warn_below.is_some_and(|w| logical < w);
                            // `private`: what deleting the store would free now. Packages still
                            // cloned into worktrees share its blocks, so it is far below `logical`.
                            json!({ "project": projects.join(", "), "name": st.name, "path": st.path, "logical": logical, "private": private, "low": low })
                        })
                        .collect::<Vec<_>>()
                });
                let (all, errors) = worktree_inventory(&db, &configs, &runs);
                let coverage = coverage(&all, &runs, errors);
                // Each worktree's own files: two worktrees at a time, each walked on half the
                // measuring threads, so the report uses about one thread per core in all.
                let rest: Vec<Option<disk_measure::Size>> = if measure_worktrees {
                    let inner = (disk_measure::default_threads() / 2).max(1);
                    par_map(&all, 2, |(cfg, wt)| {
                        let quick = disk::Policy::default();
                        let skip: BTreeSet<PathBuf> = disk::candidates(cfg, wt, quick, now).into_iter().map(|c| c.path).collect();
                        Some(disk_measure::measure_with(&wt.worktree, &skip, inner))
                    })
                } else {
                    vec![None; all.len()]
                };
                // Declared items, several worktrees at a time: each one lists its directories,
                // checks for live processes and measures small trees, so it mostly waits on the
                // file system. One at a time, 478 worktrees took about 90 s.
                let workers = disk_measure::default_threads();
                let items = par_map(&all, workers, |(cfg, wt)| disk::candidates_with(cfg, wt, policy, now, 1));
                let free = all.last().map_or_else(|| disk::free_bytes(&paths::state_dir()), |(_, wt)| disk::free_bytes(&wt.worktree));
                let mut worktrees = Vec::new();
                for (((_, wt), rest), items) in all.iter().zip(rest).zip(items) {
                    if items.is_empty() && rest.is_none() {
                        continue;
                    }
                    worktrees.push(json!({
                        "run": format!("{}/{}", wt.project, wt.run),
                        "worktree": wt.worktree,
                        "status": wt.status,
                        "stopped_at": wt.stopped_at,
                        "items": items,
                        "rest": rest,
                    }));
                }
                let stores = stores.join().map_err(|_| anyhow!("measuring the shared stores panicked"))?;
                let archive = paths::archive_dir();
                let archives = disk_measure::measure(&archive);
                Ok(json!({ "free_bytes": free, "worktrees": worktrees, "stores": stores, "coverage": coverage,
                    "archives": { "path": archive, "size": archives } }))
            })
        })
        .await?
    }

    /// `disk.clean`: delete eligible items (or list them when `apply` is false).
    /// `disk.prune`: preview, or with `apply` remove, a shared store's unused entries. Only a
    /// store that declares `prune` qualifies. Every worktree of every project that uses the store
    /// (same path) counts as a user; anything unreadable, or a running install, stops it.
    pub async fn disk_prune(self: &Arc<Self>, actor: String, name: String, apply: bool) -> Result<Value> {
        let (configs, _) = self.snapshot();
        tokio::task::spawn_blocking(move || -> Result<Value> {
            let st = configs.iter().flat_map(|c| c.stores.iter()).find(|s| s.name == name).cloned().ok_or_else(|| anyhow!("no project declares a store named {name:?}"))?;
            match st.prune {
                Some(crate::model::StorePrune::BunLockfiles) => {}
                None => bail!("store {name:?} declares no prune method, so it is only watched"),
            }
            if !std::fs::symlink_metadata(&st.path).is_ok_and(|m| m.is_dir()) {
                bail!("{} is not a directory (or is a symlink); nothing to prune", st.path.display());
            }
            let root = st.path.canonicalize()?;
            let mut worktrees = Vec::new();
            for c in configs.iter().filter(|c| c.stores.iter().any(|s| s.path == st.path)) {
                worktrees.extend(naming::list_worktrees(&c.repo).with_context(|| format!("listing {}'s worktrees, which may use the store", c.project))?);
            }
            if let Some(what) = store_prune::bun_busy() {
                bail!("{what}; prune again when it finishes");
            }
            let (in_use, lockfiles) = store_prune::in_use(&worktrees).map_err(|e| anyhow!("{e}; nothing was removed"))?;
            if lockfiles == 0 {
                bail!("no bun.lock in any of {} worktrees, so nothing shows which versions are in use", worktrees.len());
            }
            let now = disk::now_secs();
            let plan = store_prune::plan(store_prune::bun_entries(&root)?, &in_use, now, crate::settings::store_min_age_secs());
            let (logical, private) = plan.remove.iter().fold((0u64, 0u64), |(l, p), e| {
                let s = disk_measure::measure(&e.dir);
                (l + s.logical, p + s.private)
            });
            let summary = json!({
                "store": name, "path": root, "worktrees": worktrees.len(), "lockfiles": lockfiles,
                "remove": plan.remove.len(), "kept_in_use": plan.kept_in_use, "kept_recent": plan.kept_recent,
                "min_age_days": crate::settings::store_min_age_secs() / 86_400, "logical": logical, "private": private,
                "sample": plan.remove.iter().take(20).map(|e| e.package.clone()).collect::<Vec<_>>(),
            });
            if !apply {
                return Ok(json!({ "applied": false, "plan": summary }));
            }
            // Lockfiles are read again right before removing; `apply` re-checks each entry.
            let (fresh, _) = store_prune::in_use(&worktrees).map_err(|e| anyhow!("{e}; nothing was removed"))?;
            let before = disk::free_bytes(&root);
            let done = store_prune::apply(&root, &plan, &fresh, now, crate::settings::store_min_age_secs(), &store_prune::bun_busy);
            let freed = disk::free_bytes(&root) as i64 - before as i64;
            worktree::audit(&actor, None, "disk-prune", &name, json!({ "removed": done.removed, "kept": done.kept.len(), "stopped": done.stopped, "freed_bytes": freed, "planned": plan.remove.len() }));
            let kept: Vec<Value> = done.kept.iter().take(20).map(|(p, why)| json!({ "path": p, "reason": why })).collect();
            Ok(json!({ "applied": true, "plan": summary, "removed": done.removed, "kept": kept, "kept_total": done.kept.len(), "stopped": done.stopped, "freed_bytes": freed }))
        })
        .await?
    }

    /// `purge` frees space now (see `disk::Policy::purge`); `deps` adds dependencies to it.
    pub async fn disk_clean(self: &Arc<Self>, apply: bool, include_unmanaged: bool, purge: bool, deps: bool) -> Result<Value> {
        let (_, runs) = self.snapshot();
        let db = self.db.clone();
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // A project policy changed on disk must take effect even if nothing has refreshed
            // the daemon's in-memory config since the last scheduled clean.
            let configs = config::load_all()?;
            let policy = disk::Policy { measure: !apply, measure_deps: false, include_unmanaged: include_unmanaged || purge, purge, deps: purge && deps };
            let now = disk::now_secs();
            let mut done = Vec::new();
            let mut blocked = Vec::new();
            let mut freed_total: i64 = 0;
            let (all, errors) = worktree_inventory(&db, &configs, &runs);
            for (cfg, wt) in all {
                // Deepest paths first, so a nested item (.next/dev/cache) goes before its parent (.next/dev).
                let candidates = disk::candidates(&cfg, &wt, policy, now);
                // Dependencies a purge was not asked to take are not "kept": they were never in scope.
                let out_of_scope = |c: &disk::Candidate| purge && !deps && c.kind == crate::model::DiskKind::Deps;
                blocked.extend(candidates.iter().filter(|c| !c.eligible && !out_of_scope(c)).map(|c| json!({ "run": c.run, "path": c.path, "reason": c.reason })));
                let mut eligible: Vec<_> = candidates.into_iter().filter(|c| c.eligible).collect();
                eligible.sort_by_key(|c| std::cmp::Reverse(c.path.components().count()));
                #[cfg(test)]
                if let Some(h) = me.clean_hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    h();
                }
                for c in eligible {
                    if !apply {
                        done.push(json!({ "run": c.run, "path": c.path, "item": c.item, "size": c.size, "reason": c.reason }));
                        continue;
                    }
                    // Status and claim are read again for every deletion: the snapshot above can be
                    // minutes old by now (review #14).
                    let result = current_disk_config(&cfg).and_then(|current| {
                        disk::clean_one(&current, &me.fresh_info(&db, &wt), &c.path, policy)
                    });
                    match result {
                        Ok(freed) => {
                            freed_total += freed;
                            done.push(json!({ "run": c.run, "path": c.path, "item": c.item, "freed_bytes": freed }));
                        }
                        Err(e) => done.push(json!({ "run": c.run, "path": c.path, "item": c.item, "error": format!("{e:#}") })),
                    }
                }
            }
            Ok(json!({ "applied": apply, "items": done, "blocked": blocked, "freed_bytes": freed_total, "inventory_errors": errors }))
        })
        .await?
    }

    /// `wt` with its run status, stop time and claim re-read from live state.
    pub(super) fn fresh_info(&self, db: &Db, wt: &disk::WorktreeInfo) -> disk::WorktreeInfo {
        let k = format!("{}/{}", wt.project, wt.run);
        let rec = self.lock().state.runs.get(&k).map(|r| (r.spec.worktree.clone(), r.status, r.stopped_at));
        let rec = rec.filter(|(path, _, _)| same_checkout(path, &wt.worktree));
        let mut w = wt.clone();
        w.status = rec.as_ref().map(|r| r.1);
        w.stopped_at = rec.and_then(|r| r.2);
        w.claimed_by = claims::live_holder(db, &k, claims::now());
        w
    }
}

//! Auto-removal: the hourly sweep, the approved plan and apply, and candidates.

use super::*;

impl Daemon {
    /// Read-only: the current auto-removal candidates and the daily count. No fetch, no evaluation.
    pub fn autoremove_candidates(&self) -> Result<Value> {
        let gcfg = globalcfg::GlobalConfig::load()?;
        let st = autoremove::load_state(&self.db)?;
        autoremove::candidates_json(&st, &gcfg.auto_remove)
    }

    /// Remove one auto-removal item, after re-checking live state: pinned, or used since the snapshot.
    pub(super) fn ar_remove(self: &Arc<Self>, rt: &tokio::runtime::Handle, it: &autoremove::Item) -> Result<()> {
        if crate::evaluation::stopped() { bail!("evaluation cancelled or budget exhausted"); }
        {
            let inner = self.lock();
            let r = inner.state.runs.get(&it.key).ok_or_else(|| anyhow!("run is no longer registered"))?;
            if r.pinned {
                bail!("pinned since the evaluation started");
            }
            if autoremove::Events::from_record(r) != it.events || !matches!(r.status, RunStatus::Stopped | RunStatus::Crashed) {
                bail!("the run was used since the evaluation started");
            }
        }
        rt.block_on(self.worktree_rm("autoremove", None, &it.key, false)).map(|_| ())
    }

    /// One auto-removal evaluation now (the hourly tick calls this too). `dry_run` decides and
    /// reports without removing, auditing or saving. Blocking work runs on the blocking pool with a deadline.
    pub async fn autoremove(self: &Arc<Self>, dry_run: bool) -> Result<Value> {
        let gcfg = globalcfg::GlobalConfig::load()?;
        if !gcfg.auto_remove.enabled && !dry_run {
            bail!(
                "auto_remove is off. Review and approve removals with `setu autoremove --plan`, then `setu autoremove --apply <id>`; or set `enabled = true` under [auto_remove] in {} for hourly removal",
                globalcfg::config_path().display()
            );
        }
        let policy = autoremove::check_cfg(&gcfg.auto_remove)?;
        self.record_request_times();
        let runs = self.lock().state.runs.clone();
        let cfgs = config::load_all()?;
        let me = Arc::clone(self);
        let rt = tokio::runtime::Handle::current();
        let job = crate::evaluation::run(autoremove::SWEEP_BUDGET, move || -> Result<Value> {
            let _guard = me.ar_lock.try_lock().map_err(|_| anyhow!("an auto-remove evaluation is already running"))?;
            let items = autoremove::items_from(&cfgs, &runs, |_| None);
            let mut st = autoremove::load_state(&me.db)?;
            let now = crate::disk::now_secs();
            let capped = st.removals.day == autoremove::local_day(now) && st.removals.count >= policy.daily_cap;
            if !dry_run && !capped { autoremove::sync_excludes(&cfgs); }
            let audit = |op: &str, run: &str, extra: Value| worktree::audit("autoremove", None, op, run, extra);
            let remove = |it: &autoremove::Item| me.ar_remove(&rt, it);
            let save = |s: &autoremove::AutoState| autoremove::save_state(&me.db, s);
            let claim = |k: &str| claims::live_holder(&me.db, k, claims::now());
            // One merged-PR list per evaluation instead of a `gh` call per branch.
            let prs = autoremove::MergedPrs::new(&autoremove::real_gh_merged, &autoremove::real_gh);
            let gh = |main: &std::path::Path, branch: &str| prs.lookup(main, branch);
            let deps = autoremove::Deps { now, claim: &claim, day: autoremove::local_day(now), gh: &gh, audit: &audit, remove: &remove, save: &save, dry_run, fetches: Default::default() };
            let report = autoremove::sweep_batch(&items, &policy, &mut st, &deps, autoremove::SWEEP_ITEMS);
            let mut pruned = Vec::new();
            if !dry_run {
                autoremove::save_state(&me.db, &st)?;
                if !crate::evaluation::stopped() { pruned = autoremove::prune_archives(&paths::archive_dir(), now); }
                for p in &pruned {
                    worktree::audit("autoremove", None, "autoremove-pruned-archive", "", json!({ "archive": p }));
                }
            }
            Ok(json!({ "dry_run": dry_run, "decisions": report.decisions, "scan": { "scanned": report.scanned, "remaining": report.remaining, "capped": report.capped, "interrupted": report.interrupted, "cursor": report.cursor }, "removed_today": st.removals.count, "daily_cap": policy.daily_cap, "pruned_archives": pruned.len() }))
        });
        job.await?
    }

    /// `setu autoremove --plan`: evaluate every run with the normal thresholds but no grace period,
    /// store the eligible ones as a plan and return it. Removes nothing; works with auto-removal off.
    pub async fn autoremove_plan(self: &Arc<Self>) -> Result<Value> {
        let gcfg = globalcfg::GlobalConfig::load()?;
        let policy = autoremove::check_cfg(&gcfg.auto_remove)?;
        self.record_request_times();
        let runs = self.lock().state.runs.clone();
        let cfgs = config::load_all()?;
        let me = Arc::clone(self);
        let job = crate::evaluation::run(Duration::from_secs(3 * 3600), move || -> Result<Value> {
            let _guard = me.ar_lock.try_lock().map_err(|_| anyhow!("an auto-remove evaluation is already running"))?;
            autoremove::sync_excludes(&cfgs);
            let items = autoremove::items_from(&cfgs, &runs, |_| None);
            let now = crate::disk::now_secs();
            let audit = |_: &str, _: &str, _: Value| {};
            let remove = |_: &autoremove::Item| -> Result<()> { bail!("a plan never removes") };
            let save = |_: &autoremove::AutoState| -> Result<()> { Ok(()) };
            let claim = |k: &str| claims::live_holder(&me.db, k, claims::now());
            // One merged-PR list per evaluation instead of a `gh` call per branch.
            let prs = autoremove::MergedPrs::new(&autoremove::real_gh_merged, &autoremove::real_gh);
            let gh = |main: &std::path::Path, branch: &str| prs.lookup(main, branch);
            let deps = autoremove::Deps { now, claim: &claim, day: autoremove::local_day(now), gh: &gh, audit: &audit, remove: &remove, save: &save, dry_run: true, fetches: Default::default() };
            let (plan, decisions) = autoremove::make_plan(&items, &policy, &deps);
            if crate::evaluation::stopped() { bail!("making the plan cancelled or budget exhausted; no partial plan saved"); }
            autoremove::save_plan(&me.db, (!plan.entries.is_empty()).then_some(&plan))?;
            if !plan.entries.is_empty() {
                worktree::audit("autoremove", None, "autoremove-planned", "", json!({ "plan": plan.id, "entries": plan.entries.len() }));
            }
            let registered: BTreeSet<PathBuf> = runs.values().map(|r| r.spec.worktree.clone()).collect();
            let unmanaged: Vec<Value> = autoremove::unmanaged(&cfgs, &registered).into_iter().map(|(p, path)| json!({ "project": p, "path": path })).collect();
            Ok(json!({
                "id": (!plan.entries.is_empty()).then(|| plan.id.clone()),
                "created": plan.created,
                "expires": plan.created + crate::settings::removal_plan_keep_secs(),
                "entries": plan.entries,
                "decisions": decisions,
                "unmanaged": unmanaged,
            }))
        });
        job.await?
    }

    /// Read-only: the stored plan, or null.
    pub fn autoremove_plan_show(&self) -> Result<Value> {
        Ok(serde_json::to_value(autoremove::load_plan(&self.db)?)?)
    }

    /// `setu autoremove --apply <id>`: remove the stored plan's entries that are still eligible,
    /// unused and at the planned HEAD. The plan is consumed whatever happens.
    pub async fn autoremove_apply(self: &Arc<Self>, id: &str) -> Result<Value> {
        let gcfg = globalcfg::GlobalConfig::load()?;
        let policy = autoremove::check_cfg(&gcfg.auto_remove)?;
        let plan = autoremove::load_plan(&self.db)?.ok_or_else(|| anyhow!("no plan to apply; make one with `setu autoremove --plan`"))?;
        if plan.id != id {
            bail!("plan {id} is not the current plan ({}); run `setu autoremove --plan` again and apply the id it prints", plan.id);
        }
        let now = crate::disk::now_secs();
        if now.saturating_sub(plan.created) > crate::settings::removal_plan_keep_secs() {
            autoremove::save_plan(&self.db, None)?;
            bail!("plan {id} is older than a day; run `setu autoremove --plan` again");
        }
        self.record_request_times();
        let runs = self.lock().state.runs.clone();
        let cfgs = config::load_all()?;
        let me = Arc::clone(self);
        let rt = tokio::runtime::Handle::current();
        let job = crate::evaluation::run(Duration::from_secs(6 * 3600), move || -> Result<Value> {
            let _guard = me.ar_lock.try_lock().map_err(|_| anyhow!("an auto-remove evaluation is already running"))?;
            // Consumed up front: a plan is approved once, even if this run is interrupted.
            autoremove::save_plan(&me.db, None)?;
            autoremove::sync_excludes(&cfgs);
            let items = autoremove::items_from(&cfgs, &runs, |_| None);
            let audit = |op: &str, run: &str, extra: Value| worktree::audit("autoremove", None, op, run, extra);
            let remove = |it: &autoremove::Item| me.ar_remove(&rt, it);
            let save = |_: &autoremove::AutoState| -> Result<()> { Ok(()) };
            let claim = |k: &str| claims::live_holder(&me.db, k, claims::now());
            // One merged-PR list per evaluation instead of a `gh` call per branch.
            let prs = autoremove::MergedPrs::new(&autoremove::real_gh_merged, &autoremove::real_gh);
            let gh = |main: &std::path::Path, branch: &str| prs.lookup(main, branch);
            let deps = autoremove::Deps { now, claim: &claim, day: autoremove::local_day(now), gh: &gh, audit: &audit, remove: &remove, save: &save, dry_run: false, fetches: Default::default() };
            let decisions = autoremove::apply_plan(&plan, &items, &policy, &deps);
            let removed = decisions.iter().filter(|d| d.action == "removed").count();
            Ok(json!({ "plan": plan.id, "decisions": decisions, "removed": removed, "interrupted": crate::evaluation::stopped() }))
        });
        job.await?
    }
}

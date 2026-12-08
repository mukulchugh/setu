//! `setu rm`: the persisted, resumable removal (guards, archive, git remove, state) and the removed list.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    Stop,
    Guards,
    Archive,
    Remove,
    DropState,
    ReleaseLease,
    Marker,
    Done,
}

/// The persisted removal record. While `step != Done` it is a pending operation (retry resumes
/// at `step`); at `Done` it is the marker `restore` works from. `force` is deliberately not stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpRecord {
    pub version: u32,
    pub id: String,
    pub project: String,
    pub run: String,
    pub worktree: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    /// The next step to run.
    pub step: Step,
    pub archive: Option<PathBuf>,
    pub archived_files: usize,
    pub started: u64,
    pub updated: u64,
    pub finished: Option<u64>,
    pub last_error: Option<String>,
    /// `--force` saved the dirty changes here (`refs/setu-backup/<branch>`) before removing.
    #[serde(default)]
    pub backup_ref: Option<String>,
    /// Set right before `git worktree remove` runs. If that is interrupted, the checkout is left
    /// with tracked files deleted; a retry treats deletions-only as the half-finished removal.
    #[serde(default)]
    pub delete_started: bool,
    /// Where the checkout was moved for background deletion, when the fast path was taken.
    #[serde(default)]
    pub trashed: Option<PathBuf>,
}

pub(super) fn check_key(key: &str) -> Result<()> {
    let (p, r) = key.split_once('/').ok_or_else(|| anyhow!("run {key:?} must be project/run"))?;
    for part in [p, r] {
        if part.is_empty() || part.contains('/') || part.starts_with('.') {
            bail!("bad run name {key:?}");
        }
    }
    Ok(())
}

pub(super) fn op_row(c: &crate::db::Conn, key: &str) -> Result<Option<OpRecord>> {
    let json: Option<String> = c.query_opt("SELECT record_json FROM removal_ops WHERE run_key = ?1", [key], |r| Ok(r.get::<String>(0)?))?;
    json.map(|j| serde_json::from_str(&j).with_context(|| format!("corrupt operation record for {key}"))).transpose()
}

pub fn load_op(db: &Db, key: &str) -> Result<Option<OpRecord>> {
    check_key(key)?;
    db.with(|c| op_row(c, key))
}

/// Insert or replace a removal record (one row per run).
pub fn put_op_tx(c: &crate::db::Conn, rec: &OpRecord) -> Result<()> {
    let step = serde_json::to_value(rec.step)?;
    c.execute(
        "INSERT INTO removal_ops (run_key, op_id, step, record_json, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(run_key) DO UPDATE SET op_id=excluded.op_id, step=excluded.step, record_json=excluded.record_json, updated_at=excluded.updated_at",
        crate::db::params![format!("{}/{}", rec.project, rec.run), rec.id.clone(), step.as_str().unwrap_or("").to_string(), serde_json::to_string(rec)?, rec.updated as i64],
    )?;
    Ok(())
}

pub(super) fn save_op(db: &Db, rec: &OpRecord) -> Result<()> {
    check_key(&format!("{}/{}", rec.project, rec.run))?;
    db.with(|c| put_op_tx(c, rec))
}

/// An unfinished removal blocks `new` and `start` for that run. An unreadable record counts as pending.
pub fn pending_removal(db: &Db, key: &str) -> bool {
    match load_op(db, key) {
        Ok(None) => false,
        Ok(Some(r)) => r.step != Step::Done,
        Err(_) => true,
    }
}

pub(super) fn all_ops(db: &Db) -> Vec<OpRecord> {
    db.with(|c| {
        let rows: Vec<String> = c.query("SELECT record_json FROM removal_ops ORDER BY run_key", (), |r| Ok(r.get::<String>(0)?))?;
        Ok(rows.iter().filter_map(|j| serde_json::from_str(j).ok()).collect())
    })
    .unwrap_or_default()
}

/// What the daemon (or a test) provides to `rm`.
pub trait RmHost {
    /// Stop the run's processes; must be idempotent.
    fn stop(&self) -> Result<()>;
    /// Holder of a live claim, if any.
    fn claim_holder(&self) -> Option<String>;
    /// Some(status) when the run is not stopped.
    fn running(&self) -> Option<String>;
    /// Forget the run in daemon state (and its claim file); idempotent.
    fn drop_state(&self) -> Result<()>;
    /// Release the port lease; idempotent.
    fn release_lease(&self) -> Result<()>;
    /// Steps 5 to 7 (drop state, release lease, marker) commit together: `extra` deletes the run,
    /// lease and claim rows and writes the finished marker, and runs inside the one transaction.
    /// The daemon overrides this to write its state snapshot in the same transaction.
    fn commit_teardown(&self, db: &Db, extra: &mut dyn FnMut(&crate::db::Conn) -> Result<()>) -> Result<()> {
        db.tx(|tx| extra(tx))
    }
    /// Called after each step has been recorded; an error here simulates a crash (tests).
    fn after_step(&self, _step: Step) -> Result<()> {
        Ok(())
    }
}

pub struct RmCtx<'a> {
    pub project: &'a str,
    pub run: &'a str,
    /// Where the worktree is (or was).
    pub worktree: &'a Path,
    pub repo: &'a Path,
    /// The project's disk items: their paths (as their markers allow) are regenerable and not archived.
    pub declared: &'a [DiskItem],
    pub archive_root: &'a Path,
    pub db: &'a Db,
    pub force: bool,
    pub host: &'a dyn RmHost,
    /// Refuse to archive more than this many bytes of ignored data; `None` means `settings::archive_max`.
    pub archive_cap: Option<u64>,
    /// Validated proof that the branch tip is integrated into a freshly fetched base (a merged
    /// pull request for exactly this head, or an offline merge-tree/cherry match). Arguments:
    /// the worktree, whether a fetch just ran, and the head the removal was planned for. The
    /// "unpushed" guard accepts exactly this proof and nothing else, and it is evaluated again
    /// at every guard check, the last one right before deletion (review B8).
    pub merge_proof: Option<&'a MergeProofFn<'a>>,
}

pub type MergeProofFn<'a> = dyn Fn(&Path, bool, Option<&str>) -> Option<String> + 'a;

/// `guards` after letting a validated merge proof account for otherwise unpushed commits.
pub(super) fn guards_with_proof(ctx: &RmCtx, mut g: GuardInput, fetched: bool, expected_head: Option<&str>) -> Vec<Reason> {
    if let (Fact::Known(v), Some(proof)) = (&g.unpushed, ctx.merge_proof) {
        if !v.is_empty() && !g.force && proof(ctx.worktree, fetched, expected_head).is_some() {
            g.unpushed = Fact::Known(vec![]);
        }
    }
    guards(&g)
}

#[derive(Debug, Clone, Serialize)]
pub struct RmOutcome {
    pub run: String,
    pub removed: bool,
    pub archive: Option<PathBuf>,
    pub archived_files: usize,
    pub branch: Option<String>,
    /// True when the record already said removed.
    pub already: bool,
    /// The checkout was moved to the project's trash; its space is freed in the background.
    #[serde(default)]
    pub freeing_in_background: bool,
}

/// A guard refusal: the reasons, nothing destructive done.
#[derive(Debug)]
pub struct Refused(pub Vec<Reason>);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "refusing to remove: ")?;
        for (i, r) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, "; ")?;
            }
            write!(f, "[{}] {}", r.code, r.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for Refused {}

pub(super) fn facts_ctx(ctx: &RmCtx, skip_procs: bool) -> FactCtx {
    FactCtx { is_main: ctx.run == "main", claim: ctx.host.claim_holder(), running: if skip_procs { None } else { ctx.host.running() }, force: ctx.force, skip_procs }
}

/// Remove a worktree: stop, guards, archive, git remove, drop state, release lease, marker.
/// Resumable: a record at `step` continues there. The branch is never deleted.
pub fn rm(ctx: &RmCtx) -> Result<RmOutcome> {
    let key = format!("{}/{}", ctx.project, ctx.run);
    let existing = match load_op(ctx.db, &key)? {
        // A finished removal whose path holds a live checkout again (the same run name created or
        // adopted anew) describes the old worktree, not this one: answering "already removed" would
        // keep the new checkout forever (and count against auto-removal's daily cap). Treat it as a
        // fresh removal with the full guards. The old record is left as it is: a refusal persists
        // nothing, and the new removal's first save replaces it (`put_op_tx` upserts by run key).
        Some(r) if r.step == Step::Done && ctx.worktree.is_dir() && git(ctx.worktree, &["rev-parse", "--show-toplevel"], crate::settings::git_quick_timeout()).is_ok_and(|o| canon(Path::new(o.text().trim())) == canon(ctx.worktree)) => None,
        other => other,
    };
    let mut rec = match existing {
        Some(r) if r.step == Step::Done => {
            return Ok(RmOutcome { run: key, removed: true, archive: r.archive, archived_files: r.archived_files, branch: r.branch, already: true, freeing_in_background: false });
        }
        Some(r) => {
            if ctx.worktree.exists() && canon(&r.worktree) != canon(ctx.worktree) {
                bail!("the pending removal of {key} was for {}, but {} is a different checkout; refusing to touch it", r.worktree.display(), ctx.worktree.display());
            }
            r
        }
        None => {
            if ctx.run == "main" {
                let g = GuardInput { is_main: true, dirty: Fact::Known(vec![]), unpushed: Fact::Known(vec![]), fetch: Fact::Known(()), procs: vec![], procs_error: None, claim: None, running: None, force: ctx.force };
                return Err(Refused(guards(&g)).into());
            }
            if !ctx.worktree.is_dir() {
                bail!("{} does not exist; nothing to remove", ctx.worktree.display());
            }
            // Preflight (invariant 10): nothing is persisted or signalled if the tree is not safe.
            let mut reasons = guards_with_proof(ctx, collect_facts(ctx.worktree, facts_ctx(ctx, true)), true, None);
            reasons.extend(submodule_reasons(ctx.worktree));
            if !reasons.is_empty() {
                return Err(Refused(reasons).into());
            }
            let branch = git(ctx.worktree, &["symbolic-ref", "--short", "-q", "HEAD"], crate::settings::git_quick_timeout()).ok().map(|o| o.text().trim().to_string()).filter(|b| !b.is_empty());
            let head = git(ctx.worktree, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()).ok().map(|o| o.text().trim().to_string());
            let now = crate::claims::now();
            let rec = OpRecord {
                version: 1,
                id: format!("{now:x}-{:x}", std::process::id()),
                project: ctx.project.into(),
                run: ctx.run.into(),
                worktree: canon(ctx.worktree),
                branch,
                head,
                step: Step::Stop,
                archive: None,
                archived_files: 0,
                started: now,
                updated: now,
                finished: None,
                last_error: None,
                backup_ref: None,
                delete_started: false,
                trashed: None,
            };
            save_op(ctx.db, &rec)?;
            rec
        }
    };
    while rec.step != Step::Done {
        let step = rec.step;
        let res = if matches!(step, Step::DropState | Step::ReleaseLease | Step::Marker) { teardown(ctx, &mut rec) } else { advance(ctx, &mut rec) };
        match res {
            Ok(()) => {
                // Steps 5 to 7 are one commit; the hook still fires for each so a crash can be simulated after any of them.
                let steps: &[Step] = if matches!(step, Step::DropState | Step::ReleaseLease | Step::Marker) { &[Step::DropState, Step::ReleaseLease, Step::Marker] } else { &[step] };
                for s in steps {
                    ctx.host.after_step(*s)?;
                }
            }
            Err(e) => {
                rec.last_error = Some(format!("{e:#}"));
                rec.updated = crate::claims::now();
                let _ = save_op(ctx.db, &rec);
                return Err(e);
            }
        }
    }
    Ok(RmOutcome { run: key, removed: true, freeing_in_background: rec.trashed.is_some(), archive: rec.archive, archived_files: rec.archived_files, branch: rec.branch, already: false })
}

/// Run one step and record the next. Leaving `Guards` re-checks the claim table in the same
/// transaction that records the transition, so a claim taken meanwhile cannot slip past.
pub(super) fn advance(ctx: &RmCtx, rec: &mut OpRecord) -> Result<()> {
    let step = rec.step;
    let next = run_step(ctx, rec)?;
    rec.step = next;
    rec.updated = crate::claims::now();
    rec.last_error = None;
    let key = format!("{}/{}", rec.project, rec.run);
    let res = ctx.db.tx(|tx| {
        if step == Step::Guards {
            let held = tx
                .query_opt("SELECT holder, pid, pid_start, since, heartbeat FROM claims WHERE run_key = ?1", [key.as_str()], |r| {
                    Ok(crate::claims::Claim { run: key.clone(), holder: r.get(0)?, pid: r.get::<Option<i64>>(1)?.map(|p| p as i32), start_time: r.get::<Option<i64>>(2)?.map(|t| t as u64), created: r.get::<i64>(3)? as u64, heartbeat: r.get::<i64>(4)? as u64 })
                })?
                .filter(|c| !crate::claims::is_stale(c, rec.updated));
            if let Some(c) = held {
                return Err(Refused(vec![Reason { code: "claim", message: format!("a live writer claim is held by {}; it must release it (or go stale) first", c.holder) }]).into());
            }
        }
        put_op_tx(tx, rec)
    });
    if res.is_err() {
        rec.step = step;
    }
    res
}

/// Steps 5 to 7 in one transaction: forget the run, release its lease and claim, write the marker.
pub(super) fn teardown(ctx: &RmCtx, rec: &mut OpRecord) -> Result<()> {
    ctx.host.drop_state()?;
    ctx.host.release_lease()?;
    let key = format!("{}/{}", rec.project, rec.run);
    let now = crate::claims::now();
    let mut done = rec.clone();
    done.step = Step::Done;
    done.updated = now;
    done.finished = Some(now);
    done.last_error = None;
    ctx.host.commit_teardown(ctx.db, &mut |tx| {
        tx.execute("DELETE FROM claims WHERE run_key = ?1", [key.as_str()])?;
        tx.execute("DELETE FROM leases WHERE run_key = ?1", [key.as_str()])?;
        tx.execute("DELETE FROM runs WHERE key = ?1", [key.as_str()])?;
        put_op_tx(tx, &done)
    })?;
    *rec = done;
    Ok(())
}

/// Execute `rec.step`; returns the step to record next. May update other record fields.
pub(super) fn run_step(ctx: &RmCtx, rec: &mut OpRecord) -> Result<Step> {
    match rec.step {
        Step::Stop => {
            ctx.host.stop().context("stopping the run")?;
            stop_worktree_daemons(ctx.worktree);
            Ok(Step::Guards)
        }
        Step::Guards => {
            // A vanished checkout has nothing left to protect; teardown still completes.
            if ctx.worktree.is_dir() {
                let reasons = guards_with_proof(ctx, collect_facts(ctx.worktree, facts_ctx(ctx, false)), true, rec.head.as_deref());
                if !reasons.is_empty() {
                    return Err(Refused(reasons).into());
                }
                Ok(Step::Archive)
            } else {
                Ok(Step::Remove)
            }
        }
        Step::Archive => {
            if !ctx.worktree.is_dir() {
                return Ok(Step::Remove);
            }
            if rec.archive.is_none() {
                let p = archive_path(ctx.archive_root, ctx.project, ctx.run, &compact_ts());
                rec.archive = Some(p);
                save_op(ctx.db, rec)?; // plan the name first, so a retry never writes a second archive
            }
            if rec.archive.as_ref().is_some_and(|d| d.exists()) {
                return Ok(Step::Remove);
            }
            make_archive(ctx, rec)?;
            Ok(Step::Remove)
        }
        Step::Remove => {
            let wt = ctx.worktree;
            if wt.exists() {
                if !is_registered(ctx.repo, wt)? {
                    bail!("{} exists but is not a worktree of this repo any more; refusing to delete it", wt.display());
                }
                // A resumed removal never trusts an earlier step as permission to delete (review #2):
                // the checkout, the live guards and the ignored data are all checked again.
                let now_branch = git(wt, &["symbolic-ref", "--short", "-q", "HEAD"], crate::settings::git_quick_timeout()).ok().map(|o| o.text().trim().to_string()).filter(|b| !b.is_empty());
                if rec.branch.is_some() && now_branch != rec.branch {
                    bail!("{} is on {:?} but the removal was planned for {:?}; refusing to delete a different checkout", wt.display(), now_branch, rec.branch);
                }
                let mut facts = collect_facts_opt(wt, facts_ctx(ctx, false), false);
                // An interrupted `git worktree remove` leaves tracked files deleted. They are still in
                // HEAD (which the unpushed guard protects), so they are not work to keep; anything
                // else (an edit, a new file) still refuses.
                let half_deleted = rec.delete_started && matches!(&facts.dirty, Fact::Known(v) if !v.is_empty() && v.iter().all(|l| l.starts_with(" D ")));
                if half_deleted {
                    facts.dirty = Fact::Known(vec![]);
                }
                let mut reasons = guards_with_proof(ctx, facts, false, rec.head.as_deref());
                reasons.extend(submodule_reasons(wt));
                if !reasons.is_empty() {
                    return Err(Refused(reasons).into());
                }
                refresh_archive(ctx, rec)?;
                if ctx.force {
                    backup_dirty(ctx, rec)?;
                }
                // `prune` skips locked entries, so a lock must refuse before the checkout moves.
                if is_locked(ctx.repo, wt)? {
                    bail!("the worktree is locked. Run `git worktree unlock {}` if the lock is stale, then retry", wt.display());
                }
                if !rec.delete_started {
                    rec.delete_started = true;
                    save_op(ctx.db, rec)?;
                }
                // Fast path: a rename into the project's trash (same volume) takes milliseconds;
                // `git worktree remove` deletes ~300k files in place and takes minutes. The files
                // are deleted later by the one background sweeper.
                if let Some(dest) = move_to_trash(ctx.repo, wt, &rec.id) {
                    rec.trashed = Some(dest);
                    save_op(ctx.db, rec)?;
                } else {
                    let wt_s = wt.to_string_lossy().into_owned();
                    let mut args = vec!["worktree", "remove"];
                    if ctx.force || half_deleted {
                        args.push("--force");
                    }
                    args.extend(["--", &wt_s]);
                    git(ctx.repo, &args, crate::settings::remove_timeout()).map_err(|e| match &e {
                        ExecError::Unknown(_) => anyhow!("git worktree remove finished with an unknown result ({e}); the record is kept, retry to continue"),
                        ExecError::Failed { stderr, .. } if stderr.contains("locked") => anyhow!("git worktree remove refused: the worktree is locked ({}). Run `git worktree unlock {}` if the lock is stale, then retry", stderr.trim(), wt.display()),
                        ExecError::Failed { stderr, .. } if stderr.contains("submodule") => anyhow!("git worktree remove refused: it contains submodules ({}). Deinitialise them (`git submodule deinit --all`) after saving any local commits, then retry", stderr.trim()),
                        _ => anyhow!("git worktree remove: {e}"),
                    })?;
                }
            }
            git(ctx.repo, &["worktree", "prune"], crate::settings::git_quick_timeout()).map_err(|e| anyhow!("git worktree prune: {e}"))?;
            // Never drop state while git still lists the checkout, at its old place or in the trash.
            if is_registered(ctx.repo, &rec.worktree)? || rec.trashed.as_deref().is_some_and(|t| is_registered(ctx.repo, t).unwrap_or(true)) {
                bail!("git still lists {} after `git worktree prune`; the record is kept, retry to continue", rec.worktree.display());
            }
            if rec.trashed.is_some() {
                request_sweep(ctx.repo);
            }
            // Nested branch names leave empty parent folders behind.
            let pdir = canon(&naming::project_dir(ctx.repo));
            let mut parent = rec.worktree.parent();
            while let Some(p) = parent {
                if p == pdir || !p.starts_with(&pdir) || std::fs::remove_dir(p).is_err() {
                    break;
                }
                parent = p.parent();
            }
            Ok(Step::DropState)
        }
        // Steps 5 to 7 run together in `teardown`; a record left at either of the later two (older data) finishes there too.
        Step::DropState | Step::ReleaseLease | Step::Marker | Step::Done => Ok(Step::Done),
    }
}

/// Initialised submodules keep their git data inside the superproject's admin dir, which
/// `git worktree remove` deletes: refuse until they are dealt with (never retried as "unknown").
pub(super) fn submodule_reasons(wt: &Path) -> Vec<Reason> {
    if !wt.join(".gitmodules").exists() {
        return vec![];
    }
    match git(wt, &["submodule", "status"], crate::settings::git_quick_timeout()) {
        Ok(o) => {
            let live = o.text().lines().filter(|l| !l.trim().is_empty() && !l.starts_with('-')).count();
            if live == 0 {
                vec![]
            } else {
                vec![Reason { code: "submodule", message: format!("{live} initialised submodule(s): their local commits live inside the worktree's git data. Run `git submodule deinit --all` (after pushing anything local) and retry") }]
            }
        }
        Err(e) => vec![Reason { code: "submodule", message: format!("could not inspect submodules: {e}") }],
    }
}

/// `--force` discards dirty changes: save them first as a commit under `refs/setu-backup/<branch>`
/// (tracked edits and untracked files; ignored files are archived instead).
pub(super) fn backup_dirty(ctx: &RmCtx, rec: &mut OpRecord) -> Result<()> {
    let wt = ctx.worktree;
    let dirty = git(wt, &["status", "--porcelain", "--untracked-files=all"], crate::settings::git_timeout()).map_err(|e| anyhow!("could not read the worktree status before a forced removal: {e}"))?;
    if dirty.stdout.is_empty() {
        return Ok(());
    }
    let name = match &rec.branch {
        Some(b) => b.clone(),
        None => format!("detached-{}", rec.head.as_deref().unwrap_or("head").chars().take(12).collect::<String>()),
    };
    let refname = format!("refs/setu-backup/{name}");
    let idx = ctx.archive_root.join(format!(".backup-index-{}-{}", std::process::id(), TMP_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(ctx.archive_root)?;
    let with_idx = |args: &[&str]| -> std::result::Result<Out, ExecError> {
        let mut c = git_cmd(wt, args);
        c.env("GIT_INDEX_FILE", &idx).env("GIT_AUTHOR_NAME", "setu").env("GIT_AUTHOR_EMAIL", "setu@localhost").env("GIT_COMMITTER_NAME", "setu").env("GIT_COMMITTER_EMAIL", "setu@localhost");
        exec(c, crate::settings::git_timeout())
    };
    let res = (|| -> Result<String> {
        with_idx(&["read-tree", "HEAD"]).map_err(|e| anyhow!("backup: {e}"))?;
        with_idx(&["add", "-A"]).map_err(|e| anyhow!("backup: {e}"))?;
        let tree = with_idx(&["write-tree"]).map_err(|e| anyhow!("backup: {e}"))?.text().trim().to_string();
        let msg = format!("setu backup of uncommitted changes before a forced removal of {}", ctx.run);
        let commit = with_idx(&["-c", "commit.gpgsign=false", "commit-tree", &tree, "-p", "HEAD", "-m", &msg]).map_err(|e| anyhow!("backup: {e}"))?.text().trim().to_string();
        git_ok(wt, &["update-ref", &refname, &commit])?;
        Ok(refname.clone())
    })();
    let _ = std::fs::remove_file(&idx);
    rec.backup_ref = Some(res.context("saving the uncommitted changes before a forced removal failed; nothing was deleted")?);
    save_op(ctx.db, rec)
}

/// Finished removals that `restore` can still work from, newest first (read-only, for the app).
/// `archive_size` is null when the archive file is gone (pruned): the branch alone can still be restored.
pub fn removed_list(db: &Db) -> Vec<serde_json::Value> {
    let mut rows: Vec<(u64, serde_json::Value)> = Vec::new();
    for r in all_ops(db) {
        if r.step != Step::Done {
            continue;
        }
        let at = r.finished.unwrap_or(r.updated);
        let size = r.archive.as_ref().and_then(|a| std::fs::metadata(a).ok()).map(|m| m.len());
        rows.push((
            at,
            serde_json::json!({
                "run": format!("{}/{}", r.project, r.run),
                "project": r.project,
                "branch": r.branch,
                "removed_at": at,
                "archive": r.archive,
                "archive_size": size,
            }),
        ));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    rows.into_iter().map(|(_, v)| v).collect()
}

/// A tool daemon the worktree left behind (an Nx daemon, say): detached (its parent is launchd)
/// and running a script from the worktree's own dependencies. Removing the worktree removes
/// that script, so the daemon has nothing left to serve. An attached process, the project's own
/// code, or a program merely installed there is not one: those still refuse the removal.
pub fn is_worktree_daemon(wt: &Path, ppid: i32, args: &[String]) -> bool {
    ppid == 1
        && args.iter().skip(1).any(|a| {
            let p = Path::new(a);
            p.is_absolute() && p.starts_with(wt) && p.components().any(|c| c.as_os_str() == "node_modules")
        })
}

/// Stop the worktree's own daemons (see `is_worktree_daemon`) before the guards look for
/// processes: SIGTERM, then up to 3 s for them to exit. Survivors are left for the process
/// guard to report. Returns the pids signalled.
pub fn stop_worktree_daemons(wt: &Path) -> Vec<i32> {
    let Ok(root) = wt.canonicalize() else { return Vec::new() };
    let mine: Vec<i32> = procinfo::pids_with_cwd_under(&root)
        .into_iter()
        .filter(|p| *p > 1)
        .filter(|p| match (procinfo::ident(*p), procinfo::args(*p)) {
            (Some(i), Some(a)) => is_worktree_daemon(&root, i.ppid, &a),
            _ => false,
        })
        .collect();
    // A daemon's own children (its workers) go with it.
    let mut mine: Vec<i32> = mine.iter().flat_map(|p| std::iter::once(*p).chain(procinfo::descendants(*p))).filter(|p| *p > 1).collect();
    mine.sort_unstable();
    mine.dedup();
    for p in &mine {
        // SAFETY: plain kill(2) on a pid > 1 just read from the process table.
        unsafe { libc::kill(*p, libc::SIGTERM) };
    }
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while mine.iter().any(|p| procinfo::alive(*p)) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    if !mine.is_empty() {
        crate::db::record(crate::db::Event {
            ts: crate::disk::now_secs(),
            actor: Some("system".into()),
            client: None,
            kind: "worktree",
            op: "stop-daemons".into(),
            run_key: None,
            scope: None,
            name: None,
            detail: serde_json::json!({ "worktree": root, "pids": mine }),
        });
    }
    mine
}

//! Robust auto-removal (slice 7, part 2). Plan: docs/slices/07-worktrees.md, "Auto-removal".
//!
//! The one rule that shapes everything here (V1-REVIEW D1): **unknown means keep**. A worktree's
//! idle age comes only from Setu's own recorded event times (last start, last stop, last proxied
//! request). If none was ever recorded, or anything needed cannot be read, the worktree is not
//! eligible; an unknown age is never read as zero or as infinity. A run Setu registers but never
//! starts gets its stop time when Setu first sees it (`state::stamp_unknown_ages`), so its age
//! counts from that moment, never from earlier.
//!
//! Two phases: an eligible worktree first becomes a *candidate* (visible in `ls`), and is removed
//! only when it is still eligible after the grace period and not pinned. Any failing check
//! resets the candidate. Removal itself goes through `worktree::rm` (guards, archive, resumable).
//! Everything is blocking; the daemon calls it from the blocking pool.

use crate::config::parse_duration;
use crate::db::{params, Conn, Db};
use crate::disk::human_secs;
use crate::globalcfg::AutoRemoveCfg;
use crate::model::{ProjectConfig, RunRecord, RunStatus, WorktreeCfg};
use crate::worktree::{self, git, FactCtx};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const GH_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_FETCH: Duration = Duration::from_secs(120);

// ---------------------------------------------------------------- policy

#[derive(Debug, Clone)]
pub struct Policy {
    pub merged_after: u64,
    pub idle_after: u64,
    pub grace: u64,
    pub daily_cap: u32,
}

impl Policy {
    pub fn from_cfg(c: &AutoRemoveCfg) -> Result<Policy> {
        let d = |what: &str, s: &str| parse_duration(s).map(|d| d.as_secs()).with_context(|| format!("[auto_remove] {what}"));
        Ok(Policy { merged_after: d("merged_after", &c.merged_after)?, idle_after: d("idle_after", &c.idle_after)?, grace: d("grace", &c.grace)?, daily_cap: c.daily_cap })
    }
}

// ---------------------------------------------------------------- idle age

/// Setu's own event times for a run, unix seconds. Nothing else counts (never mtimes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Events {
    pub started: Option<u64>,
    pub stopped: Option<u64>,
    pub request: Option<u64>,
}

impl Events {
    pub fn from_record(r: &RunRecord) -> Events {
        Events { started: r.last_started_at, stopped: r.stopped_at, request: r.last_request_at }
    }
    pub fn last(&self) -> Option<u64> {
        [self.started, self.stopped, self.request].into_iter().flatten().max()
    }
}

/// Seconds since the latest recorded event. `None` when no event was ever recorded: unknown, never zero.
pub fn idle_age(ev: &Events, now: u64) -> Option<u64> {
    ev.last().map(|t| now.saturating_sub(t))
}

// ---------------------------------------------------------------- persisted state

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub since: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Removals {
    /// Local day, `YYYY-MM-DD`.
    pub day: String,
    pub count: u32,
}

/// The `autoremove` table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoState {
    pub candidates: BTreeMap<String, Candidate>,
    pub removals: Removals,
    /// Last audited skip reason per run, so an unchanged skip is not logged every hour.
    pub skips: BTreeMap<String, String>,
    /// Last visited key in a bounded pass; absent at the end of a pass.
    pub cursor: Option<String>,
    /// Local day on which reaching the daily cap was last audited, so it is logged once a day.
    pub capped_day: Option<String>,
}

/// Candidates, last audited skips and the daily counter, from the `autoremove` table.
pub fn load_state(db: &Db) -> Result<AutoState> {
    db.with(|c| {
        let mut st = AutoState::default();
        let rows = c.query("SELECT kind, key, since, reason, day, count FROM autoremove", (), |r| {
            Ok((r.get::<String>(0)?, r.get::<String>(1)?, r.get::<Option<i64>>(2)?, r.get::<Option<String>>(3)?, r.get::<Option<String>>(4)?, r.get::<Option<i64>>(5)?))
        })?;
        for (kind, key, since, reason, day, count) in rows {
            match kind.as_str() {
                "candidate" => {
                    st.candidates.insert(key, Candidate { since: since.unwrap_or(0) as u64, reason: reason.unwrap_or_default() });
                }
                "skip" => {
                    st.skips.insert(key, reason.unwrap_or_default());
                }
                "removals" => st.removals = Removals { day: day.unwrap_or_default(), count: count.unwrap_or(0) as u32 },
                _ => {}
            }
        }
        st.cursor = c.query("SELECT value FROM meta WHERE key = 'autoremove_cursor'", (), |r| Ok(r.get::<String>(0)?))?.into_iter().next();
        st.capped_day = c.query("SELECT value FROM meta WHERE key = 'autoremove_capped_day'", (), |r| Ok(r.get::<String>(0)?))?.into_iter().next();
        Ok(st)
    })
}

/// Replace the whole persisted state in one transaction.
pub fn save_tx(tx: &Conn, st: &AutoState) -> Result<()> {
    tx.execute("DELETE FROM autoremove", ())?;
    tx.execute("DELETE FROM meta WHERE key = 'autoremove_cursor'", ())?;
    if let Some(cursor) = &st.cursor {
        tx.execute("INSERT INTO meta (key, value) VALUES ('autoremove_cursor', ?1)", params![cursor.clone()])?;
    }
    tx.execute("DELETE FROM meta WHERE key = 'autoremove_capped_day'", ())?;
    if let Some(day) = &st.capped_day {
        tx.execute("INSERT INTO meta (key, value) VALUES ('autoremove_capped_day', ?1)", params![day.clone()])?;
    }
    for (k, c) in &st.candidates {
        tx.execute("INSERT INTO autoremove (kind, key, since, reason) VALUES ('candidate', ?1, ?2, ?3)", params![k.clone(), c.since as i64, c.reason.clone()])?;
    }
    for (k, r) in &st.skips {
        tx.execute("INSERT INTO autoremove (kind, key, reason) VALUES ('skip', ?1, ?2)", params![k.clone(), r.clone()])?;
    }
    tx.execute("INSERT INTO autoremove (kind, key, day, count) VALUES ('removals', '', ?1, ?2)", params![st.removals.day.clone(), st.removals.count as i64])?;
    Ok(())
}

pub fn save_state(db: &Db, st: &AutoState) -> Result<()> {
    db.tx(|tx| save_tx(tx, st))
}

/// Local calendar day for the daily cap.
pub fn local_day(now: u64) -> String {
    let t = now as libc::time_t;
    // SAFETY: localtime_r writes into our zeroed tm and reads t; no shared state.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return format!("utc-day-{}", now / 86_400);
        }
        tm
    };
    format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
}

// ---------------------------------------------------------------- inputs

/// One registered run the sweep may consider. Built only from runs Setu has a record of.
#[derive(Debug, Clone)]
pub struct Item {
    pub key: String,
    pub run: String,
    pub worktree: PathBuf,
    pub repo: PathBuf,
    pub main_dir: PathBuf,
    pub wt_cfg: WorktreeCfg,
    pub pinned: bool,
    pub events: Events,
    /// Holder of a live claim (an unreadable claim file counts as live).
    pub claim: Option<String>,
    /// Some(status) when the run is not stopped.
    pub running: Option<String>,
}

/// Build the items from Setu's records. A worktree with no run record is not here at all.
pub fn items_from(cfgs: &[ProjectConfig], runs: &BTreeMap<String, RunRecord>, claim: impl Fn(&str) -> Option<String>) -> Vec<Item> {
    let mut out = Vec::new();
    for (key, r) in runs {
        let Some(cfg) = cfgs.iter().find(|c| c.project == r.spec.id.project) else { continue };
        let running = match r.status {
            RunStatus::Running | RunStatus::Starting | RunStatus::Stopping | RunStatus::Preparing => Some(format!("{:?}", r.status).to_lowercase()),
            _ => None,
        };
        out.push(Item {
            key: key.clone(),
            run: r.spec.id.run.clone(),
            worktree: r.spec.worktree.clone(),
            repo: cfg.repo.clone(),
            main_dir: worktree::main_dir(cfg),
            wt_cfg: cfg.worktree.clone(),
            pinned: r.pinned,
            events: Events::from_record(r),
            claim: claim(key),
            running,
        });
    }
    out
}

/// What the sweep needs from the outside world. Tests inject fakes.
pub struct Deps<'a> {
    pub now: u64,
    /// Read live claims only for runs actually visited, rather than the entire fleet.
    pub claim: &'a dyn Fn(&str) -> Option<String>,
    /// Local day for `now` (a parameter so tests control the cap's day).
    pub day: String,
    /// `gh pr list --head <branch> --state merged --json ...` (a JSON array), run in the main worktree. Err = gh could not answer.
    pub gh: &'a dyn Fn(&Path, &str) -> std::result::Result<String, String>,
    pub audit: &'a dyn Fn(&str, &str, Value),
    /// Remove through the persisted `worktree::rm` path.
    pub remove: &'a dyn Fn(&Item) -> Result<()>,
    /// Persist state (called after every removal, so the cap survives a crash).
    pub save: &'a dyn Fn(&AutoState) -> Result<()>,
    /// Decide and report only: no removals, no audit, no saves.
    pub dry_run: bool,
    /// One fetch per repo per evaluation: every worktree of a project shares its repo's refs, so
    /// fetching once serves them all (hundreds of worktrees used to mean hundreds of fetches).
    pub fetches: std::cell::RefCell<BTreeMap<PathBuf, std::result::Result<(), String>>>,
}

/// Real `gh`, with the login PATH the daemon would give procs. Any failure is an `Err`.
pub fn real_gh(main: &Path, branch: &str) -> std::result::Result<String, String> {
    if branch.starts_with('-') {
        return Err("refusing a branch name that starts with '-'".into());
    }
    let mut c = Command::new("gh");
    c.current_dir(main)
        .args(["pr", "list", "--head", branch, "--state", "merged", "--limit", "20", "--json", "number,headRefOid,mergedAt,baseRefName,headRepositoryOwner"])
        .env("GH_PROMPT_DISABLED", "1").env("GH_NO_UPDATE_NOTIFIER", "1");
    if let Some(p) = crate::globalcfg::login_path() {
        c.env("PATH", p);
    }
    worktree::exec(c, GH_TIMEOUT).map(|o| o.text()).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- evaluation

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Eligible(String),
    /// Keep it. `quiet` skips are the ordinary "not old enough / not merged" case and are not audited.
    Skip { reason: String, quiet: bool },
}

fn skip(reason: impl Into<String>, quiet: bool) -> Verdict {
    Verdict::Skip { reason: reason.into(), quiet }
}

/// Is there a merged PR for this branch, by `gh`? Some PR in the list must have a `mergedAt`, a head
/// equal to the local HEAD (commits added after the merge are not the merge), the same base branch we
/// compare against, and (when origin's owner is known) a head repository owned by origin's owner.
/// Merged pull requests fetched in one call per sweep.
const GH_BATCH: usize = 1000;
const GH_BATCH_TIMEOUT: Duration = Duration::from_secs(90);

/// `gh pr list --state merged` for the repository, newest first, as one JSON array.
pub fn real_gh_merged(main: &Path) -> std::result::Result<String, String> {
    let mut c = Command::new("gh");
    c.current_dir(main)
        .args(["pr", "list", "--state", "merged", "--limit", &GH_BATCH.to_string(), "--json", "number,headRefName,headRefOid,mergedAt,baseRefName,headRepositoryOwner"])
        .env("GH_PROMPT_DISABLED", "1").env("GH_NO_UPDATE_NOTIFIER", "1");
    if let Some(p) = crate::globalcfg::login_path() {
        c.env("PATH", p);
    }
    worktree::exec(c, GH_BATCH_TIMEOUT).map(|o| o.text()).map_err(|e| e.to_string())
}

/// Merged-PR lookups for one sweep. One call lists the repository's latest merged pull requests;
/// each branch is then answered from that list when the list can decide it, and by the
/// per-branch call otherwise. A sweep used to make one `gh` call (about half a second) for every
/// clean, pushed worktree it could not prove merged offline.
///
/// The list decides a branch when it holds a matching pull request, or when it is complete: it
/// has fewer than `GH_BATCH` entries, or its oldest merge is older than the branch's head commit
/// (a pull request with that head cannot have merged before the commit existed). A list that
/// cannot decide never answers "not merged"; it falls back. Skewed commit dates can only make it
/// fall back or keep a worktree, never call one merged.
pub struct MergedPrs<'a> {
    all: &'a dyn Fn(&Path) -> std::result::Result<String, String>,
    one: &'a dyn Fn(&Path, &str) -> std::result::Result<String, String>,
    lists: std::cell::RefCell<BTreeMap<PathBuf, Option<PrList>>>,
}

struct PrList {
    prs: Vec<Value>,
    complete: bool,
    oldest_merge: Option<i64>,
}

impl<'a> MergedPrs<'a> {
    pub fn new(all: &'a dyn Fn(&Path) -> std::result::Result<String, String>, one: &'a dyn Fn(&Path, &str) -> std::result::Result<String, String>) -> Self {
        MergedPrs { all, one, lists: Default::default() }
    }

    /// Same answer as the per-branch call: a JSON array of this branch's merged pull requests
    /// (possibly only those the decision needs), or the error.
    pub fn lookup(&self, main: &Path, branch: &str) -> std::result::Result<String, String> {
        let mut lists = self.lists.borrow_mut();
        let list = lists.entry(main.to_path_buf()).or_insert_with(|| {
            let out = (self.all)(main).ok()?;
            let prs = serde_json::from_str::<Value>(&out).ok()?.as_array()?.clone();
            let oldest_merge = prs.iter().filter_map(|p| p["mergedAt"].as_str().and_then(unix_from_rfc3339)).min();
            Some(PrList { complete: prs.len() < GH_BATCH, oldest_merge, prs })
        });
        if let Some(list) = list {
            let mine: Vec<&Value> = list.prs.iter().filter(|p| p["headRefName"].as_str() == Some(branch)).collect();
            let decided = !mine.is_empty() || list.complete || list.oldest_merge.zip(head_time(main, branch)).is_some_and(|(oldest, head)| oldest < head);
            if decided {
                return Ok(Value::from(mine.into_iter().cloned().collect::<Vec<_>>()).to_string());
            }
        }
        drop(lists);
        (self.one)(main, branch)
    }
}

/// Committer time of a local branch's head, from the main worktree.
fn head_time(main: &Path, branch: &str) -> Option<i64> {
    if branch.starts_with('-') {
        return None;
    }
    git(main, &["log", "-1", "--format=%ct", &format!("refs/heads/{branch}"), "--"], crate::settings::git_quick_timeout()).ok()?.text().trim().parse().ok()
}

/// `2026-12-05T10:12:49Z` (what GitHub returns) to unix seconds. None for any other shape.
fn unix_from_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + hh * 3600 + mm * 60 + ss)
}

fn gh_says_merged(out: &str, local_head: &str, base_branch: &str, origin_owner: Option<&str>) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(out) else { return false };
    let Some(list) = v.as_array() else { return false };
    list.iter().any(|pr| {
        pr["mergedAt"].as_str().is_some_and(|s| !s.is_empty())
            && pr["headRefOid"].as_str() == Some(local_head)
            && pr["baseRefName"].as_str() == Some(base_branch)
            && origin_owner.is_none_or(|o| pr["headRepositoryOwner"]["login"].as_str().is_some_and(|l| l.eq_ignore_ascii_case(o)))
    })
}

/// `owner` of a GitHub-style origin URL (`git@github.com:owner/repo.git`, `https://github.com/owner/repo`).
fn origin_owner(repo: &Path) -> Option<String> {
    origin_owner_from(git(repo, &["remote", "get-url", "origin"], crate::settings::git_quick_timeout()).ok()?.text().trim())
}

fn origin_owner_from(url: &str) -> Option<String> {
    let rest = url.split_once("github.com").map(|(_, r)| r)?;
    let rest = rest.trim_start_matches([':', '/']);
    let owner = rest.split('/').next()?;
    (!owner.is_empty()).then(|| owner.to_string())
}

/// Why a branch is or is not considered merged.
#[derive(Debug, PartialEq)]
enum Merged {
    Yes(&'static str),
    No,
    /// `gh` could not answer (not installed, not logged in, offline): not the same as "not merged".
    GhUnavailable(String),
}

fn git_cfg(repo: &Path, key: &str) -> Option<String> {
    git(repo, &["config", "--local", "--get", key], crate::settings::git_quick_timeout()).ok().map(|o| o.text().trim().to_string()).filter(|v| !v.is_empty())
}

/// Offline proof that `head` is already in `base`: reachable ("ancestor"), or merging it changes
/// nothing (`merge-tree`: squash merges), or every commit has an equivalent patch there (`cherry`:
/// rebase merges). Any failure or doubt is `None`.
fn merged_offline(worktree: &Path, head: &str, base: &str) -> Option<&'static str> {
    if git(worktree, &["merge-base", "--is-ancestor", head, base], crate::settings::git_quick_timeout()).is_ok() {
        return Some("ancestor");
    }
    if let (Ok(m), Ok(t)) = (git(worktree, &["merge-tree", "--write-tree", base, head], crate::settings::git_quick_timeout()), git(worktree, &["rev-parse", &format!("{base}^{{tree}}")], crate::settings::git_quick_timeout())) {
        if m.text().lines().next().map(str::trim) == Some(t.text().trim()) {
            return Some("merge-tree: merging it would change nothing");
        }
    }
    if let Ok(c) = git(worktree, &["cherry", base, head], crate::settings::git_quick_timeout()) {
        let t = c.text();
        let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
        if !lines.is_empty() && lines.iter().all(|l| l.starts_with('-')) {
            return Some("cherry: every commit has an equivalent in the base");
        }
    }
    None
}

/// Is the branch proven merged? Every failure, timeout or doubt is `No` (or `GhUnavailable`).
/// Evaluation is read-only unless `record_pushed` (an applying sweep): the "was pushed" fact is
/// then remembered in the repo config (review B22: a dry run must not write git config).
#[allow(clippy::too_many_arguments)]
fn merge_proof(worktree: &Path, repo: &Path, main_dir: &Path, wt_cfg: &WorktreeCfg, fetch_ok: bool, expected_head: Option<&str>, record_pushed: bool, gh: &dyn Fn(&Path, &str) -> std::result::Result<String, String>) -> Merged {
    let Some(head) = git(worktree, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()).ok().map(|o| o.text().trim().to_string()).filter(|h| !h.is_empty()) else { return Merged::No };
    // The proof is for exactly the tip the removal was planned for.
    if expected_head.is_some_and(|h| h != head) {
        return Merged::No;
    }
    // A declared scratch worktree (a merge check) is done with once nothing but merges is on no
    // remote: the merged branches are pushed, so the tree holds no work of its own. Needs a fresh
    // fetch, like every other proof.
    if fetch_ok && worktree::path_matches(&wt_cfg.scratch, worktree) {
        if let Ok(o) = git(worktree, &["log", "--no-merges", "--format=%h", "--max-count=1", "HEAD", "--not", "--remotes", "--"], crate::settings::git_quick_timeout()) {
            if o.text().trim().is_empty() {
                return Merged::Yes("scratch: every commit of its own is a merge");
            }
        }
    }
    let branch = match git(worktree, &["symbolic-ref", "--short", "-q", "HEAD"], crate::settings::git_quick_timeout()) {
        Ok(o) => o.text().trim().to_string(),
        Err(_) => return Merged::No,
    };
    if branch.is_empty() {
        return Merged::No;
    }
    // "Was pushed" must survive GitHub deleting the branch on merge (a pruning fetch then drops
    // origin/<branch>), so it is remembered in the repo config once seen, and an upstream setting counts too.
    let (pushed_key, fork_key) = (format!("branch.{branch}.setu-pushed"), format!("branch.{branch}.setu-fork"));
    let seen_now = git(worktree, &["rev-parse", "--verify", "-q", &format!("refs/remotes/origin/{branch}")], crate::settings::git_quick_timeout()).is_ok();
    if record_pushed && seen_now && git_cfg(repo, &pushed_key).is_none() {
        let _ = git(repo, &["config", "--local", &pushed_key, "true"], crate::settings::git_quick_timeout());
    }
    let pushed = seen_now || git_cfg(repo, &pushed_key).is_some() || (git_cfg(repo, &format!("branch.{branch}.remote")).is_some() && git_cfg(repo, &format!("branch.{branch}.merge")).is_some());
    // A branch still at its fork point has nothing of its own to be "merged".
    let has_own_commits = git_cfg(repo, &fork_key).is_none_or(|fork| fork != head);
    let base = worktree::resolve_base(repo, wt_cfg, None).ok();
    if fetch_ok && pushed && has_own_commits {
        if let Some(base) = &base {
            if let Some(how) = merged_offline(worktree, &head, base) {
                return Merged::Yes(how);
            }
        }
    }
    // A merged pull request for exactly this head also proves it was pushed, whatever the refs say.
    // Without a fresh base there is no proof of anything.
    if !fetch_ok {
        return Merged::No;
    }
    let base_branch = base.as_deref().map(|b| b.strip_prefix("origin/").unwrap_or(b).to_string()).unwrap_or_default();
    // gh needs a checkout of the repo to run in; a project without a main checkout uses this one.
    let gh_dir = if main_dir.is_dir() { main_dir } else { worktree };
    match gh(gh_dir, &branch) {
        Ok(out) if gh_says_merged(&out, &head, &base_branch, origin_owner(repo).as_deref()) => Merged::Yes("pull request"),
        Ok(_) => Merged::No,
        Err(e) => Merged::GhUnavailable(e.lines().next().unwrap_or("").chars().take(120).collect()),
    }
}

fn merged_how(it: &Item, fetch_ok: bool, d: &Deps) -> Merged {
    merge_proof(&it.worktree, &it.repo, &it.main_dir, &it.wt_cfg, fetch_ok, None, !d.dry_run, d.gh)
}

/// The proof the final removal checks (see `RmCtx::merge_proof`). Without a fetch just before,
/// it fetches first: the base must be fresh. Any failure is no proof. Never writes git config.
pub fn rm_proof(cfg: &ProjectConfig, worktree: &Path, fetched: bool, expected_head: Option<&str>, gh: &dyn Fn(&Path, &str) -> std::result::Result<String, String>) -> Option<String> {
    let fetch_ok = fetched || git(worktree, &["fetch", "--all", "--prune", "--quiet"], Duration::from_secs(120)).is_ok();
    match merge_proof(worktree, &cfg.repo, &worktree::main_dir(cfg), &cfg.worktree, fetch_ok, expected_head, false, gh) {
        Merged::Yes(how) => Some(how.to_string()),
        _ => None,
    }
}

/// Decide whether `it` is eligible right now. Blocking (fetches, runs git and gh).
pub fn evaluate(it: &Item, p: &Policy, d: &Deps) -> Verdict {
    if it.pinned {
        return skip("pinned", false);
    }
    if it.run == "main" || it.worktree == it.main_dir {
        return skip("the main worktree is never removed", true);
    }
    if !it.worktree.is_dir() {
        return skip("the worktree directory is missing", false);
    }
    if let Some(st) = &it.running {
        return skip(format!("the run is {st}"), true);
    }
    let Some(age) = idle_age(&it.events, d.now) else {
        return skip("unknown idle age: Setu has no recorded start, stop or request time for this run", false);
    };
    if age < p.merged_after.min(p.idle_after) {
        return skip(format!("idle {} is below the thresholds", human_secs(age)), true);
    }
    let claim = (d.claim)(&it.key).or_else(|| it.claim.clone());
    if let Some(holder) = &claim { return skip(format!("[claim] claimed by {holder}"), false); }
    let fetched = d.fetches.borrow_mut().entry(it.repo.clone()).or_insert_with(|| git(&it.repo, &["fetch", "--all", "--prune", "--quiet"], GIT_FETCH).map(|_| ()).map_err(|e| e.to_string())).clone();
    let mut facts = worktree::collect_facts_offline(&it.worktree, FactCtx { is_main: false, claim, running: it.running.clone(), force: false, skip_procs: false });
    facts.fetch = match fetched {
        Ok(()) => worktree::Fact::Known(()),
        Err(e) => worktree::Fact::Unknown(e),
    };
    let fetch_ok = matches!(facts.fetch, worktree::Fact::Known(()));
    let mut reasons = worktree::guards(&facts);
    // The merge evidence is computed once. It may also account for commits that look unpushed
    // because the remote branch was deleted after a squash or rebase merge (review B8); nothing
    // else may, and unknown (`Unknown`) unpushed facts never are accounted for.
    let mut merged = None;
    let unpushed_known = matches!(&facts.unpushed, worktree::Fact::Known(v) if !v.is_empty());
    if age >= p.merged_after && (reasons.is_empty() || (unpushed_known && reasons.iter().all(|r| r.code == "unpushed"))) {
        let m = merged_how(it, fetch_ok, d);
        if matches!(m, Merged::Yes(_)) {
            reasons.retain(|r| r.code != "unpushed");
        }
        merged = Some(m);
    }
    if !reasons.is_empty() {
        let list: Vec<String> = reasons.iter().map(|r| format!("[{}] {}", r.code, r.message)).collect();
        return skip(list.join("; "), false);
    }
    let mut gh_down = None;
    if let Some(m) = merged {
        match m {
            Merged::Yes(how) => return Verdict::Eligible(format!("merged ({how}), idle {}", human_secs(age))),
            Merged::GhUnavailable(e) => gh_down = Some(e),
            Merged::No => {}
        }
    }
    if age >= p.idle_after {
        return Verdict::Eligible(format!("idle {}", human_secs(age)));
    }
    match gh_down {
        // Shown once per change (not quiet): users see why a merged branch is not being cleaned.
        Some(e) => skip(format!("could not check for a merged pull request: gh unavailable ({e}); idle {} is below idle_after", human_secs(age)), false),
        None => skip(format!("not proven merged and idle {} is below idle_after", human_secs(age)), true),
    }
}

// ---------------------------------------------------------------- the sweep

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub run: String,
    /// candidate-added, candidate-kept, candidate-cleared, would-remove, removed, remove-failed, skipped
    pub action: String,
    pub reason: String,
}

fn dec(run: &str, action: &'static str, reason: impl Into<String>) -> Decision {
    Decision { run: run.to_string(), action: action.into(), reason: reason.into() }
}

/// Maximum runs visited by an automatic/manual sweep, independent of fleet size.
/// An hourly sweep has to keep pace with the fleet: at 32 runs and 60 s a 550-run fleet took
/// over 17 hours per pass, and a candidate needs two visits (eligible, then past grace), so
/// removal fell behind agents creating 100+ worktrees a day. The budget covers removals too
/// (each takes about a minute on a busy disk) and stays under the hourly interval, so sweeps
/// never queue; the cursor still resumes a pass the budget cut short.
pub const SWEEP_ITEMS: usize = 1000;
pub const SWEEP_BUDGET: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Serialize)]
pub struct SweepReport {
    pub decisions: Vec<Decision>,
    pub scanned: usize,
    pub remaining: usize,
    pub capped: bool,
    pub interrupted: bool,
    pub cursor: Option<String>,
}

#[cfg(test)]
fn sweep(items: &[Item], p: &Policy, st: &mut AutoState, d: &Deps) -> Vec<Decision> {
    sweep_batch(items, p, st, d, SWEEP_ITEMS).decisions
}

/// Visit a bounded portion of the fleet in key order. Unvisited candidates retain their grace
/// timestamp, but eligibility and the removal guards are always proved again before removal.
pub fn sweep_batch(items: &[Item], p: &Policy, st: &mut AutoState, d: &Deps, max_items: usize) -> SweepReport {
    let mut out = Vec::new();
    let audit = |op: &str, run: &str, extra: Value| {
        if !d.dry_run {
            (d.audit)(op, run, extra);
        }
    };
    if st.removals.day != d.day {
        st.removals = Removals { day: d.day.clone(), count: 0 };
    }
    let present: BTreeSet<&str> = items.iter().map(|i| i.key.as_str()).collect();
    let gone: Vec<String> = st.candidates.keys().filter(|k| !present.contains(k.as_str())).cloned().collect();
    for k in gone {
        st.candidates.remove(&k);
        st.skips.remove(&k);
        audit("autoremove-cleared", &k, json!({ "reason": "no longer a registered run" }));
        out.push(dec(&k, "candidate-cleared", "no longer a registered run"));
    }
    let mut ordered: Vec<&Item> = items.iter().collect();
    ordered.sort_by(|a, b| a.key.cmp(&b.key));
    let mut todo: Vec<&Item> = ordered.iter().copied().filter(|it| st.cursor.as_ref().is_none_or(|c| it.key > *c)).collect();
    if todo.is_empty() { todo = ordered; }
    let total = todo.len();
    let mut scanned = 0;
    let mut interrupted = false;
    let mut save_failed = false;
    // A dry run removes nothing, so it counts its own would-removes against the cap.
    let mut would = 0u32;
    for it in todo {
        if st.removals.count + would >= p.daily_cap || scanned >= max_items || save_failed { break; }
        if crate::evaluation::stopped() { interrupted = true; break; }
        let verdict = evaluate(it, p, d);
        scanned += 1;
        st.cursor = Some(it.key.clone());
        if crate::evaluation::stopped() {
            // Rotate past a slow item rather than starving the rest of the fleet. Its old
            // candidacy is preserved; a later pass must freshly evaluate it before acting.
            interrupted = true;
            out.push(dec(&it.key, "deferred", "evaluation cancelled or budget exhausted; kept for a later pass"));
            break;
        }
        match verdict {
            Verdict::Eligible(reason) => {
                st.skips.remove(&it.key);
                let Some(c) = st.candidates.get(&it.key).cloned() else {
                    st.candidates.insert(it.key.clone(), Candidate { since: d.now, reason: reason.clone() });
                    audit("autoremove-candidate", &it.key, json!({ "reason": reason, "removes_after": d.now + p.grace }));
                    out.push(dec(&it.key, "candidate-added", format!("{reason}; removal after {}", human_secs(p.grace))));
                    continue;
                };
                let waited = d.now.saturating_sub(c.since);
                if waited < p.grace {
                    out.push(dec(&it.key, "candidate-kept", format!("{reason}; {} of grace left", human_secs(p.grace - waited))));
                } else if st.removals.count + would >= p.daily_cap {
                    out.push(dec(&it.key, "skipped", format!("daily cap of {} removals reached; kept as a candidate", p.daily_cap)));
                } else if d.dry_run {
                    would += 1;
                    out.push(dec(&it.key, "would-remove", reason));
                } else if save_failed {
                    out.push(dec(&it.key, "skipped", "could not save auto-remove state; removing nothing more this sweep"));
                } else {
                    if crate::evaluation::stopped() { interrupted = true; break; }
                    st.candidates.remove(&it.key);
                    match (d.remove)(it) {
                        Ok(()) => {
                            st.removals.count += 1;
                            audit("autoremove-removed", &it.key, json!({ "reason": reason, "candidate_since": c.since }));
                            out.push(dec(&it.key, "removed", reason));
                            if (d.save)(st).is_err() {
                                save_failed = true;
                            }
                        }
                        Err(e) => {
                            audit("autoremove-failed", &it.key, json!({ "reason": reason, "error": format!("{e:#}") }));
                            out.push(dec(&it.key, "remove-failed", format!("{e:#}")));
                        }
                    }
                }
            }
            Verdict::Skip { reason, quiet } => {
                if st.candidates.remove(&it.key).is_some() {
                    audit("autoremove-cleared", &it.key, json!({ "reason": reason }));
                    out.push(dec(&it.key, "candidate-cleared", reason));
                } else if !quiet && st.skips.get(&it.key) != Some(&reason) {
                    st.skips.insert(it.key.clone(), reason.clone());
                    audit("autoremove-skipped", &it.key, json!({ "reason": reason }));
                    out.push(dec(&it.key, "skipped", reason));
                }
            }
        }
    }
    let remaining = total - scanned;
    if remaining == 0 { st.cursor = None; }
    let capped = st.removals.count + would >= p.daily_cap;
    if capped && st.capped_day.as_deref() != Some(d.day.as_str()) {
        // Once a day. Until the counter resets, sweeps evaluate nothing, so this is the only
        // record of why candidates past their grace are still there.
        let past_grace = st.candidates.values().filter(|c| d.now.saturating_sub(c.since) >= p.grace).count();
        audit("autoremove-capped", "", json!({ "daily_cap": p.daily_cap, "removed_today": st.removals.count, "candidates_past_grace": past_grace, "cursor": st.cursor }));
        if !d.dry_run {
            st.capped_day = Some(d.day.clone());
        }
    }
    SweepReport { decisions: out, scanned, remaining, capped, interrupted, cursor: st.cursor.clone() }
}

// ---------------------------------------------------------------- archive pruning

/// `20261111T120000Z` to unix seconds. None for anything that is not exactly that shape.
fn parse_compact_ts(ts: &str) -> Option<u64> {
    let b = ts.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' || !b.iter().enumerate().all(|(i, c)| i == 8 || i == 15 || c.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| ts[r].parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(4..6)?, n(6..8)?, n(9..11)?, n(11..13)?, n(13..15)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// Delete `<root>/<project>/<run>/<ts>.tar` regular files whose name-encoded timestamp is older
/// than `cleanup.archive_keep`, then, while the rest together pass `cleanup.archive_total_max`
/// (when set), the oldest of them. Touches nothing else: other names, symlinks, deeper paths and
/// unparseable timestamps are left alone. Empty run and project directories are tidied with
/// `remove_dir` (which refuses non-empty ones). Returns the deleted files.
pub fn prune_archives(root: &Path, now: u64) -> Vec<PathBuf> {
    prune_archives_with(root, now, crate::settings::archive_keep_secs(), crate::settings::archive_total_max())
}

/// `prune_archives` with the age limit and size limit (0: none) spelled out.
pub fn prune_archives_with(root: &Path, now: u64, keep_secs: u64, total_max: u64) -> Vec<PathBuf> {
    let mut gone = Vec::new();
    // (timestamp, size, path) of each archive that survives the age limit.
    let mut kept: Vec<(u64, u64, PathBuf)> = Vec::new();
    let subdirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    for project in subdirs(root) {
        for run in subdirs(&project) {
            let Ok(rd) = std::fs::read_dir(&run) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                let Some(ts) = name.strip_suffix(".tar") else { continue };
                let Some(at) = parse_compact_ts(ts) else { continue };
                if !e.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                if now.saturating_sub(at) <= keep_secs {
                    kept.push((at, e.metadata().map(|m| m.len()).unwrap_or(0), path));
                    continue;
                }
                if std::fs::remove_file(&path).is_ok() {
                    gone.push(path);
                }
            }
        }
    }
    if total_max > 0 {
        let mut total: u64 = kept.iter().map(|k| k.1).sum();
        kept.sort();
        for (_, size, path) in kept {
            if total <= total_max {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
                gone.push(path);
            }
        }
    }
    for project in subdirs(root) {
        for run in subdirs(&project) {
            let _ = std::fs::remove_dir(&run);
        }
        let _ = std::fs::remove_dir(&project);
    }
    gone
}

// ---------------------------------------------------------------- approved removal

const PLAN_META_KEY: &str = "autoremove_plan";
const LAST_APPLY_KEY: &str = "autoremove_last_apply";

/// One worktree a plan proposes to remove, pinned to what was evaluated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub run: String,
    /// The HEAD the evaluation saw; a different HEAD at apply time keeps the worktree.
    pub head: String,
    /// Latest recorded start, stop or request time; any newer use keeps the worktree.
    pub last_event: u64,
    pub reason: String,
}

/// What `setu autoremove --plan` proposes and `setu autoremove --apply <id>` removes. Approval
/// replaces the grace period and the daily cap: the user read this exact list and named its id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub created: u64,
    pub entries: Vec<PlanEntry>,
}

pub fn load_plan(db: &Db) -> Result<Option<Plan>> {
    db.with(|c| {
        let rows = c.query("SELECT value FROM meta WHERE key = ?1", params![PLAN_META_KEY], |r| Ok(r.get::<String>(0)?))?;
        Ok(rows.first().and_then(|v| serde_json::from_str(v).ok()))
    })
}

/// Replace the stored plan (`None` deletes it). Kept in `meta`, so no schema change.
pub fn save_plan(db: &Db, plan: Option<&Plan>) -> Result<()> {
    let value = plan.map(serde_json::to_string).transpose()?;
    db.tx(|tx| {
        tx.execute("DELETE FROM meta WHERE key = ?1", params![PLAN_META_KEY])?;
        if let Some(v) = value {
            tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", params![PLAN_META_KEY, v])?;
        }
        Ok(())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApplyState {
    Running,
    Completed,
    Cancelled,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ApplySpace {
    pub state_volume_free: u64,
    pub archive_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ApplyProgress {
    pub plan: String,
    pub total: usize,
    pub state: ApplyState,
    pub decisions: Vec<Decision>,
    pub before: ApplySpace,
    pub after: Option<ApplySpace>,
}

fn apply_key(id: &str) -> String { format!("autoremove_apply:{id}") }

pub fn load_apply(db: &Db, id: Option<&str>) -> Result<Option<ApplyProgress>> {
    db.with(|c| {
        let latest;
        let id = match id {
            Some(id) => id,
            None => {
                latest = c.query_opt("SELECT value FROM meta WHERE key = ?1", params![LAST_APPLY_KEY], |r| Ok(r.get::<String>(0)?))?;
                let Some(id) = latest.as_deref() else { return Ok(None); };
                id
            }
        };
        let row = c.query_opt("SELECT value FROM meta WHERE key = ?1", params![apply_key(id)], |r| Ok(r.get::<String>(0)?))?;
        Ok(row.as_deref().map(serde_json::from_str).transpose()?)
    })
}

/// Consuming the approval and creating its progress record are one transaction.
pub fn begin_apply(db: &Db, progress: &ApplyProgress) -> Result<()> {
    let value = serde_json::to_string(progress)?;
    db.tx(|tx| {
        tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", params![apply_key(&progress.plan), value])?;
        tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![LAST_APPLY_KEY, progress.plan.as_str()])?;
        tx.execute("DELETE FROM meta WHERE key = ?1", params![PLAN_META_KEY])?;
        Ok(())
    })
}

pub fn save_apply(db: &Db, progress: &ApplyProgress) -> Result<()> {
    let value = serde_json::to_string(progress)?;
    db.with(|c| {
        c.execute("UPDATE meta SET value = ?2 WHERE key = ?1", params![apply_key(&progress.plan), value])?;
        Ok(())
    })
}

/// Short id the user types back. Derived from the time and the exact entries.
fn plan_id(now: u64, entries: &[PlanEntry]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    now.hash(&mut h);
    for e in entries {
        (&e.run, &e.head, e.last_event).hash(&mut h);
    }
    format!("{:06x}", h.finish() & 0xff_ffff)
}

fn head_of(wt: &Path) -> Option<String> {
    git(wt, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()).ok().map(|o| o.text().trim().to_string()).filter(|h| !h.is_empty())
}

/// Evaluate every item with the normal policy but no grace period, and propose the eligible ones.
/// Read-only: `d.dry_run` must be true (no removals, no audit, no git config writes).
pub fn make_plan(items: &[Item], p: &Policy, d: &Deps) -> (Plan, Vec<Decision>) {
    debug_assert!(d.dry_run, "a plan never writes");
    let mut entries = Vec::new();
    let mut out = Vec::new();
    for it in items {
        if crate::evaluation::stopped() { break; }
        match evaluate(it, p, d) {
            Verdict::Eligible(reason) => match (head_of(&it.worktree), it.events.last()) {
                (Some(head), Some(last_event)) => {
                    out.push(dec(&it.key, "planned", reason.clone()));
                    entries.push(PlanEntry { run: it.key.clone(), head, last_event, reason });
                }
                _ => out.push(dec(&it.key, "kept", "could not read its HEAD or last use")),
            },
            Verdict::Skip { reason, quiet } => {
                if !quiet {
                    out.push(dec(&it.key, "kept", reason));
                }
            }
        }
    }
    (Plan { id: plan_id(d.now, &entries), created: d.now, entries }, out)
}

/// Remove exactly the plan's entries that are still eligible, unused since the plan and at the
/// planned HEAD. Everything else is kept and reported. Each removal goes through `d.remove`
/// (`worktree::rm`, which re-proves its guards). Ignores `enabled`, the grace period and the cap.
pub fn apply_plan(
    plan: &Plan, items: &[Item], p: &Policy, d: &Deps,
    cancelled: impl Fn() -> bool, mut progress: impl FnMut(Decision) -> Result<()>,
) -> Result<()> {
    for e in &plan.entries {
        if cancelled() || crate::evaluation::stopped() { break; }
        let Some(it) = items.iter().find(|i| i.key == e.run) else {
            progress(dec(&e.run, "kept", "no longer a registered run"))?;
            continue;
        };
        if it.events.last() != Some(e.last_event) {
            progress(dec(&e.run, "kept", "used since the plan was made"))?;
            continue;
        }
        match evaluate(it, p, d) {
            Verdict::Skip { reason, .. } => progress(dec(&e.run, "kept", reason))?,
            Verdict::Eligible(reason) => {
                if head_of(&it.worktree).as_deref() != Some(e.head.as_str()) {
                    progress(dec(&e.run, "kept", "its HEAD moved since the plan was made"))?;
                    continue;
                }
                if cancelled() || crate::evaluation::stopped() { break; }
                match (d.remove)(it) {
                    Ok(()) => {
                        (d.audit)("autoremove-approved-removed", &e.run, json!({ "reason": reason, "plan": plan.id }));
                        progress(dec(&e.run, "removed", reason))?;
                    }
                    Err(err) => {
                        (d.audit)("autoremove-approved-failed", &e.run, json!({ "reason": reason, "plan": plan.id, "error": format!("{err:#}") }));
                        progress(dec(&e.run, "remove-failed", format!("{err:#}")))?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Git worktrees of a project's repo that Setu has no run for (made with raw `git worktree add` or
/// by another tool). Setu never removes these; `setu adopt <path>` brings one under management.
pub fn unmanaged(cfgs: &[ProjectConfig], registered: &BTreeSet<PathBuf>) -> Vec<(String, PathBuf)> {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let known: BTreeSet<PathBuf> = registered.iter().map(|p| canon(p)).collect();
    let mut out = Vec::new();
    for cfg in cfgs {
        let Ok(o) = git(&cfg.repo, &["worktree", "list", "--porcelain"], crate::settings::git_quick_timeout()) else { continue };
        for block in o.text().split("\n\n") {
            let mut lines = block.lines();
            let Some(path) = lines.next().and_then(|l| l.strip_prefix("worktree ")) else { continue };
            if block.lines().any(|l| l == "bare") {
                continue;
            }
            let path = PathBuf::from(path);
            if !known.contains(&canon(&path)) && canon(&path) != canon(&worktree::main_dir(cfg)) {
                out.push((cfg.project.clone(), path));
            }
        }
    }
    out
}

/// Write each project's `[worktree] exclude` paths into its repo's `info/exclude`. Idempotent and
/// append-only; it applies the user's declared config, so evaluations see tool caches as ignored.
pub fn sync_excludes(cfgs: &[ProjectConfig]) {
    for cfg in cfgs {
        if let Err(e) = worktree::ensure_excludes(&cfg.repo, &cfg.worktree.exclude) {
            eprintln!("setu: {}: could not apply [worktree] exclude: {e:#}", cfg.project);
        }
    }
}

// ---------------------------------------------------------------- visibility

/// `{candidate_since, removes_after, reason}` for `ls`, or null. Only while auto-removal is on.
pub fn removal_json(st: &AutoState, key: &str, cfg: &AutoRemoveCfg, pinned: bool) -> Value {
    if !cfg.enabled || pinned {
        return Value::Null;
    }
    let (Some(c), Ok(p)) = (st.candidates.get(key), Policy::from_cfg(cfg)) else { return Value::Null };
    json!({ "candidate_since": c.since, "removes_after": c.since + p.grace, "reason": c.reason })
}

/// All current candidates (read-only; no fetch, no evaluation).
pub fn candidates_json(st: &AutoState, cfg: &AutoRemoveCfg) -> Result<Value> {
    let p = Policy::from_cfg(cfg)?;
    let list: Vec<Value> = st.candidates.iter().map(|(k, c)| json!({ "run": k, "candidate_since": c.since, "removes_after": c.since + p.grace, "reason": c.reason })).collect();
    Ok(json!({ "enabled": cfg.enabled, "candidates": list, "daily_cap": p.daily_cap, "removed_today": st.removals.count, "day": st.removals.day }))
}

/// Refuse nonsense up front.
pub fn check_cfg(cfg: &AutoRemoveCfg) -> Result<Policy> {
    let p = Policy::from_cfg(cfg)?;
    if p.daily_cap == 0 {
        bail!("[auto_remove] daily_cap is 0, so nothing could ever be removed");
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::tests::{fx, g, new_wt, Fx};
    use crate::worktree::{NewOutcome, RmCtx, RmHost};
    use std::cell::RefCell;
    use std::fs;
    use std::sync::Mutex;

    const T0: u64 = 1_800_000_000;
    const DAY: u64 = 86_400;

    fn policy() -> Policy {
        Policy { merged_after: DAY, idle_after: 14 * DAY, grace: 3600, daily_cap: 5 }
    }

    struct NoopHost;
    impl RmHost for NoopHost {
        fn stop(&self) -> Result<()> {
            Ok(())
        }
        fn claim_holder(&self) -> Option<String> {
            None
        }
        fn running(&self) -> Option<String> {
            None
        }
        fn drop_state(&self) -> Result<()> {
            Ok(())
        }
        fn release_lease(&self) -> Result<()> {
            Ok(())
        }
    }

    fn item(f: &Fx, o: &NewOutcome, stopped_ago: Option<u64>) -> Item {
        Item {
            key: format!("app/{}", o.run),
            run: o.run.clone(),
            worktree: o.path.clone(),
            repo: f.repo.clone(),
            main_dir: worktree::main_dir(&f.cfg),
            wt_cfg: f.cfg.worktree.clone(),
            pinned: false,
            events: Events { started: None, stopped: stopped_ago.map(|a| T0 - a), request: None },
            claim: None,
            running: None,
        }
    }

    /// Run one sweep with a fake clock; returns decisions and the audit lines.
    #[expect(clippy::too_many_arguments, reason = "a test driver: each argument is one knob a test turns")]
    fn run(f: &Fx, items: &[Item], p: &Policy, st: &mut AutoState, now: u64, day: &str, gh: &dyn Fn(&Path, &str) -> std::result::Result<String, String>, dry: bool) -> (Vec<Decision>, Vec<(String, String)>) {
        let log = RefCell::new(Vec::new());
        let audit = |op: &str, run: &str, _x: Value| log.borrow_mut().push((op.to_string(), run.to_string()));
        let declared = f.cfg.disk_items.clone();
        let proof = |wt: &Path, fetched: bool, head: Option<&str>| rm_proof(&f.cfg, wt, fetched, head, gh);
        let remove = |it: &Item| -> Result<()> {
            worktree::rm(&RmCtx { project: "app", run: &it.run, worktree: &it.worktree, repo: &f.repo, declared: &declared, archive_root: &f.archives, db: &f.ops, force: false, host: &NoopHost, archive_cap: None, merge_proof: Some(&proof) }).map(|_| ())
        };
        let save = |_: &AutoState| -> Result<()> { Ok(()) };
        let d = Deps { now, claim: &|_| None, day: day.into(), gh, audit: &audit, remove: &remove, save: &save, dry_run: dry, fetches: Default::default() };
        let out = sweep(items, p, st, &d);
        (out, log.into_inner())
    }

    fn no_gh(_: &Path, _: &str) -> std::result::Result<String, String> {
        Err("gh is not installed".into())
    }

    /// Commit + push a branch commit from its worktree; returns the commit sha.
    fn push_commit(o: &NewOutcome, file: &str) -> String {
        fs::write(o.path.join(file), "x\n").unwrap();
        g(&o.path, &["add", file]);
        g(&o.path, &["commit", "-q", "-m", file]);
        g(&o.path, &["push", "-q", "origin", &format!("HEAD:refs/heads/{}", o.branch)]);
        g(&o.path, &["rev-parse", "HEAD"])
    }

    /// Fast-forward origin's main to `sha` (a plain merge of the pushed branch).
    fn merge_into_origin_main(f: &Fx, sha: &str) {
        g(&f.origin, &["update-ref", "refs/heads/main", sha]);
    }

    /// Put a different commit on origin's main (what a squash merge looks like to the branch).
    fn squash_into_origin_main(f: &Fx) {
        let other = f.root.join("other");
        g(&f.root, &["clone", "-q", "origin.git", "other"]);
        fs::write(other.join("squashed.txt"), "s\n").unwrap();
        g(&other, &["add", "."]);
        g(&other, &["commit", "-q", "-m", "squash"]);
        g(&other, &["push", "-q", "origin", "HEAD:main"]);
    }

    fn merged_json(head: &str) -> String {
        json!([{ "number": 7, "mergedAt": "2026-11-01T00:00:00Z", "headRefOid": head, "baseRefName": "main", "headRepositoryOwner": { "login": "someone" } }]).to_string()
    }

    /// Land `files` on origin's main as new commits (what a squash or rebase merge looks like to the branch).
    fn land_on_origin_main(f: &Fx, steps: &[&dyn Fn(&Path)]) {
        let other = f.root.join("other-land");
        let _ = fs::remove_dir_all(&other);
        g(&f.root, &["clone", "-q", "origin.git", "other-land"]);
        for s in steps {
            s(&other);
        }
        g(&other, &["push", "-q", "origin", "HEAD:main"]);
    }

    // ---- D1

    #[test]
    fn unknown_age_is_never_eligible_and_never_zero() {
        assert_eq!(idle_age(&Events::default(), u64::MAX), None);
        assert_eq!(idle_age(&Events { started: Some(100), stopped: None, request: Some(300) }, 1000), Some(700));
        let f = fx("d1");
        let o = new_wt(&f, "feat/d1");
        let sha = push_commit(&o, "a.txt");
        merge_into_origin_main(&f, &sha);
        let it = item(&f, &o, None); // no recorded event at all
        // Even with absurd thresholds of zero, and a merged branch, it is kept.
        let p = Policy { merged_after: 0, idle_after: 0, grace: 0, daily_cap: 5 };
        let mut st = AutoState::default();
        for now in [0, T0, u64::MAX / 2] {
            let (dec, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, now, "d", &no_gh, false);
            assert!(st.candidates.is_empty(), "{dec:?}");
            assert!(it.worktree.is_dir());
            assert!(dec.iter().all(|d| d.action == "skipped" && d.reason.contains("unknown idle age")), "{dec:?}");
        }
    }

    #[test]
    fn a_worktree_setu_never_ran_is_never_considered() {
        let f = fx("neverran");
        let o = new_wt(&f, "feat/never");
        assert!(o.path.is_dir());
        // No run record for it: the sweep's inputs simply do not include it.
        let items = items_from(std::slice::from_ref(&f.cfg), &BTreeMap::new(), |_| None);
        assert!(items.is_empty());
        let mut st = AutoState::default();
        let (dec, audit) = run(&f, &items, &policy(), &mut st, T0 + 400 * DAY, "d", &no_gh, false);
        assert!(dec.is_empty() && audit.is_empty() && st.candidates.is_empty());
        assert!(o.path.is_dir());
    }

    // ---- merged detection

    #[test]
    fn merged_branch_detected_by_ancestry() {
        let f = fx("anc");
        let o = new_wt(&f, "feat/anc");
        let sha = push_commit(&o, "a.txt");
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        // Not merged yet: ancestor false, gh unavailable, idle below idle_after.
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty(), "{dec:?}");
        merge_into_origin_main(&f, &sha);
        let (dec, audit) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(dec[0].reason.contains("merged (ancestor)") && dec[0].reason.contains("idle 2d"), "{dec:?}");
        assert_eq!(audit, vec![("autoremove-candidate".to_string(), it.key.clone())]);
    }

    #[test]
    fn fresh_unpushed_branch_is_not_merged() {
        // A new worktree with no commits of its own is an ancestor of base, but was never
        // pushed: it must wait for the idle rule, not the short merged rule.
        let f = fx("fresh");
        let o = new_wt(&f, "feat/fresh");
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty(), "{dec:?}");
        assert!(dec.iter().all(|d| !d.reason.contains("merged (")), "{dec:?}");
    }

    #[test]
    fn a_pushed_branch_still_at_its_fork_point_is_not_merged() {
        // prior art 1: ancestry of base alone also matches a branch with no commit of its own
        let f = fx("forkpoint");
        let o = new_wt(&f, "feat/fp");
        g(&o.path, &["push", "-q", "origin", &format!("HEAD:refs/heads/{}", o.branch)]);
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty(), "{dec:?}");
        assert!(dec.iter().all(|d| !d.reason.contains("merged (")), "{dec:?}");
    }

    #[test]
    fn the_pushed_bit_survives_github_deleting_the_branch_on_merge() {
        // prior art 1: a pruning fetch removes origin/<branch>; the remembered bit still proves it was pushed
        let f = fx("pushedbit");
        let o = new_wt(&f, "feat/pb");
        let sha = push_commit(&o, "a.txt");
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty(), "not merged yet");
        merge_into_origin_main(&f, &sha);
        g(&f.origin, &["update-ref", "-d", &format!("refs/heads/{}", o.branch)]);
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(dec[0].reason.contains("merged (ancestor)"), "{dec:?}");
    }

    #[test]
    fn a_squash_merge_with_the_same_content_is_found_offline_by_merge_tree() {
        // prior art 2
        let f = fx("mergetree");
        let o = new_wt(&f, "feat/mt");
        push_commit(&o, "a.txt");
        let put = |d: &Path| {
            fs::write(d.join("a.txt"), "x\n").unwrap();
            g(d, &["add", "."]);
            g(d, &["commit", "-q", "-m", "squash of feat/mt"]);
        };
        land_on_origin_main(&f, &[&put]);
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(dec[0].reason.contains("merge-tree"), "{dec:?}");
    }

    #[test]
    fn a_rebase_merge_is_found_offline_by_patch_equivalence() {
        // prior art 2: base later edited the same file, so merge-tree cannot prove it; `git cherry` can
        let f = fx("cherry");
        let o = new_wt(&f, "feat/ch");
        let sha = push_commit(&o, "a.txt");
        let other = |d: &Path| {
            fs::write(d.join("other.txt"), "o\n").unwrap();
            g(d, &["add", "."]);
            g(d, &["commit", "-q", "-m", "someone else landed first"]);
        };
        let pick = |d: &Path| {
            g(d, &["cherry-pick", &sha]);
        };
        let edit = |d: &Path| {
            fs::write(d.join("a.txt"), "changed later\n").unwrap();
            g(d, &["commit", "-q", "-am", "later edit"]);
        };
        let fetch = |d: &Path| {
            g(d, &["fetch", "-q", "origin", &format!("refs/heads/{}", "feat/ch")]);
        };
        land_on_origin_main(&f, &[&fetch, &other, &pick, &edit]);
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(dec[0].reason.contains("cherry"), "{dec:?}");
    }

    #[test]
    fn gh_must_agree_on_head_base_and_owner() {
        let pr = |head: &str, base: &str, owner: &str| json!([{ "mergedAt": "2026-11-01T00:00:00Z", "headRefOid": head, "baseRefName": base, "headRepositoryOwner": { "login": owner } }]).to_string();
        assert!(gh_says_merged(&pr("h1", "main", "acme"), "h1", "main", Some("Acme")));
        assert!(!gh_says_merged(&pr("h1", "release", "acme"), "h1", "main", Some("acme")), "merged into a different base");
        assert!(!gh_says_merged(&pr("h1", "main", "forker"), "h1", "main", Some("acme")), "a PR from someone else's fork");
        assert!(!gh_says_merged(&pr("h2", "main", "acme"), "h1", "main", Some("acme")), "head moved after the merge");
        assert!(!gh_says_merged("[]", "h1", "main", None));
        assert!(!gh_says_merged(&json!([{ "mergedAt": "", "headRefOid": "h1", "baseRefName": "main" }]).to_string(), "h1", "main", None));
        assert_eq!(origin_owner_from("git@github.com:acme/app.git"), Some("acme".to_string()));
        assert_eq!(origin_owner_from("https://github.com/acme/app"), Some("acme".to_string()));
        assert_eq!(origin_owner_from("/tmp/local/origin.git"), None);
    }

    #[test]
    fn squash_merge_detected_only_through_gh_and_only_for_the_same_head() {
        let f = fx("squash");
        let o = new_wt(&f, "feat/sq");
        let sha = push_commit(&o, "a.txt");
        squash_into_origin_main(&f);
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        // gh unavailable: not merged.
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty());
        // gh says merged, but for a different head (the branch moved after the merge): not merged.
        let stale = |_: &Path, _: &str| Ok(merged_json("deadbeef"));
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &stale, false);
        assert!(st.candidates.is_empty());
        // Open or unmerged PR: not merged.
        let open = |_: &Path, _: &str| Ok("[]".to_string());
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &open, false);
        assert!(st.candidates.is_empty());
        // Garbage output: not merged.
        let junk = |_: &Path, _: &str| Ok("not json".to_string());
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &junk, false);
        assert!(st.candidates.is_empty());
        // gh runs in the main worktree with the branch name.
        let seen = Mutex::new(None);
        let good = |dir: &Path, b: &str| {
            *seen.lock().unwrap() = Some((dir.to_path_buf(), b.to_string()));
            Ok(merged_json(&sha))
        };
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &good, false);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(dec[0].reason.contains("merged (pull request)"));
        assert_eq!(seen.lock().unwrap().clone().unwrap(), (worktree::main_dir(&f.cfg), "feat/sq".to_string()));
        // A project with no main checkout: gh runs in the worktree itself instead of failing to
        // start in a folder that does not exist.
        let main = worktree::main_dir(&f.cfg);
        let away = main.with_extension("away");
        std::fs::rename(&main, &away).unwrap();
        *seen.lock().unwrap() = None;
        let mut fresh = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut fresh, T0, "d", &good, false);
        std::fs::rename(&away, &main).unwrap();
        assert_eq!(seen.lock().unwrap().clone().map(|s| s.0), Some(it.worktree.clone()), "{dec:?}");
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
    }

    #[test]
    fn gh_failure_counts_as_not_merged() {
        let f = fx("ghfail");
        let o = new_wt(&f, "feat/gf");
        push_commit(&o, "a.txt");
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let boom = |_: &Path, _: &str| Err("exit 1: gh auth login required".to_string());
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &boom, false);
        // prior art 3: "gh could not answer" is its own reason, shown once, not silence
        assert!(st.candidates.is_empty(), "{dec:?}");
        assert_eq!(dec.len(), 1, "{dec:?}");
        assert!(dec[0].action == "skipped" && dec[0].reason.contains("gh unavailable") && dec[0].reason.contains("auth login"), "{dec:?}");
        let (again, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &boom, false);
        assert!(again.is_empty(), "the same reason is not repeated: {again:?}");
        // an answer of "no merged PR" is a quiet no, not an outage
        let none = |_: &Path, _: &str| Ok("[]".to_string());
        let mut st2 = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st2, T0, "d", &none, false);
        assert!(dec.is_empty(), "{dec:?}");
    }

    #[test]
    fn fetch_failure_means_skip_even_when_gh_says_merged() {
        let f = fx("fetchfail");
        let o = new_wt(&f, "feat/ff");
        let sha = push_commit(&o, "a.txt");
        merge_into_origin_main(&f, &sha);
        let it = item(&f, &o, Some(2 * DAY));
        // The remote disappears: every fetch fails.
        fs::rename(&f.origin, f.root.join("origin-gone.git")).unwrap();
        let mut st = AutoState::default();
        let ok = |_: &Path, _: &str| Ok(merged_json(&sha));
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &ok, false);
        assert!(st.candidates.is_empty(), "{dec:?}");
        assert_eq!(dec[0].action, "skipped");
        assert!(dec[0].reason.contains("[fetch]"), "{dec:?}");
    }

    // ---- idle threshold

    #[test]
    fn idle_threshold_makes_an_unmerged_branch_eligible() {
        let f = fx("idle");
        let o = new_wt(&f, "feat/idle");
        push_commit(&o, "a.txt");
        let mut st = AutoState::default();
        let it = item(&f, &o, Some(14 * DAY - 1));
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty());
        let it = item(&f, &o, Some(14 * DAY));
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(dec[0].action, "candidate-added");
        assert!(dec[0].reason.starts_with("idle 14d"), "{dec:?}");
    }

    #[test]
    fn newest_event_wins() {
        let ev = Events { started: Some(10), stopped: Some(500), request: Some(200) };
        assert_eq!(idle_age(&ev, 600), Some(100));
        // A request after the stop still counts as activity.
        let ev = Events { started: Some(10), stopped: Some(500), request: Some(550) };
        assert_eq!(idle_age(&ev, 600), Some(50));
    }

    // ---- two phases

    #[test]
    fn candidate_first_then_removed_only_after_grace_with_archive() {
        let f = fx("grace");
        let o = new_wt(&f, "feat/gr");
        let sha = push_commit(&o, "a.txt");
        merge_into_origin_main(&f, &sha);
        fs::write(o.path.join(".env.local"), "SECRET=1\n").unwrap(); // ignored, irreplaceable
        let it = item(&f, &o, Some(2 * DAY));
        let p = policy();
        let mut st = AutoState::default();
        let (d1, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0, "d", &no_gh, false);
        assert_eq!(d1[0].action, "candidate-added");
        assert!(o.path.is_dir());
        // Just before grace ends: kept, nothing removed.
        let (d2, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + p.grace - 1, "d", &no_gh, false);
        assert_eq!(d2[0].action, "candidate-kept", "{d2:?}");
        assert!(o.path.is_dir());
        // Dry run at the deadline: reports, removes nothing, leaves state and audit alone.
        let before = st.clone();
        let (dd, au) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + p.grace, "d", &no_gh, true);
        assert_eq!(dd[0].action, "would-remove");
        assert!(o.path.is_dir() && au.is_empty());
        assert_eq!(st, before);
        // At the deadline: removed through worktree::rm, archive written.
        let (d3, audit) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + p.grace, "d", &no_gh, false);
        assert_eq!(d3[0].action, "removed", "{d3:?}");
        assert!(!o.path.exists());
        assert!(st.candidates.is_empty());
        assert_eq!(st.removals.count, 1);
        assert!(worktree::latest_archive(&f.archives, "app", &o.run).is_some());
        assert_eq!(audit, vec![("autoremove-removed".to_string(), it.key.clone())]);
        // The branch is kept.
        assert!(!g(&f.repo, &["rev-parse", "--verify", "refs/heads/feat/gr"]).is_empty());
    }

    #[test]
    fn a_scratch_merge_check_is_removable_only_while_its_unpushed_commits_are_all_merges() {
        let mut f = fx("scratch");
        let o = new_wt(&f, "tmp/check");
        push_commit(&o, "a.txt");
        // origin/main moves on; the check merges it locally, a commit that is on no remote.
        land_on_origin_main(&f, &[&|d: &Path| {
            fs::write(d.join("m.txt"), "m\n").unwrap();
            g(d, &["add", "."]);
            g(d, &["commit", "-q", "-m", "main moves"]);
        }]);
        g(&o.path, &["fetch", "-q", "origin"]);
        g(&o.path, &["merge", "-q", "--no-ff", "--no-edit", "origin/main"]);
        let p = policy();
        // Not declared scratch: the merge commit is unpushed, so it is kept.
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let (d, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty() && d.iter().any(|x| x.reason.contains("[unpushed]")), "{d:?}");
        // Declared scratch: only a merge is unpushed, so it is a candidate, then removed through rm.
        f.cfg.worktree.scratch = vec![o.path.display().to_string()];
        let it = item(&f, &o, Some(2 * DAY));
        let (d, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-added", "{d:?}");
        assert!(d[0].reason.contains("scratch: every commit of its own is a merge"), "{d:?}");
        // A commit of its own (not a merge) appears before the grace ends: kept, candidacy cleared.
        fs::write(o.path.join("work.txt"), "w\n").unwrap();
        g(&o.path, &["add", "work.txt"]);
        g(&o.path, &["commit", "-q", "-m", "real work"]);
        let (d, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + p.grace, "d", &no_gh, false);
        assert!(o.path.is_dir() && st.candidates.is_empty(), "{d:?}");
        // Undo it: back to merges only, and the removal goes through.
        g(&o.path, &["reset", "-q", "--hard", "HEAD~1"]);
        run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + p.grace, "d", &no_gh, false);
        let (d, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + 2 * p.grace, "d", &no_gh, false);
        assert_eq!(d[0].action, "removed", "{d:?}");
        assert!(!o.path.exists());
    }

    fn merged_candidate(tag: &str, branch: &str) -> (Fx, NewOutcome, Item, AutoState) {
        let f = fx(tag);
        let o = new_wt(&f, branch);
        let sha = push_commit(&o, "a.txt");
        merge_into_origin_main(&f, &sha);
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let (d, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-added");
        (f, o, it, st)
    }

    #[test]
    fn pin_blocks_removal_and_resets_the_candidate() {
        let (f, o, mut it, mut st) = merged_candidate("pin", "feat/pin");
        it.pinned = true;
        let (d, audit) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0 + 10 * DAY, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-cleared");
        assert_eq!(d[0].reason, "pinned");
        assert!(o.path.is_dir() && st.candidates.is_empty());
        assert_eq!(audit[0].0, "autoremove-cleared");
        // Unpinned later: it starts over as a fresh candidate, not an overdue one.
        it.pinned = false;
        let now = T0 + 10 * DAY;
        let (d, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, now, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-added");
        assert!(o.path.is_dir());
    }

    #[test]
    fn a_dirty_tree_clears_candidacy() {
        let (f, o, it, mut st) = merged_candidate("dirty", "feat/dirty");
        fs::write(o.path.join("wip.txt"), "unsaved\n").unwrap();
        let (d, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0 + 2 * 3600, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-cleared", "{d:?}");
        assert!(d[0].reason.contains("[dirty]"));
        assert!(o.path.join("wip.txt").exists() && st.candidates.is_empty());
    }

    #[test]
    fn a_live_claim_clears_candidacy() {
        let (f, o, mut it, mut st) = merged_candidate("claim", "feat/claim");
        it.claim = Some("agent-7".into());
        let (d, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0 + 2 * 3600, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-cleared");
        assert!(d[0].reason.contains("[claim]"));
        assert!(o.path.is_dir());
    }

    #[test]
    fn a_process_inside_clears_candidacy() {
        let (f, o, it, mut st) = merged_candidate("proc", "feat/proc");
        let mut child = Command::new("sleep").arg("30").current_dir(&o.path).spawn().unwrap();
        let (d, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0 + 2 * 3600, "d", &no_gh, false);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(d[0].action, "candidate-cleared", "{d:?}");
        assert!(d[0].reason.contains("[processes]"));
        assert!(o.path.is_dir());
    }

    #[test]
    fn a_running_run_is_kept_quietly() {
        let (f, o, mut it, mut st) = merged_candidate("running", "feat/running");
        it.running = Some("running".into());
        let (d, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0 + 2 * 3600, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-cleared");
        assert!(o.path.is_dir());
    }

    #[test]
    fn main_is_never_a_candidate() {
        let f = fx("main");
        let mut it = item(&f, &new_wt(&f, "feat/m"), Some(100 * DAY));
        it.run = "main".into();
        it.worktree = worktree::main_dir(&f.cfg);
        it.key = "app/main".into();
        let mut st = AutoState::default();
        let (d, audit) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert!(d.is_empty() && audit.is_empty() && st.candidates.is_empty());
    }

    // ---- daily cap

    #[test]
    fn daily_cap_limits_removals_per_local_day() {
        let f = fx("cap");
        let mut items = Vec::new();
        for b in ["feat/c1", "feat/c2"] {
            let o = new_wt(&f, b);
            let sha = push_commit(&o, &format!("{}.txt", o.run));
            merge_into_origin_main(&f, &sha);
            items.push(item(&f, &o, Some(2 * DAY)));
        }
        // The second branch's push is on top of the first's? No: each was cut from origin/main
        // at its own time, so make both reachable from main.
        let tip2 = g(&items[1].worktree, &["rev-parse", "HEAD"]);
        let tip1 = g(&items[0].worktree, &["rev-parse", "HEAD"]);
        let other = f.root.join("mrg");
        g(&f.root, &["clone", "-q", "origin.git", "mrg"]);
        g(&other, &["fetch", "-q", "origin"]);
        g(&other, &["merge", "-q", "--no-edit", &tip1]);
        g(&other, &["merge", "-q", "--no-edit", &tip2]);
        g(&other, &["push", "-q", "origin", "HEAD:main"]);
        let p = Policy { daily_cap: 1, ..policy() };
        let mut st = AutoState::default();
        run(&f, &items, &p, &mut st, T0, "2026-11-12", &no_gh, false);
        assert_eq!(st.candidates.len(), 2);
        let (d, _) = run(&f, &items, &p, &mut st, T0 + 3600, "2026-11-12", &no_gh, false);
        let acts: Vec<&str> = d.iter().map(|x| x.action.as_str()).collect();
        assert_eq!(acts, vec!["removed"], "{d:?}");
        assert!(!items[0].worktree.exists() && items[1].worktree.is_dir());
        assert_eq!(st.candidates.len(), 1);
        // Same day, later: still capped.
        let (d, _) = run(&f, &items[1..], &p, &mut st, T0 + 7200, "2026-11-12", &no_gh, false);
        assert!(d.is_empty(), "capped sweeps must not evaluate the remaining fleet");
        // Next day: the counter resets and the candidate goes.
        let (d, _) = run(&f, &items[1..], &p, &mut st, T0 + DAY, "2026-11-13", &no_gh, false);
        assert_eq!(d[0].action, "removed", "{d:?}");
        assert_eq!(st.removals, Removals { day: "2026-11-13".into(), count: 1 });
    }

    #[test]
    fn candidates_for_vanished_runs_are_dropped() {
        let (f, _o, _it, mut st) = merged_candidate("gone", "feat/gone");
        let (d, audit) = run(&f, &[], &policy(), &mut st, T0 + 10, "d", &no_gh, false);
        assert_eq!(d[0].action, "candidate-cleared");
        assert!(st.candidates.is_empty());
        assert_eq!(audit[0].0, "autoremove-cleared");
    }

    // ---- state, config, archives

    #[test]
    fn state_roundtrips_and_save_replaces() {
        let (db, d) = crate::db::tests::temp_db("ar-state");
        assert_eq!(load_state(&db).unwrap(), AutoState::default());
        let mut st = AutoState::default();
        st.candidates.insert("a/b".into(), Candidate { since: 5, reason: "idle 14d".into() });
        st.skips.insert("a/c".into(), "pinned".into());
        st.removals = Removals { day: "2026-11-12".into(), count: 3 };
        st.cursor = Some("a/b".into());
        st.capped_day = Some("2026-11-12".into());
        save_state(&db, &st).unwrap();
        assert_eq!(load_state(&db).unwrap(), st);
        st.candidates.clear();
        save_state(&db, &st).unwrap();
        assert_eq!(load_state(&db).unwrap(), st);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn bounded_scan_resumes_from_persisted_cursor_with_changed_fleet() {
        let f = fx("bounded");
        let o = new_wt(&f, "feat/bounded");
        let mut items: Vec<Item> = (0..5).map(|i| {
            let mut it = item(&f, &o, Some(2 * DAY));
            it.key = format!("app/{i}");
            it
        }).collect();
        items.reverse(); // ordering comes from keys, not caller iteration order
        let audit = |_: &str, _: &str, _: Value| {};
        let remove = |_: &Item| -> Result<()> { panic!("claimed work must never be removed") };
        let save = |_: &AutoState| Ok(());
        let claim_reads = std::cell::Cell::new(0);
        let claim = |_: &str| { claim_reads.set(claim_reads.get() + 1); Some("live-agent".into()) };
        let d = Deps { now: T0, claim: &claim, day: "d".into(), gh: &no_gh, audit: &audit, remove: &remove, save: &save, dry_run: false, fetches: Default::default() };
        let mut st = AutoState::default();
        let a = sweep_batch(&items, &policy(), &mut st, &d, 2);
        assert_eq!((a.scanned, a.remaining, a.cursor.as_deref()), (2, 3, Some("app/1")));
        assert_eq!(claim_reads.get(), 2, "only visited runs read live claims");
        save_state(&f.ops, &st).unwrap();
        let mut restored = load_state(&f.ops).unwrap();
        items.retain(|it| it.key != "app/1"); // the cursor's run may vanish between batches
        let b = sweep_batch(&items, &policy(), &mut restored, &d, 2);
        assert_eq!((b.scanned, b.remaining, b.cursor.as_deref()), (2, 1, Some("app/3")));
        let c = sweep_batch(&items, &policy(), &mut restored, &d, 2);
        assert_eq!((c.scanned, c.remaining, c.cursor), (1, 0, None));
        assert_eq!(c.decisions[0].run, "app/4");
        assert_eq!(claim_reads.get(), 5);
        assert!(d.fetches.borrow().is_empty(), "live claims stop eligibility before fetching");
    }

    #[test]
    fn capped_scan_preserves_candidates_and_does_no_eligibility_work() {
        let f = fx("bounded-cap");
        let o = new_wt(&f, "feat/capped");
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState { removals: Removals { day: "d".into(), count: policy().daily_cap }, ..AutoState::default() };
        st.candidates.insert(it.key.clone(), Candidate { since: T0 - DAY, reason: "old proof".into() });
        let before = st.clone();
        let gh = |_: &Path, _: &str| -> std::result::Result<String, String> { panic!("cap must short circuit GitHub") };
        let log = RefCell::new(Vec::new());
        let audit = |op: &str, _: &str, x: Value| log.borrow_mut().push((op.to_string(), x));
        let remove = |_: &Item| -> Result<()> { panic!("cap must prevent removal") };
        let save = |_: &AutoState| Ok(());
        let d = Deps { now: T0, claim: &|_| None, day: "d".into(), gh: &gh, audit: &audit, remove: &remove, save: &save, dry_run: false, fetches: Default::default() };
        let report = sweep_batch(std::slice::from_ref(&it), &policy(), &mut st, &d, 2);
        assert!(report.capped && report.scanned == 0 && report.remaining == 1);
        assert!(d.fetches.borrow().is_empty(), "no fetches under the cap");
        // The only change is the once-a-day record of why candidates stay.
        assert_eq!(st, AutoState { capped_day: Some("d".into()), ..before.clone() });
        let capped: Vec<Value> = log.borrow().iter().filter(|(op, _)| op == "autoremove-capped").map(|(_, x)| x.clone()).collect();
        assert_eq!(capped.len(), 1, "{:?}", log.borrow());
        assert_eq!((capped[0]["removed_today"].as_u64(), capped[0]["candidates_past_grace"].as_u64()), (Some(policy().daily_cap as u64), Some(1)));
        // Later sweeps the same day stay silent.
        sweep_batch(std::slice::from_ref(&it), &policy(), &mut st, &d, 2);
        assert_eq!(log.borrow().iter().filter(|(op, _)| op == "autoremove-capped").count(), 1);
    }

    #[test]
    fn the_cap_is_shared_out_in_turn_across_days() {
        let f = fx("cap-turns");
        let mut items = Vec::new();
        for b in ["feat/t1", "feat/t2", "feat/t3"] {
            let o = new_wt(&f, b);
            let sha = push_commit(&o, &format!("{}.txt", o.run));
            merge_into_origin_main(&f, &sha);
            items.push(item(&f, &o, Some(2 * DAY)));
        }
        let tips: Vec<String> = items.iter().map(|it| g(&it.worktree, &["rev-parse", "HEAD"])).collect();
        let other = f.root.join("mrg");
        g(&f.root, &["clone", "-q", "origin.git", "mrg"]);
        g(&other, &["fetch", "-q", "origin"]);
        for t in &tips {
            g(&other, &["merge", "-q", "--no-edit", t]);
        }
        g(&other, &["push", "-q", "origin", "HEAD:main"]);
        let p = Policy { daily_cap: 1, ..policy() };
        let mut st = AutoState::default();
        // All three become candidates, then each day removes one, continuing where the last stopped.
        run(&f, &items, &p, &mut st, T0, "day1", &no_gh, false);
        assert_eq!(st.candidates.len(), 3);
        let mut gone = Vec::new();
        for (i, day) in ["day1", "day2", "day3"].iter().enumerate() {
            // A dry run first: it predicts exactly one removal, because it counts its own.
            let mut dry = st.clone();
            let (d, _) = run(&f, &items, &p, &mut dry, T0 + 3600 + i as u64 * DAY, day, &no_gh, true);
            assert_eq!(d.iter().filter(|x| x.action == "would-remove").count(), 1, "{d:?}");
            let (d, audit) = run(&f, &items, &p, &mut st, T0 + 3600 + i as u64 * DAY, day, &no_gh, false);
            let removed: Vec<&str> = d.iter().filter(|x| x.action == "removed").map(|x| x.run.as_str()).collect();
            assert_eq!(removed.len(), 1, "{d:?}");
            gone.push(removed[0].to_string());
            assert_eq!(audit.iter().filter(|(op, _)| op == "autoremove-capped").count(), 1, "{audit:?}");
        }
        gone.sort();
        assert_eq!(gone, ["app/feat-t1", "app/feat-t2", "app/feat-t3"], "every candidate got a turn");
        assert!(items.iter().all(|it| !it.worktree.exists()));
    }

    #[test]
    fn interrupted_eligibility_preserves_grace_and_defers_slow_item() {
        let f = fx("bounded-slow");
        let o = new_wt(&f, "feat/slow");
        push_commit(&o, "own.txt"); // pushed, but not merged: requires the GitHub probe
        let it = item(&f, &o, Some(2 * DAY));
        let mut st = AutoState::default();
        let candidate = Candidate { since: T0 - DAY, reason: "old proof".into() };
        st.candidates.insert(it.key.clone(), candidate.clone());
        let gh = |_: &Path, _: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 5; echo '[]'"]);
            worktree::exec(cmd, Duration::from_secs(10)).map(|o| o.text()).map_err(|e| e.to_string())
        };
        let audit = |_: &str, _: &str, _: Value| {};
        let remove = |_: &Item| -> Result<()> { panic!("interrupted proof cannot remove") };
        let save = |_: &AutoState| Ok(());
        let d = Deps { now: T0, claim: &|_| None, day: "d".into(), gh: &gh, audit: &audit, remove: &remove, save: &save, dry_run: false, fetches: Default::default() };
        let mut later = it.clone();
        later.key = "zz/later".into();
        let report = crate::evaluation::scope(crate::evaluation::Control::new(Duration::from_millis(500)), || {
            sweep_batch(&[it.clone(), later], &policy(), &mut st, &d, 2)
        });
        assert!(report.interrupted && report.scanned == 1 && report.remaining == 1, "{report:?}");
        assert_eq!(report.decisions[0].action, "deferred");
        assert_eq!(st.candidates.get(&it.key), Some(&candidate));
        assert_eq!(st.cursor.as_deref(), Some(it.key.as_str()));
    }

    #[test]
    fn rfc3339_from_github_converts_exactly_and_rejects_other_shapes() {
        assert_eq!(unix_from_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_from_rfc3339("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(unix_from_rfc3339("2026-12-05T10:12:49Z"), Some(1_796_465_569));
        for bad in ["", "2026-12-05", "2026-12-05T10:12:49+05:30", "2026-13-05T10:12:49Z", "2026-12-05 10:12:49Z", "abcd-12-05T10:12:49Z"] {
            assert_eq!(unix_from_rfc3339(bad), None, "{bad}");
        }
    }

    #[test]
    fn merged_pr_list_answers_what_it_can_decide_and_falls_back_otherwise() {
        let f = fx("prlist");
        let o = new_wt(&f, "feat/listed");
        let head = push_commit(&o, "x.txt");
        let main = worktree::main_dir(&f.cfg);
        let pr = |branch: &str, oid: &str, at: &str| json!({ "number": 1, "headRefName": branch, "headRefOid": oid, "mergedAt": at, "baseRefName": "main", "headRepositoryOwner": { "login": "me" } });
        let one_calls = std::cell::Cell::new(0);
        let one = |_: &Path, b: &str| -> std::result::Result<String, String> {
            one_calls.set(one_calls.get() + 1);
            Ok(json!([pr(b, "from-one", "2026-01-01T00:00:00Z")]).to_string())
        };
        let parse = |out: String| serde_json::from_str::<Value>(&out).unwrap();
        // A short (complete) list: a listed branch and an absent one are both decided by the list.
        let all_calls = std::cell::Cell::new(0);
        let short = || json!([pr("feat/listed", &head, "2026-12-01T00:00:00Z"), pr("other", "o", "2020-01-01T00:00:00Z")]).to_string();
        let all = |_: &Path| -> std::result::Result<String, String> { all_calls.set(all_calls.get() + 1); Ok(short()) };
        let prs = MergedPrs::new(&all, &one);
        assert_eq!(parse(prs.lookup(&main, "feat/listed").unwrap())[0]["headRefOid"], head.as_str());
        assert_eq!(parse(prs.lookup(&main, "feat/absent").unwrap()), json!([]));
        assert_eq!((all_calls.get(), one_calls.get()), (1, 0), "one list call per evaluation, no per-branch calls");
        // A full list (GH_BATCH entries): an absent branch is decided only when the list reaches
        // back before the branch's head commit; otherwise the per-branch call answers.
        let full = |oldest: &str| {
            // Newest first, like gh: every entry is at least as new as the last.
            let mut v: Vec<Value> = (0..GH_BATCH - 1).map(|i| pr(&format!("b{i}"), "x", "2999-06-01T00:00:00Z")).collect();
            v.push(pr("oldest", "x", oldest));
            Value::from(v).to_string()
        };
        let reaches_back = |_: &Path| -> std::result::Result<String, String> { Ok(full("2000-01-01T00:00:00Z")) };
        let prs = MergedPrs::new(&reaches_back, &one);
        assert_eq!(parse(prs.lookup(&main, "feat/listed").unwrap()), json!([]));
        assert_eq!(one_calls.get(), 0);
        let too_recent = |_: &Path| -> std::result::Result<String, String> { Ok(full("2999-01-01T00:00:00Z")) };
        let prs = MergedPrs::new(&too_recent, &one);
        assert_eq!(parse(prs.lookup(&main, "feat/listed").unwrap())[0]["headRefOid"], "from-one");
        assert_eq!(one_calls.get(), 1, "an undecided branch falls back");
        // A failed list falls back for every branch, and is not retried within the evaluation.
        let failed_calls = std::cell::Cell::new(0);
        let failing = |_: &Path| -> std::result::Result<String, String> { failed_calls.set(failed_calls.get() + 1); Err("gh down".into()) };
        let prs = MergedPrs::new(&failing, &one);
        prs.lookup(&main, "a").unwrap();
        prs.lookup(&main, "b").unwrap();
        assert_eq!((failed_calls.get(), one_calls.get()), (1, 3));
    }

    /// Where evaluation time goes on real worktrees (read-only: no fetch, no config writes):
    /// `SETU_EVAL_BENCH=/path/to/repo.git SETU_EVAL_N=40 cargo test -p setu bench_eval -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_eval() {
        use std::time::{Duration, Instant};
        let Some(repo) = std::env::var_os("SETU_EVAL_BENCH").map(PathBuf::from) else { return };
        let n: usize = std::env::var("SETU_EVAL_N").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
        let list = git(&repo, &["worktree", "list", "--porcelain"], crate::settings::git_quick_timeout()).unwrap().text();
        // The newest worktrees (by HEAD commit time): the ones a real sweep asks GitHub about.
        let mut wts: Vec<(i64, PathBuf)> = list.lines().filter_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from).filter(|p| p.is_dir() && p.join(".git").is_file())
            .map(|p| (git(&p, &["log", "-1", "--format=%ct"], crate::settings::git_quick_timeout()).ok().and_then(|o| o.text().trim().parse().ok()).unwrap_or(0), p)).collect();
        wts.sort_by_key(|w| std::cmp::Reverse(w.0));
        let wts: Vec<PathBuf> = wts.into_iter().take(n).map(|(_, p)| p).collect();
        let main = wts.first().cloned().unwrap();
        let mut t = [Duration::ZERO; 6];
        let names = ["status -uall", "unpushed log", "procs (cwd scan)", "offline merge proofs", "gh pr list", "total"];
        let all = Instant::now();
        for wt in &wts {
            let s = Instant::now();
            let _ = git(wt, &["status", "--porcelain", "--untracked-files=all"], Duration::from_secs(120));
            t[0] += s.elapsed();
            let s = Instant::now();
            let _ = git(wt, &["log", "--format=%h %s", "--max-count=200", "HEAD", "--not", "--remotes", "--"], crate::settings::git_quick_timeout());
            t[1] += s.elapsed();
            let s = Instant::now();
            let _ = crate::procinfo::checked_pids_with_cwd_under(wt);
            t[2] += s.elapsed();
            let head = git(wt, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()).map(|o| o.text().trim().to_string()).unwrap_or_default();
            let s = Instant::now();
            let _ = merged_offline(wt, &head, "origin/staging");
            t[3] += s.elapsed();
            if let Ok(b) = git(wt, &["symbolic-ref", "--short", "-q", "HEAD"], crate::settings::git_quick_timeout()) {
                let s = Instant::now();
                let _ = real_gh(&main, b.text().trim());
                t[4] += s.elapsed();
            }
        }
        t[5] = all.elapsed();
        // The batched lookup must decide exactly like the per-branch call, branch by branch.
        let prs = MergedPrs::new(&real_gh_merged, &real_gh);
        let s = Instant::now();
        let (mut agree, mut merged) = (0, 0);
        for wt in &wts {
            let Ok(b) = git(wt, &["symbolic-ref", "--short", "-q", "HEAD"], crate::settings::git_quick_timeout()) else { continue };
            let b = b.text().trim().to_string();
            let head = git(wt, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()).map(|o| o.text().trim().to_string()).unwrap_or_default();
            let owner = origin_owner(&repo);
            let batched = prs.lookup(&main, &b).map(|o| gh_says_merged(&o, &head, "staging", owner.as_deref()));
            let single = real_gh(&main, &b).map(|o| gh_says_merged(&o, &head, "staging", owner.as_deref()));
            assert_eq!(batched, single, "{b}");
            agree += 1;
            merged += usize::from(batched == Ok(true));
        }
        eprintln!("batched lookup (incl. the per-branch reference calls): {:.1} s; {agree} branches agree, {merged} merged", s.elapsed().as_secs_f64());
        let prs = MergedPrs::new(&real_gh_merged, &real_gh);
        let s = Instant::now();
        for wt in &wts {
            if let Ok(b) = git(wt, &["symbolic-ref", "--short", "-q", "HEAD"], crate::settings::git_quick_timeout()) {
                let _ = prs.lookup(&main, b.text().trim());
            }
        }
        eprintln!("{:>22}: {:>8.1} ms per worktree, {:>7.1} s for {}", "gh batched", s.elapsed().as_secs_f64() * 1000.0 / wts.len() as f64, s.elapsed().as_secs_f64(), wts.len());
        for (name, d) in names.iter().zip(t) {
            eprintln!("{name:>22}: {:>8.1} ms per worktree, {:>7.1} s for {}", d.as_secs_f64() * 1000.0 / wts.len() as f64, d.as_secs_f64(), wts.len());
        }
    }

    #[test]
    fn config_defaults_and_parsing() {
        let c: crate::globalcfg::GlobalConfig = toml::from_str("proxy_port = 80\n").unwrap();
        assert!(!c.auto_remove.enabled);
        let p = Policy::from_cfg(&c.auto_remove).unwrap();
        assert_eq!((p.merged_after, p.idle_after, p.grace, p.daily_cap), (DAY, 14 * DAY, DAY, 5));
        let c: crate::globalcfg::GlobalConfig = toml::from_str("[auto_remove]\nenabled = true\ngrace = \"2s\"\ndaily_cap = 1\n").unwrap();
        assert!(c.auto_remove.enabled);
        assert_eq!(Policy::from_cfg(&c.auto_remove).unwrap().grace, 2);
        let bad = AutoRemoveCfg { idle_after: "soon".into(), ..Default::default() };
        assert!(Policy::from_cfg(&bad).is_err());
        assert!(check_cfg(&AutoRemoveCfg { daily_cap: 0, ..Default::default() }).is_err());
    }

    #[test]
    fn visibility_json() {
        let mut st = AutoState::default();
        st.candidates.insert("a/b".into(), Candidate { since: 1000, reason: "merged (ancestor), idle 2d".into() });
        let on = AutoRemoveCfg { enabled: true, ..Default::default() };
        let v = removal_json(&st, "a/b", &on, false);
        assert_eq!((v["candidate_since"].as_u64(), v["removes_after"].as_u64()), (Some(1000), Some(1000 + DAY)));
        assert_eq!(removal_json(&st, "a/b", &on, true), Value::Null);
        assert_eq!(removal_json(&st, "a/x", &on, false), Value::Null);
        assert_eq!(removal_json(&st, "a/b", &AutoRemoveCfg::default(), false), Value::Null);
        assert_eq!(candidates_json(&st, &on).unwrap()["candidates"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn compact_timestamps_parse() {
        assert_eq!(parse_compact_ts("19700101T000000Z"), Some(0));
        assert_eq!(parse_compact_ts("20000301T010203Z"), Some(951_872_523));
        assert_eq!(parse_compact_ts("2026-11-11T12:00:00Z"), None);
        assert_eq!(parse_compact_ts("20261311T120000Z"), None);
        assert_eq!(parse_compact_ts("notes"), None);
        // agrees with the format the archive writer produces
        assert!(parse_compact_ts(&worktree::compact_ts()).is_some());
    }

    #[test]
    fn archive_pruning_touches_only_matching_old_files() {
        let root = std::env::temp_dir().join(format!("setu-ar-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now = parse_compact_ts("20261112T000000Z").unwrap();
        let w = |rel: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "x").unwrap();
            p
        };
        let old = w("app/feat-a/20261001T000000Z.tar"); // 42 days
        let edge = w("app/feat-a/20261013T000000Z.tar"); // exactly 30 days: kept
        let fresh = w("app/feat-a/20261110T000000Z.tar");
        let only_old = w("app/feat-b/20250101T000000Z.tar"); // its dir becomes empty
        let other_name = w("app/feat-a/notes.tar");
        let wrong_ext = w("app/feat-a/20250101T000000Z.txt");
        let hidden = w("app/feat-a/.20250101T000000Z.tar.tmp");
        let shallow = w("20250101T000000Z.tar"); // not under project/run
        let deep = w("app/feat-a/sub/20250101T000000Z.tar");
        let stray = w("app/README");
        let target = root.join("outside.txt");
        fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, root.join("app/feat-a/20250101T000001Z.tar")).unwrap();
        let removed = prune_archives(&root, now);
        let mut names: Vec<String> = removed.iter().map(|p| p.strip_prefix(&root).unwrap().display().to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["app/feat-a/20261001T000000Z.tar", "app/feat-b/20250101T000000Z.tar"]);
        assert!(!old.exists() && !only_old.exists());
        for kept in [&edge, &fresh, &other_name, &wrong_ext, &hidden, &shallow, &deep, &stray, &target] {
            assert!(kept.exists(), "{} must survive", kept.display());
        }
        assert!(root.join("app/feat-a/20250101T000001Z.tar").symlink_metadata().is_ok(), "symlinks are not followed or removed");
        assert!(!root.join("app/feat-b").exists(), "an emptied run dir is tidied");
        assert!(root.join("app/feat-a").is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archives_over_the_size_limit_go_oldest_first() {
        let root = std::env::temp_dir().join(format!("setu-arch-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let w = |rel: &str, len: usize| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, vec![0u8; len]).unwrap();
            p
        };
        let now = parse_compact_ts("20261112T000000Z").unwrap();
        let oldest = w("app/a/20261101T000000Z.tar", 400);
        let middle = w("app/b/20261105T000000Z.tar", 400);
        let newest = w("app/c/20261110T000000Z.tar", 400);
        // 1,200 bytes against a 900-byte limit: only the oldest has to go.
        let gone = prune_archives_with(&root, now, 30 * 86_400, 900);
        assert_eq!(gone, vec![oldest.clone()]);
        assert!(!oldest.exists() && middle.exists() && newest.exists());
        assert!(!root.join("app/a").exists(), "an emptied run dir is tidied");
        // No limit: nothing more goes.
        assert!(prune_archives_with(&root, now, 30 * 86_400, 0).is_empty());
        // A limit below the newest alone empties everything.
        let gone = prune_archives_with(&root, now, 30 * 86_400, 100);
        assert_eq!(gone, vec![middle, newest]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn items_come_only_from_run_records_with_their_event_times() {
        let f = fx("items");
        let o = new_wt(&f, "feat/it");
        let spec = crate::model::RunSpec {
            id: crate::model::RunId { project: "app".into(), run: o.run.clone() },
            worktree: o.path.clone(),
            host: "h".into(),
            url: "u".into(),
            ports: Default::default(),
            env: Default::default(),
            procs: vec![],
            web_port: None,
            idle: Duration::from_secs(1),
            aliases: vec![],
        };
        let rec = RunRecord { spec, status: RunStatus::Crashed, pinned: true, procs: vec![], note: None, stopped_at: Some(7), env_hash: None, last_started_at: Some(3), last_request_at: None, custom_aliases: vec![] };
        let mut runs = BTreeMap::new();
        runs.insert(format!("app/{}", o.run), rec);
        let items = items_from(std::slice::from_ref(&f.cfg), &runs, |k| (k.ends_with("it")).then(|| "me".to_string()));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].events, Events { started: Some(3), stopped: Some(7), request: None });
        assert!(items[0].pinned && items[0].running.is_none());
        assert_eq!(items[0].claim.as_deref(), Some("me"));
    }

    /// A real squash merge that also changed the file (so no offline proof applies), then GitHub
    /// deleted the remote branch.
    fn squash_with_edit_and_delete_remote(f: &Fx, o: &NewOutcome) {
        let edit = |d: &Path| {
            fs::write(d.join("a.txt"), "x\nreview edit\n").unwrap();
            g(d, &["add", "."]);
            g(d, &["commit", "-q", "-m", "feat/b8 (#7)"]);
        };
        land_on_origin_main(f, &[&edit]);
        g(&f.origin, &["update-ref", "-d", &format!("refs/heads/{}", o.branch)]);
    }

    #[test]
    fn b8_a_squash_merged_branch_whose_remote_branch_was_deleted_is_removable_only_with_a_validated_proof() {
        let f = fx("b8");
        let o = new_wt(&f, "feat/b8");
        let sha = push_commit(&o, "a.txt");
        squash_with_edit_and_delete_remote(&f, &o);
        let it = item(&f, &o, Some(2 * DAY));
        let p = policy();
        let mut st = AutoState::default();
        // Without proof the commit is unpushed: kept, and the reason says so.
        let (dec, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0, "d", &no_gh, false);
        assert!(st.candidates.is_empty() && dec[0].reason.contains("[unpushed]"), "{dec:?}");
        // A merged PR for another head is not proof.
        let stale = |_: &Path, _: &str| Ok(merged_json("deadbeef"));
        run(&f, std::slice::from_ref(&it), &p, &mut st, T0, "d", &stale, false);
        assert!(st.candidates.is_empty());
        // A merged PR for exactly this head is.
        let good = |_: &Path, _: &str| Ok(merged_json(&sha));
        let (dec, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0, "d", &good, false);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(dec[0].reason.contains("merged (pull request)"), "{dec:?}");
        // The head moves after the evaluation: the same PR no longer covers the tip, and the final
        // removal (which re-checks the proof) refuses instead of deleting the new commit.
        fs::write(o.path.join("b.txt"), "later\n").unwrap();
        g(&o.path, &["add", "b.txt"]);
        g(&o.path, &["commit", "-q", "-m", "after the merge"]);
        assert!(rm_proof(&f.cfg, &o.path, false, Some(&sha), &good).is_none());
        let (dec, _) = run(&f, std::slice::from_ref(&it), &p, &mut st, T0 + p.grace, "d", &good, false);
        assert!(o.path.is_dir() && dec.iter().all(|d| d.action != "removed"), "{dec:?}");
        // Back at the proven tip, removal goes through and keeps the branch.
        g(&o.path, &["reset", "-q", "--hard", &sha]);
        let mut st2 = AutoState::default();
        run(&f, std::slice::from_ref(&it), &p, &mut st2, T0, "d", &good, false);
        let (dec, _) = run(&f, std::slice::from_ref(&it), &p, &mut st2, T0 + p.grace, "d", &good, false);
        assert_eq!(dec[0].action, "removed", "{dec:?}");
        assert!(!o.path.exists());
        assert!(!g(&f.repo, &["rev-parse", "--verify", "refs/heads/feat/b8"]).is_empty());
    }

    #[test]
    fn b8_unpushed_protection_is_not_bypassed_for_unproven_work() {
        // a branch with a commit nobody merged: gh says "no merged PR", the remote branch is gone
        let f = fx("b8neg");
        let o = new_wt(&f, "feat/neg");
        push_commit(&o, "a.txt");
        g(&f.origin, &["update-ref", "-d", &format!("refs/heads/{}", o.branch)]);
        let it = item(&f, &o, Some(30 * DAY));
        let mut st = AutoState::default();
        let none = |_: &Path, _: &str| Ok("[]".to_string());
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &none, false);
        assert!(st.candidates.is_empty() && dec[0].reason.contains("[unpushed]"), "{dec:?}");
        // the rm path with no proof refuses too
        let declared: Vec<crate::model::DiskItem> = vec![];
        let r = worktree::rm(&RmCtx { project: "app", run: &it.run, worktree: &it.worktree, repo: &f.repo, declared: &declared, archive_root: &f.archives, db: &f.ops, force: false, host: &NoopHost, archive_cap: None, merge_proof: None });
        assert!(r.is_err() && o.path.is_dir());
    }

    #[test]
    fn b22_a_dry_run_does_not_write_git_config_but_an_applying_sweep_does() {
        let f = fx("b22");
        let o = new_wt(&f, "feat/b22");
        let sha = push_commit(&o, "a.txt");
        merge_into_origin_main(&f, &sha);
        let it = item(&f, &o, Some(2 * DAY));
        let key = "branch.feat/b22.setu-pushed";
        let mut st = AutoState::default();
        let (dec, _) = run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, true);
        assert_eq!(dec[0].action, "candidate-added", "{dec:?}");
        assert!(git_cfg(&f.repo, key).is_none(), "a dry run wrote git config");
        run(&f, std::slice::from_ref(&it), &policy(), &mut st, T0, "d", &no_gh, false);
        assert_eq!(git_cfg(&f.repo, key).as_deref(), Some("true"));
    }

    // ---- approved removal: plan, then apply

    /// Make a plan (dry deps), or apply one (real removal through `worktree::rm`). Returns decisions and audit ops.
    fn approve(f: &Fx, items: &[Item], p: &Policy, now: u64, plan: Option<&Plan>) -> (Option<Plan>, Vec<Decision>, Vec<(String, String)>) {
        let log = RefCell::new(Vec::new());
        let audit = |op: &str, run: &str, _x: Value| log.borrow_mut().push((op.to_string(), run.to_string()));
        let declared = f.cfg.disk_items.clone();
        let proof = |wt: &Path, fetched: bool, head: Option<&str>| rm_proof(&f.cfg, wt, fetched, head, &no_gh);
        let remove = |it: &Item| -> Result<()> {
            worktree::rm(&RmCtx { project: "app", run: &it.run, worktree: &it.worktree, repo: &f.repo, declared: &declared, archive_root: &f.archives, db: &f.ops, force: false, host: &NoopHost, archive_cap: None, merge_proof: Some(&proof) }).map(|_| ())
        };
        let save = |_: &AutoState| -> Result<()> { Ok(()) };
        let d = Deps { now, claim: &|_| None, day: "d".into(), gh: &no_gh, audit: &audit, remove: &remove, save: &save, dry_run: plan.is_none(), fetches: Default::default() };
        match plan {
            None => {
                let (pl, dec) = make_plan(items, p, &d);
                (Some(pl), dec, log.into_inner())
            }
            Some(pl) => {
                let mut dec = Vec::new();
                apply_plan(pl, items, p, &d, || false, |decision| {
                    dec.push(decision);
                    Ok(())
                }).unwrap();
                (None, dec, log.into_inner())
            }
        }
    }

    fn merged_wt(f: &Fx, branch: &str, file: &str) -> Item {
        let o = new_wt(f, branch);
        let sha = push_commit(&o, file);
        merge_into_origin_main(f, &sha);
        item(f, &o, Some(2 * DAY))
    }

    #[test]
    fn a_plan_lists_safe_worktrees_and_changes_nothing() {
        let f = fx("plan-ro");
        let it = merged_wt(&f, "feat/pr", "a.txt");
        let fresh = item(&f, &new_wt(&f, "feat/fresh-plan"), Some(2 * DAY));
        // A long grace period and a cap of 1 do not matter to a plan: the user is the grace period.
        let p = Policy { merged_after: DAY, idle_after: 14 * DAY, grace: 30 * DAY, daily_cap: 1 };
        let (plan, dec, audit) = approve(&f, &[it.clone(), fresh.clone()], &p, T0, None);
        let plan = plan.unwrap();
        assert_eq!(plan.entries.len(), 1, "{dec:?}");
        assert_eq!(plan.entries[0].run, it.key);
        assert_eq!(plan.entries[0].head, g(&it.worktree, &["rev-parse", "HEAD"]));
        assert_eq!(plan.id.len(), 6);
        assert!(dec.iter().any(|d| d.run == it.key && d.action == "planned"), "{dec:?}");
        assert!(audit.is_empty(), "a plan writes no audit: {audit:?}");
        assert!(it.worktree.is_dir() && fresh.worktree.is_dir());
        let key = format!("branch.{}.setu-pushed", "feat/pr");
        assert!(git_cfg(&f.repo, &key).is_none(), "a plan wrote git config");
    }

    #[test]
    fn approved_apply_stops_between_entries_after_a_cancellation_request() {
        let entries = ["app/first", "app/second"].into_iter().map(|run| PlanEntry {
            run: run.into(), head: "head".into(), last_event: T0, reason: "planned".into(),
        }).collect();
        let plan = Plan { id: "test".into(), created: T0, entries };
        let cancelled = std::cell::Cell::new(false);
        let deps = Deps {
            now: T0, claim: &|_| None, day: "d".into(), gh: &no_gh, audit: &|_, _, _| {},
            remove: &|_| panic!("an unregistered worktree cannot be removed"), save: &|_| Ok(()),
            dry_run: false, fetches: Default::default(),
        };
        let mut decisions = Vec::new();
        apply_plan(&plan, &[], &policy(), &deps, || cancelled.get(), |decision| {
            decisions.push(decision);
            cancelled.set(true);
            Ok(())
        }).unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].run, "app/first");
        assert_eq!(decisions[0].action, "kept");
    }

    #[test]
    fn applying_a_plan_removes_exactly_its_entries_past_cap_and_grace() {
        let f = fx("plan-apply");
        let a = merged_wt(&f, "feat/pa", "a.txt");
        let b = merged_wt(&f, "feat/pb", "b.txt");
        let p = Policy { merged_after: DAY, idle_after: 14 * DAY, grace: 30 * DAY, daily_cap: 1 };
        let (plan, _, _) = approve(&f, &[a.clone(), b.clone()], &p, T0, None);
        let plan = plan.unwrap();
        assert_eq!(plan.entries.len(), 2);
        // Made after the plan: eligible too, but the user never saw it.
        let c = merged_wt(&f, "feat/pc", "c.txt");
        let (_, dec, audit) = approve(&f, &[a.clone(), b.clone(), c.clone()], &p, T0 + 60, Some(&plan));
        assert_eq!(dec.iter().filter(|d| d.action == "removed").count(), 2, "{dec:?}");
        assert!(!a.worktree.exists() && !b.worktree.exists());
        assert!(c.worktree.is_dir(), "a worktree outside the plan is never removed");
        assert_eq!(audit.iter().filter(|(op, _)| op == "autoremove-approved-removed").count(), 2, "{audit:?}");
    }

    #[test]
    fn applying_keeps_a_worktree_used_or_changed_since_the_plan() {
        let f = fx("plan-keep");
        let used = merged_wt(&f, "feat/used", "u.txt");
        let moved = merged_wt(&f, "feat/moved", "m.txt");
        let gone = merged_wt(&f, "feat/gone", "g.txt");
        let (plan, _, _) = approve(&f, &[used.clone(), moved.clone(), gone.clone()], &policy(), T0, None);
        let plan = plan.unwrap();
        assert_eq!(plan.entries.len(), 3);
        // used: a newer recorded stop. moved: a new local commit. gone: no longer registered.
        let mut used_now = used.clone();
        used_now.events.stopped = Some(T0 - 10);
        fs::write(moved.worktree.join("new.txt"), "n\n").unwrap();
        g(&moved.worktree, &["add", "new.txt"]);
        g(&moved.worktree, &["commit", "-q", "-m", "new"]);
        let (_, dec, _) = approve(&f, &[used_now, moved.clone()], &policy(), T0 + 60, Some(&plan));
        assert!(dec.iter().all(|d| d.action == "kept"), "{dec:?}");
        let why = |k: &str| dec.iter().find(|d| d.run == k).map(|d| d.reason.clone()).unwrap_or_default();
        assert_eq!(why(&used.key), "used since the plan was made");
        assert!(!why(&moved.key).is_empty());
        assert_eq!(why(&gone.key), "no longer a registered run");
        assert!(used.worktree.is_dir() && moved.worktree.is_dir() && gone.worktree.is_dir());
    }

    #[test]
    fn applying_keeps_an_idle_worktree_whose_head_moved_since_the_plan() {
        // Eligible by idle age alone (pushed, clean, unmerged), so a new pushed commit keeps it
        // eligible: only the HEAD check can keep it.
        let f = fx("plan-head");
        let o = new_wt(&f, "feat/idle");
        push_commit(&o, "i.txt");
        let it = item(&f, &o, Some(15 * DAY));
        let (plan, dec, _) = approve(&f, std::slice::from_ref(&it), &policy(), T0, None);
        let plan = plan.unwrap();
        assert_eq!(plan.entries.len(), 1, "{dec:?}");
        assert!(plan.entries[0].reason.starts_with("idle"), "{:?}", plan.entries);
        push_commit(&o, "j.txt");
        let (_, dec, _) = approve(&f, std::slice::from_ref(&it), &policy(), T0 + 60, Some(&plan));
        assert_eq!(dec[0].action, "kept", "{dec:?}");
        assert_eq!(dec[0].reason, "its HEAD moved since the plan was made");
        assert!(it.worktree.is_dir());
    }

    #[test]
    fn an_excluded_tool_cache_no_longer_makes_a_worktree_dirty() {
        let f = fx("plan-exclude");
        let it = merged_wt(&f, "feat/tool", "t.txt");
        fs::create_dir_all(it.worktree.join(".toolcache")).unwrap();
        fs::write(it.worktree.join(".toolcache/hook.json"), "{}\n").unwrap();
        let (plan, dec, _) = approve(&f, std::slice::from_ref(&it), &policy(), T0, None);
        assert!(plan.unwrap().entries.is_empty());
        assert!(dec.iter().any(|d| d.reason.contains("[dirty]")), "{dec:?}");
        let mut cfg = f.cfg.clone();
        cfg.worktree.exclude = vec![".toolcache".into()];
        sync_excludes(std::slice::from_ref(&cfg));
        let (plan, dec, _) = approve(&f, std::slice::from_ref(&it), &policy(), T0, None);
        let plan = plan.unwrap();
        assert_eq!(plan.entries.len(), 1, "{dec:?}");
        let (_, dec, _) = approve(&f, std::slice::from_ref(&it), &policy(), T0 + 60, Some(&plan));
        assert_eq!(dec[0].action, "removed", "{dec:?}");
        // The cache was archived with the other ignored files, not lost.
        let tars: Vec<_> = walk_files(&f.archives).into_iter().filter(|p| p.extension().is_some_and(|e| e == "tar")).collect();
        assert_eq!(tars.len(), 1, "{tars:?}");
        let listing = std::process::Command::new("tar").arg("-tf").arg(&tars[0]).output().unwrap();
        assert!(String::from_utf8_lossy(&listing.stdout).contains(".toolcache/hook.json"));
    }

    fn walk_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push(p);
                }
            }
        }
        out
    }

    #[test]
    fn unmanaged_lists_only_worktrees_setu_has_no_run_for() {
        let f = fx("unmanaged");
        let o = new_wt(&f, "feat/managed");
        let raw = f.root.join("elsewhere/raw");
        g(&f.repo, &["worktree", "add", "-q", "-b", "raw-branch", raw.to_str().unwrap(), "main"]);
        let registered: BTreeSet<PathBuf> = [o.path.clone()].into_iter().collect();
        let list = unmanaged(std::slice::from_ref(&f.cfg), &registered);
        let paths: Vec<PathBuf> = list.iter().map(|(_, p)| p.canonicalize().unwrap()).collect();
        assert_eq!(paths, vec![raw.canonicalize().unwrap()], "{list:?}");
        assert_eq!(list[0].0, "app");
    }

    #[test]
    fn a_plan_round_trips_through_the_database() {
        let f = fx("plan-db");
        assert_eq!(load_plan(&f.ops).unwrap(), None);
        let plan = Plan { id: "abc123".into(), created: T0, entries: vec![PlanEntry { run: "app/x".into(), head: "deadbeef".into(), last_event: T0 - 5, reason: "merged".into() }] };
        save_plan(&f.ops, Some(&plan)).unwrap();
        assert_eq!(load_plan(&f.ops).unwrap(), Some(plan));
        // The auto-remove state is saved separately and never touches the plan.
        save_state(&f.ops, &AutoState::default()).unwrap();
        assert!(load_plan(&f.ops).unwrap().is_some());
        save_plan(&f.ops, None).unwrap();
        assert_eq!(load_plan(&f.ops).unwrap(), None);
    }
}

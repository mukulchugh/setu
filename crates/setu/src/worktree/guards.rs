//! What must be true before a worktree may be removed, and collecting those facts.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reason {
    /// main, dirty, unpushed, fetch, processes, claim, running
    pub code: &'static str,
    pub message: String,
}

/// A fact that may be unknown; unknown always becomes a reason (unknown means keep).
#[derive(Debug, Clone, PartialEq)]
pub enum Fact<T> {
    Known(T),
    Unknown(String),
}

#[derive(Debug, Clone)]
pub struct GuardInput {
    pub is_main: bool,
    /// Changed or untracked entries from `git status` (ignored files excluded).
    pub dirty: Fact<Vec<String>>,
    /// Commits not on any remote ref: short descriptions, newest first.
    pub unpushed: Fact<Vec<String>>,
    /// Did the fresh fetch succeed?
    pub fetch: Fact<()>,
    /// Processes whose cwd is inside the worktree.
    pub procs: Vec<i32>,
    /// Missing process evidence is a hard guard, including under --force.
    pub procs_error: Option<String>,
    /// Holder of a live claim.
    pub claim: Option<String>,
    /// Some(status) when Setu's run is not stopped.
    pub running: Option<String>,
    /// `--force`: skips dirty, unpushed and fetch. Never main, claim, processes or running.
    pub force: bool,
}

/// Every reason this worktree may not be removed right now. Pure.
pub fn guards(i: &GuardInput) -> Vec<Reason> {
    let mut out = Vec::new();
    let mut add = |code: &'static str, message: String| out.push(Reason { code, message });
    if i.is_main {
        add("main", "the main worktree is never removed".into());
    }
    if let Some(holder) = &i.claim {
        add("claim", format!("a live writer claim is held by {holder}; it must release it (or go stale) first"));
    }
    if let Some(st) = &i.running {
        add("running", format!("the run is {st}; stop it first"));
    }
    if !i.procs.is_empty() {
        let list: Vec<String> = i.procs.iter().take(5).map(|p| p.to_string()).collect();
        add("processes", format!("{} process(es) have their working directory inside the worktree (pid {})", i.procs.len(), list.join(", ")));
    }
    if let Some(e) = &i.procs_error { add("processes", format!("could not verify active use: {e}")); }
    if !i.force {
        match &i.dirty {
            Fact::Known(v) if !v.is_empty() => add("dirty", format!("{} uncommitted or untracked file(s), e.g. {}", v.len(), v.iter().take(3).cloned().collect::<Vec<_>>().join(", "))),
            Fact::Known(_) => {}
            Fact::Unknown(e) => add("dirty", format!("could not tell whether the worktree is clean: {e}")),
        }
        match &i.fetch {
            Fact::Known(()) => {}
            Fact::Unknown(e) => add("fetch", format!("could not fetch to verify what is on the remote: {e}")),
        }
        match &i.unpushed {
            Fact::Known(v) if !v.is_empty() => add("unpushed", format!("{} commit(s) are on no remote branch, e.g. {}", v.len(), v.iter().take(3).cloned().collect::<Vec<_>>().join("; "))),
            Fact::Known(_) => {}
            Fact::Unknown(e) => add("unpushed", format!("could not tell whether every commit is on a remote: {e}")),
        }
    }
    out
}

/// What the caller already knows when asking for facts.
pub struct FactCtx {
    pub is_main: bool,
    pub claim: Option<String>,
    pub running: Option<String>,
    pub force: bool,
    /// Preflight: the run is about to be stopped, so its own processes are not a reason yet.
    pub skip_procs: bool,
}

/// Gather the facts (blocking: fetch, status, log, libproc). Any git trouble becomes `Unknown`.
pub fn collect_facts(wt: &Path, ctx: FactCtx) -> GuardInput {
    collect_facts_opt(wt, ctx, true)
}

/// `collect_facts` without the network fetch; `fetch` is reported as known. The caller fetched
/// (or will report its own fetch result in `fetch`).
pub fn collect_facts_offline(wt: &Path, ctx: FactCtx) -> GuardInput {
    collect_facts_opt(wt, ctx, false)
}

/// `collect_facts`, optionally without the network fetch (a re-check right before deleting).
pub(super) fn collect_facts_opt(wt: &Path, ctx: FactCtx, fetch: bool) -> GuardInput {
    let dirty = match git(wt, &["status", "--porcelain", "--untracked-files=all"], crate::settings::git_timeout()) {
        Ok(o) => Fact::Known(o.text().lines().map(|l| l.to_string()).collect()),
        Err(e) => Fact::Unknown(e.to_string()),
    };
    let fetch = if !fetch {
        Fact::Known(())
    } else {
        match git(wt, &["fetch", "--all", "--prune", "--quiet"], crate::settings::git_timeout()) {
            Ok(_) => Fact::Known(()),
            Err(e) => Fact::Unknown(e.to_string()),
        }
    };
    let unpushed = match git(wt, &["log", "--format=%h %s", "--max-count=200", "HEAD", "--not", "--remotes", "--"], crate::settings::git_quick_timeout()) {
        Ok(o) => Fact::Known(o.text().lines().map(|l| l.to_string()).collect()),
        Err(e) => Fact::Unknown(e.to_string()),
    };
    let me = std::process::id() as i32;
    // Linux must establish coverage even before stopping the run. Unknown proof must not
    // create a pending removal that would then prevent an otherwise usable run restarting.
    let checked = if ctx.skip_procs && !cfg!(target_os = "linux") { Ok(Vec::new()) } else { procinfo::checked_pids_with_cwd_under(wt) };
    let (procs, procs_error) = match checked {
        Ok(pids) => (if ctx.skip_procs { Vec::new() } else { pids.into_iter().filter(|p| *p != me).collect() }, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    GuardInput { is_main: ctx.is_main, dirty, unpushed, fetch, procs, procs_error, claim: ctx.claim, running: ctx.running, force: ctx.force }
}

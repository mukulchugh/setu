//! Branch and ref names, the repository's worktree list, the trash for removed checkouts, and the base branch.

use super::*;

pub(super) fn valid_ref_arg(what: &str, s: &str) -> Result<()> {
    if s.is_empty() || s.starts_with('-') || s.chars().any(|c| c.is_control() || c.is_whitespace()) || s.contains("@{") {
        bail!("{what} {s:?} is not a valid git name");
    }
    Ok(())
}

pub fn validate_branch(repo: &Path, branch: &str) -> Result<()> {
    valid_ref_arg("branch", branch)?;
    if !git_probe(repo, &["check-ref-format", &format!("refs/heads/{branch}")])? {
        bail!("{branch:?} is not a valid branch name");
    }
    Ok(())
}

/// Parsed `git worktree list --porcelain`: (path, branch short name or None when detached/bare).
pub fn worktree_entries(repo: &Path) -> Result<Vec<(PathBuf, Option<String>)>> {
    let out = git_ok(repo, &["worktree", "list", "--porcelain"])?.text();
    let mut res = Vec::new();
    for block in out.split("\n\n") {
        let mut path = None;
        let mut branch = None;
        let mut bare = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                branch = Some(b.to_string());
            } else if line.trim() == "bare" {
                bare = true;
            }
        }
        if let (Some(p), false) = (path, bare) {
            res.push((p, branch));
        }
    }
    Ok(res)
}

pub(super) fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

pub(super) fn is_registered(repo: &Path, wt: &Path) -> Result<bool> {
    let want = canon(wt);
    Ok(worktree_entries(repo)?.iter().any(|(p, _)| canon(p) == want))
}

/// Does `git worktree list` mark this checkout as locked?
pub(super) fn is_locked(repo: &Path, wt: &Path) -> Result<bool> {
    let want = canon(wt);
    let out = git_ok(repo, &["worktree", "list", "--porcelain"])?.text();
    Ok(out.split("\n\n").any(|block| {
        let mut lines = block.lines();
        let here = lines.next().and_then(|l| l.strip_prefix("worktree ")).is_some_and(|p| canon(Path::new(p)) == want);
        here && block.lines().any(|l| l == "locked" || l.starts_with("locked "))
    }))
}

/// Where removed checkouts wait for deletion: `<project dir>/.setu-trash`, on the same volume as
/// the worktrees so that moving one there is a rename.
pub const TRASH_DIR: &str = ".setu-trash";

pub(super) fn trash_root(repo: &Path) -> PathBuf {
    canon(&naming::project_dir(repo)).join(TRASH_DIR)
}

/// A real directory, not a symlink. The trash and its entries are never followed through links.
pub(super) fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir())
}

/// Move the checkout into the project's trash. `None` means "use `git worktree remove`": the path
/// is a symlink, another worktree is nested inside it, the trash is not a real directory, or the
/// rename failed (another volume, a name clash).
pub(super) fn move_to_trash(repo: &Path, wt: &Path, id: &str) -> Option<PathBuf> {
    if !is_real_dir(wt) {
        return None;
    }
    let src = canon(wt);
    let nested = worktree_entries(repo).ok()?.iter().any(|(p, _)| {
        let p = canon(p);
        p != src && p.starts_with(&src)
    });
    if nested {
        return None;
    }
    let root = trash_root(repo);
    if !root.exists() {
        std::fs::create_dir(&root).ok()?;
    }
    if !is_real_dir(&root) {
        return None;
    }
    let dest = root.join(format!("{}-{id}", src.file_name()?.to_string_lossy()));
    std::fs::rename(&src, &dest).ok()?;
    Some(dest)
}

/// Delete everything in the project's trash, a few entries at a time. Only direct children that are
/// real directories and not registered worktrees are deleted; symlinks are left alone. Returns
/// how many entries were deleted.
pub fn sweep_trash(repo: &Path) -> usize {
    let root = trash_root(repo);
    if !is_real_dir(&root) {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(&root) else { return 0 };
    let queue: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| !is_registered(repo, p).unwrap_or(true))
        .collect();
    // A few trees at once: deleting is mostly waiting on the file system, so a bulk removal frees
    // its space several times sooner, while a cap keeps the disk usable for running work.
    let next = std::sync::Mutex::new(queue.into_iter());
    let done = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..TRASH_DELETERS {
            s.spawn(|| {
                crate::prio::chore_thread();
                loop {
                    let Some(p) = next.lock().unwrap_or_else(|e| e.into_inner()).next() else { break };
                    // std's remove_dir_all never follows symlinks inside the tree.
                    if std::fs::remove_dir_all(&p).is_ok() {
                        done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
    });
    done.into_inner()
}

/// How many trash trees one sweep deletes at the same time.
pub(super) const TRASH_DELETERS: usize = 4;

/// Ask the single background sweeper to empty a project's trash. One sweeper for the whole
/// process, so sweeps never overlap; each deletes up to `TRASH_DELETERS` trees at once.
/// If the sweeper thread cannot be started, the trash stays put and the next request tries again.
pub fn request_sweep(repo: &Path) {
    use std::sync::{mpsc, Mutex};
    static SWEEPER: Mutex<Option<mpsc::Sender<PathBuf>>> = Mutex::new(None);
    let mut slot = SWEEPER.lock().unwrap_or_else(|e| e.into_inner());
    let mut repo = repo.to_path_buf();
    if let Some(tx) = slot.as_ref() {
        match tx.send(repo) {
            Ok(()) => return,
            // The sweeper is gone; start a new one below.
            Err(mpsc::SendError(r)) => repo = r,
        }
    }
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let spawned = std::thread::Builder::new().name("setu-trash".into()).spawn(move || {
        // Emptying the trash is the daemon's own chore: background priority (prio.rs).
        crate::prio::chore_thread();
        for repo in rx {
            sweep_trash(&repo);
        }
    });
    match spawned {
        Ok(_) => {
            let _ = tx.send(repo);
            *slot = Some(tx);
        }
        Err(e) => {
            *slot = None;
            eprintln!("setu: could not start the trash sweeper ({e}); the trash of {} waits for the next sweep", repo.display());
        }
    }
}

/// `git fetch` updates `origin/<name>`, never the local `<name>`, and in Setu's bare repos nothing
/// else does either: `--from main` would branch from wherever local `main` stopped. When the local
/// branch has nothing that `origin/<name>` lacks, use `origin/<name>` (all of it, and newer). A
/// local branch with commits of its own, or with no `origin/<name>`, is used as named.
fn prefer_remote(repo: &Path, name: String) -> Result<String> {
    let has = |r: &str| git_probe(repo, &["show-ref", "--verify", "--quiet", r]);
    let (local, remote) = (format!("refs/heads/{name}"), format!("refs/remotes/origin/{name}"));
    if has(&local)? && has(&remote)? && git_probe(repo, &["merge-base", "--is-ancestor", &local, &remote])? {
        return Ok(format!("origin/{name}"));
    }
    Ok(name)
}

/// Base for `new`: explicit `from`, else `[worktree] base`, else origin/staging if it exists,
/// else origin/<default branch>. The result must resolve to a commit. A local branch name that
/// `origin/<name>` has moved past resolves to `origin/<name>` (see `prefer_remote`).
pub fn resolve_base(repo: &Path, cfg: &WorktreeCfg, from: Option<&str>) -> Result<String> {
    let verify = |r: &str| git_probe(repo, &["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{r}^{{commit}}")]);
    let explicit = from.map(str::to_string).or_else(|| cfg.base.clone());
    if let Some(b) = explicit {
        valid_ref_arg("base", &b)?;
        if !verify(&b)? {
            bail!("base {b} does not resolve to a commit (did the fetch get it?)");
        }
        return prefer_remote(repo, b);
    }
    if verify("refs/remotes/origin/staging")? {
        return Ok("origin/staging".into());
    }
    let default = match git(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"], GIT_QUICK) {
        Ok(o) => Some(o.text().trim().to_string()),
        Err(ExecError::Failed { .. }) => None,
        Err(e) => bail!("git symbolic-ref: {e}"),
    };
    let candidates: Vec<String> = default
        .into_iter()
        .chain(git(repo, &["symbolic-ref", "--short", "HEAD"], GIT_QUICK).ok().map(|o| format!("origin/{}", o.text().trim())))
        .chain(["origin/main".to_string(), "origin/master".to_string()])
        .collect();
    for c in candidates {
        if valid_ref_arg("base", &c).is_ok() && verify(&format!("refs/remotes/{c}"))? {
            return Ok(c);
        }
    }
    bail!("no base found: origin/staging and the default branch are both missing. Fetch the repo, or set [worktree] base / pass --from")
}

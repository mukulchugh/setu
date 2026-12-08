//! Git maintenance herds: when many agents fetch one repo at once, each fetch can start git's
//! automatic maintenance in the background (`git maintenance run --auto --detach`, or
//! `git gc --auto`), and git does not stop the second one while the first runs. Dozens then
//! rewrite the same pack files together. Setu stops this two ways:
//!
//! - It owns maintenance for the repos it manages: it sets `maintenance.auto=false` and
//!   `gc.auto=0` in each repo's config (recording what was there, so turning the setting off
//!   restores it), and runs one `git maintenance run --auto` per repo itself, one repo at a time
//!   (`daemon/git_cmds.rs`).
//! - It contains a herd that starts anyway (a repo whose keys a user set back, a fetch from a
//!   tool that passes its own config): of the automatic maintenance runs working on one managed
//!   repo, the oldest is kept and the rest are stopped with SIGTERM, each with its repack and
//!   pack-objects children. A manual `git gc` or `git repack`, anything Setu started itself, and
//!   any repo Setu does not manage are never touched.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// One process, as much of it as herd detection needs.
#[derive(Debug, Clone, PartialEq)]
pub struct GitProc {
    pub pid: i32,
    pub ppid: i32,
    pub start_us: u64,
    /// The executable's file name (`git`).
    pub exe: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

/// `git maintenance run ... --auto` or `git gc ... --auto`: maintenance git started on its own
/// after another command. Manual runs (no `--auto`) are the user's and never match.
pub fn is_auto_maintenance(exe: &str, args: &[String]) -> bool {
    if exe != "git" {
        return false;
    }
    let words: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let auto = words.contains(&"--auto");
    let maintenance_run = words.windows(2).any(|w| w == ["maintenance", "run"]);
    let gc = words.contains(&"gc");
    auto && (maintenance_run || gc)
}

/// Automatic maintenance runs on one repo, beyond the one kept.
#[derive(Debug, Clone, PartialEq)]
pub struct Herd {
    pub repo: PathBuf,
    /// The oldest run: left to finish.
    pub keep: i32,
    /// The others, as (pid, start) so a reused pid is never signalled.
    pub stop: Vec<(i32, u64)>,
}

/// Group automatic maintenance runs by the repo they work on and pick the extras to stop.
/// `repo_of` maps a working directory to the managed repo it belongs to (the repo itself, or one
/// of its worktrees); None means unmanaged, and such runs are left alone. Anything descended
/// from `own_pid` (Setu's own maintenance pass) is never part of a herd.
pub fn herds(procs: &[GitProc], repo_of: &dyn Fn(&Path) -> Option<PathBuf>, own_pid: i32) -> Vec<Herd> {
    let parent: HashMap<i32, i32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    let descends_from_own = |pid: i32| {
        let mut cur = pid;
        for _ in 0..64 {
            if cur == own_pid {
                return true;
            }
            match parent.get(&cur) {
                Some(&up) if up > 1 => cur = up,
                _ => return false,
            }
        }
        false
    };
    let mut by_repo: BTreeMap<PathBuf, Vec<&GitProc>> = BTreeMap::new();
    for p in procs {
        if !is_auto_maintenance(&p.exe, &p.args) || descends_from_own(p.pid) {
            continue;
        }
        // A maintenance run started by another one (git gc under maintenance) is part of it.
        if parent.get(&p.pid).is_some_and(|pp| procs.iter().any(|q| q.pid == *pp && is_auto_maintenance(&q.exe, &q.args))) {
            continue;
        }
        let Some(repo) = p.cwd.as_deref().and_then(repo_of) else { continue };
        by_repo.entry(repo).or_default().push(p);
    }
    by_repo
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(repo, mut v)| {
            v.sort_by_key(|p| (p.start_us, p.pid));
            Herd { repo, keep: v[0].pid, stop: v[1..].iter().map(|p| (p.pid, p.start_us)).collect() }
        })
        .collect()
}

/// Maps a working directory to the managed repo it works on: the repo's own directory, or a
/// worktree of it. Paths are canonical. The deepest known folder wins; a folder Setu does not
/// know is resolved through its worktree's `.git` file (`gitdir: <repo>/worktrees/<name>`), so
/// a worktree made with plain `git worktree add` still maps to its repo.
pub fn repo_resolver(repos: &[PathBuf], worktrees: &[(PathBuf, PathBuf)]) -> impl Fn(&Path) -> Option<PathBuf> {
    let mut index: HashMap<PathBuf, PathBuf> = HashMap::new();
    for r in repos {
        index.insert(r.clone(), r.clone());
    }
    for (wt, repo) in worktrees {
        index.entry(wt.clone()).or_insert_with(|| repo.clone());
    }
    let managed: Vec<PathBuf> = repos.to_vec();
    move |dir: &Path| {
        dir.ancestors().find_map(|a| index.get(a).cloned()).or_else(|| {
            let common = dir.ancestors().find_map(|a| common_dir_of_worktree(a))?;
            managed.iter().find(|r| **r == common).cloned()
        })
    }
}

/// The repo a worktree belongs to, from its `.git` file (`gitdir: <repo>/worktrees/<name>`).
/// None when `dir` holds no such file.
pub fn common_dir_of_worktree(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join(".git")).ok()?;
    let gitdir = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    let gitdir = if gitdir.is_absolute() { gitdir } else { dir.join(gitdir) };
    // <common>/worktrees/<name>
    let parent = gitdir.parent()?;
    if parent.file_name()? != "worktrees" {
        return None;
    }
    let common = parent.parent()?;
    Some(common.canonicalize().unwrap_or_else(|_| common.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    const MAINT: &[&str] = &["/usr/libexec/git-core/git", "maintenance", "run", "--auto", "--quiet", "--detach"];

    fn gp(pid: i32, ppid: i32, start: u64, args: &[&str], cwd: &str) -> GitProc {
        GitProc { pid, ppid, start_us: start, exe: "git".into(), args: a(args), cwd: Some(PathBuf::from(cwd)) }
    }

    fn resolver() -> impl Fn(&Path) -> Option<PathBuf> {
        repo_resolver(&[PathBuf::from("/w/app.git")], &[(PathBuf::from("/w/app/feat-a"), PathBuf::from("/w/app.git"))])
    }

    #[test]
    fn only_automatic_maintenance_matches() {
        assert!(is_auto_maintenance("git", &a(MAINT)));
        assert!(is_auto_maintenance("git", &a(&["git", "gc", "--auto", "--quiet"])));
        assert!(is_auto_maintenance("git", &a(&["git", "-c", "x=y", "maintenance", "run", "--auto"])));
        assert!(!is_auto_maintenance("git", &a(&["git", "gc"])), "a manual gc is the user's");
        assert!(!is_auto_maintenance("git", &a(&["git", "repack", "-d"])), "a manual repack is the user's");
        assert!(!is_auto_maintenance("git", &a(&["git", "maintenance", "run", "--task=gc"])));
        assert!(!is_auto_maintenance("git", &a(&["git", "fetch", "--auto"])));
        assert!(!is_auto_maintenance("node", &a(&["node", "maintenance", "run", "--auto"])));
    }

    #[test]
    fn a_herd_keeps_the_oldest_and_stops_the_rest_across_repo_and_worktrees() {
        let procs = vec![
            gp(30, 1, 300, MAINT, "/w/app/feat-a"),
            gp(10, 1, 100, MAINT, "/w/app.git"),
            gp(20, 1, 200, MAINT, "/w/app.git"),
            // Their repack children are not herds of their own.
            gp(11, 10, 110, &["git", "repack", "-d", "-l"], "/w/app.git"),
            gp(31, 30, 310, &["git", "repack", "-d", "-l"], "/w/app/feat-a"),
        ];
        let h = herds(&procs, &resolver(), 9999);
        assert_eq!(h, vec![Herd { repo: PathBuf::from("/w/app.git"), keep: 10, stop: vec![(20, 200), (30, 300)] }]);
    }

    #[test]
    fn one_run_unmanaged_repos_manual_runs_and_our_own_are_left_alone() {
        let r = resolver();
        assert!(herds(&[gp(10, 1, 100, MAINT, "/w/app.git")], &r, 9999).is_empty(), "one run is no herd");
        let other = vec![gp(10, 1, 100, MAINT, "/elsewhere/x.git"), gp(11, 1, 101, MAINT, "/elsewhere/x.git")];
        assert!(herds(&other, &r, 9999).is_empty(), "an unmanaged repo is not Setu's to touch");
        let manual = vec![gp(10, 1, 100, &["git", "gc"], "/w/app.git"), gp(11, 1, 101, MAINT, "/w/app.git")];
        assert!(herds(&manual, &r, 9999).is_empty(), "a manual gc does not count toward a herd, and is never stopped");
        let ours = vec![gp(50, 9999, 100, MAINT, "/w/app.git"), gp(51, 1, 101, MAINT, "/w/app.git")];
        assert!(herds(&ours, &r, 9999).is_empty(), "Setu's own pass is never part of a herd");
        let gc_under_maint = vec![gp(10, 1, 100, MAINT, "/w/app.git"), gp(12, 10, 120, &["git", "gc", "--auto"], "/w/app.git")];
        assert!(herds(&gc_under_maint, &r, 9999).is_empty(), "a gc started by a maintenance run is part of it");
    }

    #[test]
    fn an_unregistered_worktree_maps_through_its_git_file() {
        let d = std::env::temp_dir().join(format!("setu-githerd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let repo = d.join("app.git");
        std::fs::create_dir_all(repo.join("worktrees/wt1")).unwrap();
        let wt = d.join("loose/wt1");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", repo.join("worktrees/wt1").display())).unwrap();
        let repo = repo.canonicalize().unwrap();
        let r = repo_resolver(std::slice::from_ref(&repo), &[]);
        assert_eq!(r(&wt.canonicalize().unwrap().join("src")), Some(repo.clone()));
        // A worktree of a repo Setu does not manage stays unmanaged.
        let other = repo_resolver(&[d.join("else.git")], &[]);
        assert_eq!(other(&wt.join("src")), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_deepest_known_folder_decides_the_repo() {
        let r = repo_resolver(&[PathBuf::from("/w/app.git"), PathBuf::from("/w/lib.git")], &[(PathBuf::from("/w/app.git/wt/nested"), PathBuf::from("/w/lib.git"))]);
        assert_eq!(r(Path::new("/w/app.git/objects")), Some(PathBuf::from("/w/app.git")));
        assert_eq!(r(Path::new("/w/app.git/wt/nested/src")), Some(PathBuf::from("/w/lib.git")));
        assert_eq!(r(Path::new("/w/other")), None);
    }
}

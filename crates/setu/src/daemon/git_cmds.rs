//! Git maintenance for the repos Setu manages (`githerd.rs` explains why): owning the two config
//! keys, the serial maintenance pass, and stopping herds.

use super::*;
use crate::githerd;

/// The keys Setu sets when it owns a repo's maintenance, and the value it sets.
const OWNED_KEYS: &[(&str, &str)] = &[("maintenance.auto", "false"), ("gc.auto", "0")];
const META_PRIOR: &str = "git_maintenance_owned:";
const META_LAST: &str = "git_maintenance_last:";
/// A pass skipped for load this long runs anyway, or a busy machine's repos are never packed.
const SKIP_AT_MOST_SECS: u64 = 86_400;
/// One repo's pass may take this long (a large repo's repack).
const PASS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

fn meta_get(db: &Db, key: &str) -> Result<Option<String>> {
    db.with(|c| Ok(c.query("SELECT value FROM meta WHERE key = ?1", db::params![key.to_string()], |r| Ok(r.get::<String>(0)?))?.into_iter().next()))
}

fn meta_put(db: &Db, key: &str, value: Option<&str>) -> Result<()> {
    db.tx(|c| {
        c.execute("DELETE FROM meta WHERE key = ?1", db::params![key.to_string()])?;
        if let Some(v) = value {
            c.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", db::params![key.to_string(), v.to_string()])?;
        }
        Ok(())
    })
}

/// A key's value in the repo's own config, None when unset there.
fn local_value(repo: &Path, key: &str) -> Result<Option<String>> {
    const UNSET: &str = "\u{1}unset";
    let out = worktree::git(repo, &["config", "--local", "--default", UNSET, "--get", key], crate::settings::git_quick_timeout()).map_err(|e| anyhow!("reading {key}: {e}"))?;
    let v = out.text().trim().to_string();
    Ok((v != UNSET).then_some(v))
}

fn set_local(repo: &Path, key: &str, value: Option<&str>) -> Result<()> {
    let args: Vec<&str> = match value {
        Some(v) => vec!["config", "--local", key, v],
        None => vec!["config", "--local", "--unset", key],
    };
    worktree::git(repo, &args, crate::settings::git_quick_timeout()).map(|_| ()).map_err(|e| anyhow!("setting {key}: {e}"))
}

/// `git count-objects -v`: (loose objects, packs).
fn object_counts(repo: &Path) -> Option<(u64, u64)> {
    let out = worktree::git(repo, &["count-objects", "-v"], crate::settings::git_quick_timeout()).ok()?;
    let text = out.text();
    let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.trim().parse::<u64>().ok());
    Some((field("count:")?, field("packs:")?))
}

impl Daemon {
    /// Every managed repo, canonical, once.
    fn managed_repos(&self) -> Vec<PathBuf> {
        let configs = self.lock().configs.clone();
        let mut repos: Vec<PathBuf> = configs.iter().map(|c| c.repo.canonicalize().unwrap_or_else(|_| c.repo.clone())).collect();
        repos.sort();
        repos.dedup();
        repos
    }

    /// With `git.own_maintenance` on: set the two keys in every managed repo where they are
    /// unset, recording which ones Setu set. Off: put back what Setu set (only keys still holding
    /// Setu's value). A key a user set is never changed; doctor reports it. Each key is handled on
    /// its own, so one failure (git's config lock held by another git) does not stop the rest;
    /// the record is cleared only when every key is done. Returns the changes and whether
    /// anything failed, so the caller can try again. Blocking.
    pub fn reconcile_git_maintenance(&self) -> (Vec<Value>, bool) {
        let own = crate::settings::git_own_maintenance();
        let mut changes = Vec::new();
        let mut failed = false;
        for repo in self.managed_repos() {
            let meta_key = format!("{META_PRIOR}{}", repo.display());
            let recorded: Vec<String> = match meta_get(&self.db, &meta_key) {
                Ok(r) => r.map(|r| r.split(',').filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default(),
                Err(e) => {
                    eprintln!("setu: git maintenance record for {}: {e:#}", repo.display());
                    failed = true;
                    continue;
                }
            };
            let mut done = Vec::new();
            if own {
                let mut set_now = recorded.clone();
                for (key, value) in OWNED_KEYS {
                    let mut step = || -> Result<bool> {
                        if local_value(&repo, key)?.is_some() {
                            return Ok(false);
                        }
                        // Record before changing, so a crash in between never loses track.
                        if !set_now.iter().any(|k| k == key) {
                            set_now.push((*key).to_string());
                            meta_put(&self.db, &meta_key, Some(&set_now.join(",")))?;
                        }
                        set_local(&repo, key, Some(value))?;
                        Ok(true)
                    };
                    match step() {
                        Ok(true) => done.push(*key),
                        Ok(false) => {}
                        Err(e) => {
                            eprintln!("setu: git maintenance config for {}: {e:#}", repo.display());
                            failed = true;
                        }
                    }
                }
                if !done.is_empty() {
                    changes.push(json!({ "repo": repo, "set": done }));
                }
            } else if !recorded.is_empty() {
                let mut left = Vec::new();
                for key in &recorded {
                    let ours = OWNED_KEYS.iter().find(|(k, _)| k == key).map(|(_, v)| *v);
                    let step = || -> Result<bool> {
                        if ours.is_some() && local_value(&repo, key)?.as_deref() == ours {
                            set_local(&repo, key, None)?;
                            return Ok(true);
                        }
                        Ok(false)
                    };
                    match step() {
                        Ok(true) => done.push(key.as_str()),
                        Ok(false) => {}
                        Err(e) => {
                            eprintln!("setu: git maintenance config for {}: {e:#}", repo.display());
                            failed = true;
                            left.push(key.clone());
                        }
                    }
                }
                let kept = if left.is_empty() { None } else { Some(left.join(",")) };
                if let Err(e) = meta_put(&self.db, &meta_key, kept.as_deref()) {
                    eprintln!("setu: git maintenance record for {}: {e:#}", repo.display());
                    failed = true;
                }
                changes.push(json!({ "repo": repo, "unset": done }));
            }
        }
        for v in &changes {
            let op = if own { "git-own-maintenance" } else { "git-release-maintenance" };
            db::record(db::Event { ts: disk::now_secs(), actor: Some("system".into()), client: None, kind: "worktree", op: op.into(), run_key: None, scope: None, name: None, detail: v.clone() });
        }
        (changes, failed)
    }

    /// One `git maintenance run --auto` per managed repo whose automatic maintenance is off,
    /// one repo at a time. Skipped under memory pressure or while heavy jobs run, unless `force`
    /// or the repo has gone a day without a pass. Blocking; callers run it at background priority.
    pub fn git_maintenance_pass(&self, force: bool) -> Vec<Value> {
        let busy = {
            let mem = crate::heavy::mem_state();
            let pressure = mem.level.is_some_and(|l| l != 1);
            let heavy = crate::heavy::holders(&crate::heavy::slots_dir(), crate::globalcfg::GlobalConfig::load().map(|c| c.heavy.slots.max(1)).unwrap_or(2)).map(|h| !h.is_empty()).unwrap_or(false);
            pressure || heavy
        };
        let now = disk::now_secs();
        let mut out = Vec::new();
        for repo in self.managed_repos() {
            // Git maintains a repo whose automatic maintenance is on by itself.
            if local_value(&repo, "maintenance.auto").ok().flatten().as_deref() != Some("false") {
                continue;
            }
            let last_key = format!("{META_LAST}{}", repo.display());
            let last = meta_get(&self.db, &last_key).ok().flatten().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            if busy && !force && now.saturating_sub(last) < SKIP_AT_MOST_SECS {
                out.push(json!({ "repo": repo, "skipped": "memory pressure or heavy jobs running" }));
                continue;
            }
            let before = object_counts(&repo);
            let started = std::time::Instant::now();
            let ran = worktree::git(&repo, &["maintenance", "run", "--auto"], PASS_TIMEOUT);
            let after = object_counts(&repo);
            let secs = started.elapsed().as_secs_f64();
            let v = match ran {
                Ok(_) => {
                    let _ = meta_put(&self.db, &last_key, Some(&now.to_string()));
                    json!({ "repo": repo, "seconds": secs, "loose_before": before.map(|b| b.0), "loose_after": after.map(|a| a.0), "packs_before": before.map(|b| b.1), "packs_after": after.map(|a| a.1) })
                }
                Err(e) => json!({ "repo": repo, "seconds": secs, "error": e.to_string() }),
            };
            db::record(db::Event { ts: now, actor: Some("system".into()), client: None, kind: "worktree", op: "git-maintenance".into(), run_key: None, scope: None, name: None, detail: v.clone() });
            out.push(v);
        }
        out
    }

    /// Stop the extra automatic maintenance runs on each managed repo (see `githerd::herds`):
    /// SIGTERM to each extra run and everything under it, listed before any signal is sent, and
    /// only if the pid still has the start time it was chosen with. Reads the process table with
    /// libproc only; spawns nothing. Blocking.
    pub fn contain_git_herds(&self) -> Vec<Value> {
        self.git_herds(true)
    }

    /// The herds on managed repos now; with `stop`, stop them (see `contain_git_herds`).
    pub fn git_herds(&self, stop: bool) -> Vec<Value> {
        let repos = self.managed_repos();
        let worktrees: Vec<(PathBuf, PathBuf)> = {
            let inner = self.lock();
            let repo_of: HashMap<&str, &PathBuf> = inner.configs.iter().map(|c| (c.project.as_str(), &c.repo)).collect();
            inner
                .state
                .runs
                .values()
                .filter_map(|r| repo_of.get(r.spec.id.project.as_str()).map(|repo| (r.spec.worktree.clone(), (*repo).clone())))
                .collect()
        };
        let worktrees: Vec<(PathBuf, PathBuf)> = worktrees.into_iter().map(|(w, r)| (w.canonicalize().unwrap_or(w), r.canonicalize().unwrap_or(r))).collect();
        let resolve = githerd::repo_resolver(&repos, &worktrees);
        let procs: Vec<githerd::GitProc> = procinfo::all_pids()
            .into_iter()
            .filter(|p| *p > 1)
            .filter(|p| procinfo::exe_name(*p).as_deref() == Some("git"))
            .filter_map(|pid| {
                let id = procinfo::ident(pid)?;
                Some(githerd::GitProc { pid, ppid: id.ppid, start_us: id.start, exe: "git".into(), args: procinfo::args(pid).unwrap_or_default(), cwd: procinfo::cwd(pid) })
            })
            .collect();
        let mut out = Vec::new();
        for herd in githerd::herds(&procs, &resolve, std::process::id() as i32) {
            if !stop {
                out.push(json!({ "repo": herd.repo, "keep": herd.keep, "extra_runs": herd.stop.iter().map(|s| s.0).collect::<Vec<_>>() }));
                continue;
            }
            // The whole subtree first: stopping a parent first would orphan its packers.
            let mut targets: Vec<i32> = Vec::new();
            for (pid, start) in &herd.stop {
                if procinfo::ident(*pid).map(|i| i.start) != Some(*start) {
                    continue;
                }
                targets.extend(procinfo::descendants(*pid));
            }
            targets.retain(|p| *p > 1 && *p != std::process::id() as i32);
            targets.sort_unstable();
            targets.dedup();
            for p in &targets {
                // SAFETY: plain kill(2) on a pid > 1 just read from the process table.
                unsafe { libc::kill(*p, libc::SIGTERM) };
            }
            let v = json!({ "repo": herd.repo, "kept": herd.keep, "stopped_runs": herd.stop.len(), "stopped_processes": targets.len() });
            eprintln!("setu: stopped {} extra git maintenance run(s) on {} (kept pid {})", herd.stop.len(), herd.repo.display(), herd.keep);
            db::record(db::Event { ts: disk::now_secs(), actor: Some("system".into()), client: None, kind: "worktree", op: "git-herd-stopped".into(), run_key: None, scope: None, name: None, detail: v.clone() });
            out.push(v);
        }
        out
    }
}

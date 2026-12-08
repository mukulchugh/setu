//! `setu new`: creating a worktree, linking and copying declared files, setup steps, and adoption patterns.

use super::*;

#[derive(Debug, Clone, Serialize)]
pub struct StepResult {
    pub name: String,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewOutcome {
    pub path: PathBuf,
    pub run: String,
    pub branch: String,
    pub base: String,
    pub warnings: Vec<String>,
    pub setup: Vec<StepResult>,
    pub setup_log: Option<PathBuf>,
}

pub(super) fn rel_ok(p: &str) -> Result<()> {
    crate::config::validate_disk_path(p)
}

/// Add `/<path>` lines to the repo's info/exclude (idempotent), so Setu's own symlinks never
/// make a worktree look dirty.
pub fn ensure_excludes(repo: &Path, rels: &[String]) -> Result<()> {
    if rels.is_empty() {
        return Ok(());
    }
    let common = git_ok(repo, &["rev-parse", "--git-common-dir"])?.text();
    let common = PathBuf::from(common.trim());
    let common = if common.is_absolute() { common } else { repo.join(common) };
    let file = common.join("info/exclude");
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    let have: BTreeSet<&str> = current.lines().collect();
    let missing: Vec<String> = rels.iter().map(|r| format!("/{r}")).filter(|l| !have.contains(l.as_str())).collect();
    if missing.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(file.parent().ok_or_else(|| anyhow!("bad exclude path"))?)?;
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&missing.join("\n"));
    text.push('\n');
    std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))
}

/// Symlink the declared paths from the main worktree. Missing sources and existing targets are
/// skipped with a warning; nothing is ever overwritten.
pub fn link_files(cfg: &ProjectConfig, wt: &Path) -> Result<Vec<String>> {
    ensure_excludes(&cfg.repo, &cfg.worktree.exclude)?;
    let mut warnings = Vec::new();
    if cfg.worktree.link.is_empty() {
        return Ok(warnings);
    }
    let main = main_dir(cfg);
    if !main.is_dir() {
        warnings.push(format!("no main worktree at {}; linked files skipped", main.display()));
        return Ok(warnings);
    }
    ensure_excludes(&cfg.repo, &cfg.worktree.link)?;
    for rel in &cfg.worktree.link {
        rel_ok(rel)?;
        let src = main.join(rel);
        let dst = wt.join(rel);
        if std::fs::symlink_metadata(&src).is_err() {
            warnings.push(format!("link {rel}: not present in the main worktree"));
            continue;
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            warnings.push(format!("link {rel}: already exists in the new worktree; left alone"));
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(&src, &dst).with_context(|| format!("linking {rel}"))?;
    }
    Ok(warnings)
}

pub(super) fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Ok(()); // never follow or copy links
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else if !dst.exists() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// Copy declared files from the main worktree. Only git-ignored sources are copied (a tracked
/// file already arrived with the checkout); existing targets are kept.
pub fn copy_files(cfg: &ProjectConfig, wt: &Path) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    if cfg.worktree.copy.is_empty() {
        return Ok(warnings);
    }
    let main = main_dir(cfg);
    if !main.is_dir() {
        warnings.push(format!("no main worktree at {}; copied files skipped", main.display()));
        return Ok(warnings);
    }
    for rel in &cfg.worktree.copy {
        rel_ok(rel)?;
        let src = main.join(rel);
        if std::fs::symlink_metadata(&src).is_err() {
            warnings.push(format!("copy {rel}: not present in the main worktree"));
            continue;
        }
        if !git_probe(&main, &["check-ignore", "-q", "--", rel])? {
            warnings.push(format!("copy {rel}: not git-ignored in the main worktree; skipped (only ignored files are copied)"));
            continue;
        }
        let dst = wt.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        copy_tree(&src, &dst).with_context(|| format!("copying {rel}"))?;
    }
    Ok(warnings)
}

/// Run the setup steps in order in `wt`; stdout and stderr of each go to `log` (never into a
/// reply, so they cannot bypass log redaction). Stops at the first failing step.
pub fn run_steps(steps: &[SetupStep], wt: &Path, env: &BTreeMap<String, String>, log: &Path) -> Result<Vec<StepResult>> {
    use std::io::Write;
    let mut results = Vec::new();
    if steps.is_empty() {
        return Ok(results);
    }
    if let Some(dir) = log.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut logf = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(log)?;
    let _ = std::fs::set_permissions(log, std::fs::Permissions::from_mode(0o600));
    let mut env = env.clone();
    if !env.contains_key("PATH") {
        if let Some(p) = crate::globalcfg::login_path() {
            env.insert("PATH".into(), p);
        }
    }
    for st in steps {
        writeln!(logf, "[setu] {} setup {}: {}", crate::env::rfc3339_now(), st.name, st.run)?;
        let mut cmd = Command::new("/bin/sh");
        for (k, _) in std::env::vars_os() {
            let k = k.to_string_lossy().to_string();
            if crate::supervisor::LEAKY_ENV.contains(&k.as_str()) || crate::supervisor::LEAKY_PREFIXES.iter().any(|p| k.starts_with(p)) {
                cmd.env_remove(&k);
            }
        }
        cmd.arg("-c").arg(&st.run).current_dir(wt).envs(&env);
        // Output goes straight to the log file, not through a pipe.
        cmd.stdin(Stdio::null()).stdout(Stdio::from(logf.try_clone()?)).stderr(Stdio::from(logf.try_clone()?)).process_group(0);
        let mut child = cmd.spawn().with_context(|| format!("starting setup step {}", st.name))?;
        let deadline = Instant::now() + crate::settings::setup_step_timeout();
        let ok = loop {
            match child.try_wait()? {
                Some(s) => break s.success(),
                None if Instant::now() >= deadline => {
                    // SAFETY: killpg on the group created above.
                    unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
                    let _ = child.wait();
                    let _ = writeln!(logf, "[setu] setup {} timed out", st.name);
                    break false;
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let _ = writeln!(logf, "[setu] setup {} {}", st.name, if ok { "ok" } else { "FAILED" });
        results.push(StepResult { name: st.name.clone(), ok });
        if !ok {
            bail!("setup step {:?} failed; see {}", st.name, log.display());
        }
    }
    Ok(results)
}

/// Create `<project dir>/<branch>` as a new worktree. `existing_runs` are `project/run` keys the
/// daemon already knows. `env_for` registers the run and returns its env for the setup steps.
pub fn create(
    cfg: &ProjectConfig,
    branch: &str,
    from: Option<&str>,
    existing_runs: &BTreeSet<String>,
    ops: &Db,
    log_dir: &Path,
    env_for: impl FnOnce(&Path, &str) -> Result<BTreeMap<String, String>>,
) -> Result<NewOutcome> {
    let repo = cfg.repo.as_path();
    validate_branch(repo, branch)?;
    if let Some(f) = from {
        valid_ref_arg("base", f)?;
    }
    let pdir = canon(&naming::project_dir(repo));
    let path = pdir.join(branch);
    let run = naming::run_name(&pdir, &path);
    if run == "main" {
        bail!("{branch:?} would be the main worktree's slot; pick another branch name");
    }
    let key = format!("{}/{run}", cfg.project);
    if pending_removal(ops, &key) {
        bail!("a removal of {key} is pending; retry `setu rm {key}` first");
    }
    if existing_runs.contains(&key) {
        bail!("run {key} already exists; use `setu up` for it");
    }
    if std::fs::symlink_metadata(&path).is_ok() {
        bail!("{} already exists", path.display());
    }
    git(repo, &["fetch", "--all", "--prune", "--quiet"], crate::settings::git_timeout()).map_err(|e| anyhow!("fetch failed, refusing to branch from a stale base: {e}"))?;
    for (p, b) in worktree_entries(repo)? {
        if b.as_deref() == Some(branch) {
            bail!("branch {branch} is already checked out at {}; use `setu up` there", p.display());
        }
        if naming::run_name(&pdir, &p) == run {
            bail!("run name {run} is already used by {}", p.display());
        }
    }
    let probe_dir = pdir.ancestors().find(|a| a.exists()).unwrap_or(Path::new("/")).to_path_buf();
    let floor = cfg.worktree.min_free.unwrap_or(crate::settings::min_free());
    let free = disk::free_bytes(&probe_dir);
    if free < floor {
        bail!("only {} free on the volume; creating a worktree needs at least {} (set [worktree] min_free to change)", disk::human_bytes(free), disk::human_bytes(floor));
    }
    if git_probe(repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])? {
        bail!("branch {branch} already exists; `setu restore` brings back a removed worktree, or pick another name");
    }
    let remote_branch = format!("refs/remotes/origin/{branch}");
    let tracks_remote = from.is_none() && cfg.worktree.base.is_none() && git_probe(repo, &["show-ref", "--verify", "--quiet", &remote_branch])?;
    let base = if tracks_remote { format!("origin/{branch}") } else { resolve_base(repo, &cfg.worktree, from)? };
    let path_s = path.to_string_lossy().into_owned();
    let track = if tracks_remote { "--track" } else { "--no-track" };
    git(repo, &["worktree", "add", track, "-b", branch, "--", &path_s, &base], crate::settings::git_timeout()).map_err(|e| anyhow!("git worktree add: {e}"))?;
    // The fork point lets auto-removal tell "merged" from "never had a commit of its own".
    if let Ok(h) = git(&path, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()) {
        let _ = git(repo, &["config", "--local", &format!("branch.{branch}.setu-fork"), h.text().trim()], crate::settings::git_quick_timeout());
    }
    let after = |e: anyhow::Error| e.context(format!("the worktree was created at {} but the next step failed; it is kept", path.display()));
    let mut warnings = link_files(cfg, &path).map_err(after)?;
    warnings.extend(copy_files(cfg, &path).map_err(after)?);
    let (mut setup, mut setup_log) = (Vec::new(), None);
    let env = env_for(&path, &run).map_err(after)?;
    if !cfg.setup_steps.is_empty() {
        let log = log_dir.join(&cfg.project).join(&run).join("setup.log");
        setup = run_steps(&cfg.setup_steps, &path, &env, &log).map_err(after)?;
        setup_log = Some(log);
    }
    Ok(NewOutcome { path: canon(&path), run, branch: branch.to_string(), base, warnings, setup, setup_log })
}

/// One segment against a pattern segment with `*` (any run) and `?` (one character).
pub(super) fn seg_match(pat: &[char], s: &[char]) -> bool {
    match (pat.first(), s.first()) {
        (None, None) => true,
        (Some('*'), _) => seg_match(&pat[1..], s) || (!s.is_empty() && seg_match(pat, &s[1..])),
        (Some('?'), Some(_)) => seg_match(&pat[1..], &s[1..]),
        (Some(a), Some(b)) if a == b => seg_match(&pat[1..], &s[1..]),
        _ => false,
    }
}

/// Expand `~` and resolve the literal prefix (before the first wildcard) through links, so
/// `/tmp/x-*` matches the `/private/tmp/x-1` that git and canonical paths report on macOS.
pub(super) fn expand_pattern(p: &str) -> PathBuf {
    let full = paths::expand(p);
    let comps: Vec<_> = full.components().collect();
    let lit = comps.iter().take_while(|c| !c.as_os_str().to_string_lossy().contains(['*', '?'])).count();
    let prefix: PathBuf = comps[..lit].iter().collect();
    let mut out = prefix.canonicalize().unwrap_or(prefix);
    for c in &comps[lit..] {
        out.push(c);
    }
    out
}

/// Does `path` match any of the patterns, segment by segment?
pub fn path_matches(patterns: &[String], path: &Path) -> bool {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let got: Vec<Vec<char>> = path.components().map(|c| c.as_os_str().to_string_lossy().chars().collect()).collect();
    patterns.iter().any(|p| {
        let want: Vec<Vec<char>> = expand_pattern(p).components().map(|c| c.as_os_str().to_string_lossy().chars().collect()).collect();
        want.len() == got.len() && want.iter().zip(&got).all(|(w, g)| seg_match(w, g))
    })
}

/// Verify `path` is a worktree of the project's repo; returns its canonical path and run name.
/// Installs nothing and changes nothing.
pub fn adopt_check(cfg: &ProjectConfig, path: &Path) -> Result<(PathBuf, String)> {
    let want = path.canonicalize().with_context(|| format!("resolving {}", path.display()))?;
    let entries = worktree_entries(&cfg.repo)?;
    let hit = entries.iter().map(|(p, _)| canon(p)).find(|p| *p == want).ok_or_else(|| anyhow!("{} is not a worktree of {}", want.display(), cfg.project))?;
    let run = naming::run_for(cfg, &hit);
    Ok((hit, run))
}

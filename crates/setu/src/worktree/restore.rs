//! `setu restore`: bringing a removed worktree back with its archived files.

use super::*;

#[derive(Debug, Clone, Serialize)]
pub struct RestoreOutcome {
    pub path: PathBuf,
    pub run: String,
    pub branch: Option<String>,
    pub restored_from: Option<PathBuf>,
    pub warnings: Vec<String>,
}

pub(super) fn extract_archive(archive: &Path, destination: &Path) -> Result<()> {
    let mut cmd = Command::new("tar");
    // GNU tar -k errors on skipped existing members. Its skip mode preserves BSD tar's
    // intended never-overwrite outcome, without treating a skipped file as a failed restore.
    if cfg!(target_os = "linux") { cmd.arg("-xf").arg(archive).arg("--skip-old-files"); }
    else { cmd.arg("-xkf").arg(archive); }
    cmd.arg("--no-same-owner").arg("-C").arg(destination);
    exec(cmd, crate::settings::archive_timeout()).map(|_| ()).map_err(|e| anyhow!("restoring {}: {e}", archive.display()))
}

/// Recreate a removed worktree from its kept branch and put the archived files back. Setup
/// steps are not rerun (dependencies come back through the project's own install).
pub fn restore(cfg: &ProjectConfig, run: &str, ops: &Db, archive_root: &Path) -> Result<RestoreOutcome> {
    let key = format!("{}/{run}", cfg.project);
    let rec = load_op(ops, &key)?.ok_or_else(|| anyhow!("no removal record for {key}; nothing to restore"))?;
    if rec.step != Step::Done {
        bail!("the removal of {key} is not finished (at step {:?}); retry `setu rm {key}` first", rec.step);
    }
    let path = rec.worktree.clone();
    // Only the archive this removal recorded is ever restored; another removal's archive of the
    // same run name is a different checkout's data (review #17).
    let archive = rec.archive.clone().filter(|a| a.exists() && a.starts_with(archive_root));
    let members = match &archive {
        Some(a) => {
            let m = tar_members(a).ok_or_else(|| anyhow!("cannot read the archive {}; it is kept, nothing was restored", a.display()))?;
            if let Some(bad) = m.iter().find(|n| Path::new(n).is_absolute() || Path::new(n).components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))) {
                bail!("the archive {} has an unsafe member path {bad:?}; refusing to extract it", a.display());
            }
            m
        }
        None => BTreeSet::new(),
    };
    let repo = cfg.repo.as_path();
    let path_s = path.to_string_lossy().into_owned();
    let mut warnings = Vec::new();
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        // A prior restore can leave the checkout in place. Only resume against the original
        // repository's worktree and branch (or its recorded detached commit).
        let matched = meta.is_dir() && worktree_entries(repo)?.iter().any(|(wt, branch)| {
            canon(wt) == canon(&path) && branch == &rec.branch
        });
        let head_matches = rec.branch.is_some() || rec.head.as_deref().is_some_and(|want| {
            git(&path, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout()).is_ok_and(|out| out.text().trim() == want)
        });
        if archive.is_none() || !matched || !head_matches {
            bail!("{} already exists and cannot be used to resume this restore", path.display());
        }
    } else {
        let _ = git(repo, &["worktree", "prune"], crate::settings::git_quick_timeout());
        match (&rec.branch, &rec.head) {
            (Some(b), _) => {
                valid_ref_arg("branch", b)?;
                if git_probe(repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{b}")])? {
                    git(repo, &["worktree", "add", "--", &path_s, b], crate::settings::git_timeout()).map_err(|e| anyhow!("git worktree add: {e}"))?;
                } else if git_probe(repo, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/origin/{b}")])? {
                    git(repo, &["worktree", "add", "--track", "-b", b, "--", &path_s, &format!("origin/{b}")], crate::settings::git_timeout()).map_err(|e| anyhow!("git worktree add: {e}"))?;
                } else {
                    bail!("branch {b} no longer exists locally or on origin; nothing to restore from");
                }
            }
            (None, Some(h)) => {
                valid_ref_arg("commit", h)?;
                git(repo, &["worktree", "add", "--detach", "--", &path_s, h], crate::settings::git_timeout()).map_err(|e| anyhow!("git worktree add: {e}"))?;
            }
            (None, None) => bail!("the removal record has neither a branch nor a commit"),
        }
    }
    if let (Some(want), Ok(now)) = (&rec.head, git(&path, &["rev-parse", "HEAD"], crate::settings::git_quick_timeout())) {
        if now.text().trim() != want {
            warnings.push(format!("the branch moved since the removal: it was at {} and is now at {}", &want[..want.len().min(12)], &now.text().trim()[..now.text().trim().len().min(12)]));
        }
    }
    if let Some(b) = &rec.backup_ref {
        warnings.push(format!("uncommitted changes discarded by the forced removal are saved at {b}"));
    }
    warnings.extend(link_files(cfg, &path)?);
    match &archive {
        Some(a) => {
            // A member must not be written through a link (a linked file in the new worktree points into main).
            let through_link = members.iter().find(|m| {
                let mut cur = path.clone();
                let comps: Vec<_> = Path::new(m).components().collect();
                comps.iter().take(comps.len().saturating_sub(1)).any(|c| {
                    cur.push(c);
                    std::fs::symlink_metadata(&cur).is_ok_and(|md| md.file_type().is_symlink())
                })
            });
            if let Some(m) = through_link {
                bail!("the archive was not extracted: {m} would be written through a link; resolve the link and retry. Archive kept at {}", a.display());
            }
            if let Some(m) = members.iter().find(|m| std::fs::symlink_metadata(path.join(m)).is_ok_and(|md| !md.is_dir())) {
                bail!("the archive was not extracted: {m} already exists; preserve or move the existing file and retry. Archive kept at {}", a.display());
            }
            extract_archive(a, &path)?;
        }
        None => warnings.push("nothing was archived for this removal; only the branch was restored".into()),
    }
    ops.with(|c| c.execute("DELETE FROM removal_ops WHERE run_key = ?1", [key.as_str()]))?;
    Ok(RestoreOutcome { path: canon(&path), run: run.to_string(), branch: rec.branch, restored_from: archive, warnings })
}

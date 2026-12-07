//! Choosing the ignored files that exist nowhere else, and writing and checking their archive.

use super::*;

/// Ignored files that exist nowhere else: git-ignored, not under a declared `[[disk.item]]`
/// path (any kind), not under node_modules, not symlinks. Directories that merely contain a
/// declared path are expanded; other ignored directories are taken whole. Paths are relative.
pub fn irreplaceable(wt: &Path, declared: &[DiskItem]) -> Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let out = git(wt, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"], crate::settings::git_timeout()).map_err(|e| anyhow!("listing ignored files: {e}"))?;
    let tree = presets::Tree::default();
    let declared_abs: Vec<PathBuf> = declared.iter().flat_map(|i| tree.item_paths(wt, i)).collect();
    let mut result = Vec::new();
    for raw in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let rel = PathBuf::from(std::ffi::OsStr::from_bytes(raw));
        select(wt, &rel, &declared_abs, &mut result)?;
    }
    result.sort();
    Ok(result)
}

pub(super) fn select(wt: &Path, rel: &Path, declared_abs: &[PathBuf], out: &mut Vec<PathBuf>) -> Result<()> {
    // Only dependency trees are skipped. A nested `.git` is an independent repository whose local
    // history exists nowhere else, so it is archived like any other ignored data (review #5);
    // the worktree's own `.git` entry is a file that `ls-files --others` never lists.
    if rel.components().any(|c| matches!(c.as_os_str().to_str(), Some("node_modules"))) || rel == Path::new(".git") {
        return Ok(());
    }
    let abs = wt.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&abs) else { return Ok(()) };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if declared_abs.iter().any(|d| abs.starts_with(d)) {
        return Ok(());
    }
    if meta.is_dir() && has_excluded(&abs, declared_abs) {
        for e in std::fs::read_dir(&abs)? {
            select(wt, &rel.join(e?.file_name()), declared_abs, out)?;
        }
        return Ok(());
    }
    out.push(rel.to_path_buf());
    Ok(())
}

/// Does this directory contain (at any depth) a node_modules or declared path? Such paths
/// are never descended into once found, so dependency trees are not walked.
pub(super) fn has_excluded(dir: &Path, declared_abs: &[PathBuf]) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    for e in rd.flatten() {
        let p = e.path();
        if matches!(e.file_name().to_str(), Some("node_modules")) || declared_abs.iter().any(|d| p.starts_with(d)) {
            return true;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) && has_excluded(&p, declared_abs) {
            return true;
        }
    }
    false
}

/// `20261111T120000Z`-style timestamp for archive names.
pub fn compact_ts() -> String {
    crate::env::rfc3339_now().replace(['-', ':'], "")
}

pub fn archive_path(root: &Path, project: &str, run: &str, ts: &str) -> PathBuf {
    root.join(project).join(run).join(format!("{ts}.tar"))
}

/// Write `rels` (relative to `wt`) into `dest` via a temp file and rename. Mode 0600 (it holds env files).
pub fn write_archive(wt: &Path, rels: &[PathBuf], dest: &Path) -> Result<()> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    let dir = dest.parent().ok_or_else(|| anyhow!("bad archive path"))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("a.tar");
    let tmp = dir.join(format!(".{name}.tmp"));
    let list = dir.join(format!(".{name}.list"));
    let res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&list)?;
        for r in rels {
            f.write_all(r.as_os_str().as_bytes())?;
            f.write_all(&[0])?;
        }
        f.sync_all()?;
        let mut cmd = Command::new("tar");
        cmd.arg("-cf").arg(&tmp).arg("-C").arg(wt).arg("--null").arg("-T").arg(&list);
        exec(cmd, crate::settings::archive_timeout()).map_err(|e| anyhow!("tar: {e}"))?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&list);
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.with_context(|| format!("archiving to {}", dest.display()))
}

/// Newest archive for a run (names sort by timestamp).
#[cfg(test)] // only tests use it
pub fn latest_archive(root: &Path, project: &str, run: &str) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root.join(project).join(run))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "tar") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    v.sort();
    v.pop()
}

/// Total bytes and newest modification time under `path` (links are never followed; a nested
/// `.git` is counted, unlike `disk_measure`).
pub(super) fn scan(path: &Path, bytes: &mut u64, newest: &mut std::time::SystemTime) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if let Ok(m) = meta.modified() {
        *newest = (*newest).max(m);
    }
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            for e in rd.flatten() {
                scan(&e.path(), bytes, newest);
            }
        }
    } else {
        *bytes += meta.len();
    }
}

/// Members of a tar file, trailing slashes dropped; `None` when it cannot be listed.
pub(super) fn tar_members(archive: &Path) -> Option<BTreeSet<String>> {
    let mut cmd = Command::new("tar");
    cmd.arg("-tf").arg(archive);
    let out = exec(cmd, crate::settings::archive_timeout()).ok()?;
    Some(out.text().lines().map(|l| l.trim_end_matches('/').to_string()).collect())
}

/// Does `archive` list every one of `rels`?
pub(super) fn archive_lists(archive: &Path, rels: &[PathBuf]) -> bool {
    tar_members(archive).is_some_and(|m| rels.iter().all(|r| m.contains(r.to_string_lossy().trim_end_matches('/'))))
}

/// Archive the irreplaceable ignored data to `rec.archive`: size cap first, then write, then
/// read the tar back and confirm every selected path is in it before anything is deleted.
pub(super) fn make_archive(ctx: &RmCtx, rec: &mut OpRecord) -> Result<()> {
    let dest = rec.archive.clone().ok_or_else(|| anyhow!("no archive path planned"))?;
    let rels = irreplaceable(ctx.worktree, ctx.declared)?;
    rec.archived_files = rels.len();
    if rels.is_empty() {
        rec.archive = None;
        return Ok(());
    }
    let (mut bytes, mut newest) = (0u64, std::time::UNIX_EPOCH);
    for r in &rels {
        scan(&ctx.worktree.join(r), &mut bytes, &mut newest);
    }
    let cap = ctx.archive_cap.unwrap_or(crate::settings::archive_max());
    if bytes > cap {
        return Err(Refused(vec![Reason {
            code: "archive-size",
            message: format!(
                "the ignored data that would be archived is {} (cap {}); move or delete the large files, or declare them as a [[disk.item]], then retry",
                disk::human_bytes(bytes),
                disk::human_bytes(cap)
            ),
        }])
        .into());
    }
    write_archive(ctx.worktree, &rels, &dest)?;
    if !archive_lists(&dest, &rels) {
        let _ = std::fs::remove_file(&dest);
        bail!("the archive {} does not list every selected file; nothing was deleted", dest.display());
    }
    Ok(())
}

/// Just before deleting: if ignored data changed or appeared after the archive was written, or
/// the archive no longer lists everything, write a fresh archive generation (review #2).
pub(super) fn refresh_archive(ctx: &RmCtx, rec: &mut OpRecord) -> Result<()> {
    let rels = irreplaceable(ctx.worktree, ctx.declared)?;
    if rels.is_empty() {
        return Ok(());
    }
    let ok = rec.archive.as_ref().is_some_and(|a| {
        let Ok(am) = std::fs::metadata(a).and_then(|m| m.modified()) else { return false };
        let (mut b, mut newest) = (0u64, std::time::UNIX_EPOCH);
        for r in &rels {
            scan(&ctx.worktree.join(r), &mut b, &mut newest);
        }
        newest <= am && archive_lists(a, &rels)
    });
    if ok {
        return Ok(());
    }
    let mut ts = compact_ts();
    let mut dest = archive_path(ctx.archive_root, ctx.project, ctx.run, &ts);
    let mut n = 1;
    while dest.exists() {
        ts = format!("{}{n}", compact_ts());
        dest = archive_path(ctx.archive_root, ctx.project, ctx.run, &ts);
        n += 1;
    }
    rec.archive = Some(dest);
    save_op(ctx.db, rec)?;
    make_archive(ctx, rec)?;
    save_op(ctx.db, rec)
}

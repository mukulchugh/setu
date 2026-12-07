//! Pruning a shared package store on request (`setu disk prune <store>`): entries no worktree
//! uses and that nothing has written for a while. A store is never pruned automatically, and
//! only when it declares how its unused entries can be told (`prune = "bun-lockfiles"`).
//!
//! Bun's install cache holds one directory per package version, `[@scope/]name@version@@@1`
//! (a patched copy adds `_patch_hash=…`), plus an index of symlinks `[@scope/]name/version@@@1`
//! pointing at them, and `*.npm` manifests. A version is in use while any worktree's
//! `bun.lock` resolves to it. Worktrees hold their own clones of the files, so removing a cache
//! entry never breaks an installed `node_modules`; at worst a later install downloads it again.
//!
//! Unknown means keep: an unreadable lockfile, a binary `bun.lockb` without a `bun.lock`, or a
//! running install stops the prune. `apply` re-proves every condition right before each
//! deletion, removes the index symlink before the directory it points at, and never follows a
//! symlink.

use serde::Serialize;
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};


/// How often (in removed entries) a running install is looked for again during `apply`.
const BUSY_EVERY: usize = 25;

/// One package version in the store.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// `name@version`, scoped as `@scope/name@version`: what `bun.lock` names.
    pub package: String,
    /// The package directory.
    pub dir: PathBuf,
    /// The index symlink pointing at `dir`, when there is one.
    pub link: Option<PathBuf>,
    /// Last modification of `dir`, unix seconds.
    pub modified: u64,
}

/// What a prune would do now.
#[derive(Debug, Default, Serialize)]
pub struct Plan {
    pub remove: Vec<Entry>,
    /// Versions some worktree's `bun.lock` names.
    pub kept_in_use: usize,
    /// Versions written within `settings::store_min_age_secs`.
    pub kept_recent: usize,
}

/// What `apply` did.
#[derive(Debug, Default, Serialize)]
pub struct Applied {
    pub removed: usize,
    /// Entries left in place because a re-check failed (with the reason), or removal failed.
    pub kept: Vec<(PathBuf, String)>,
    /// Set when `apply` stopped early: a running install appeared.
    pub stopped: Option<String>,
}

/// Every `name@version` a `bun.lock` resolves to. Each package entry is `"key": ["name@version",
/// …]`; the first string of every such array is taken. Workspace and git specs come through too
/// (`pkg@workspace:…`); they match no cache directory, so they are harmless.
pub fn bun_lock_packages(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(i) = rest.find("\":") {
        rest = &rest[i + 2..];
        let after = rest.trim_start();
        let Some(arr) = after.strip_prefix('[') else { continue };
        let Some(s) = arr.trim_start().strip_prefix('"') else { continue };
        let Some(end) = s.find('"') else { break };
        let spec = &s[..end];
        if spec.rfind('@').is_some_and(|at| at > 0) {
            out.insert(spec.to_string());
        }
    }
    out
}

/// `name@version@@@1[_patch_hash=…]` to `(name, version)`. None for anything else (an index
/// directory, a manifest, or a layout this code does not know, which is then kept).
fn parse_entry(file: &str) -> Option<(&str, &str)> {
    let (spec, tail) = file.split_once("@@@")?;
    let digits = tail.split('_').next()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !tail[digits.len()..].is_empty() && !tail[digits.len()..].starts_with("_patch_hash=") {
        return None;
    }
    let (name, version) = spec.rsplit_once('@')?;
    (!name.is_empty() && !version.is_empty() && !name.contains('/')).then_some((name, version))
}

fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Every package version directory in a Bun cache at `root`, with its index link.
pub fn bun_entries(root: &Path) -> std::io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut scan = |dir: &Path, scope: Option<&str>| -> std::io::Result<()> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let path = e.path();
            let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
            if !md.is_dir() {
                continue; // manifests, symlinks
            }
            let file = e.file_name();
            let Some(file) = file.to_str() else { continue };
            let Some((name, version)) = parse_entry(file) else { continue };
            let package = match scope {
                Some(s) => format!("{s}/{name}@{version}"),
                None => format!("{name}@{version}"),
            };
            // `name/<what follows "name@">`, e.g. accepts/2.0.0@@@1.
            let link = dir.join(name).join(&file[name.len() + 1..]);
            let link = std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()).then_some(link);
            out.push(Entry { package, dir: path, link, modified: md.mtime().max(0) as u64 });
        }
        Ok(())
    };
    scan(root, None)?;
    for e in std::fs::read_dir(root)? {
        let e = e?;
        let file = e.file_name();
        let Some(file) = file.to_str() else { continue };
        if file.starts_with('@') && file.len() > 1 && is_real_dir(&e.path()) {
            scan(&e.path(), Some(file))?;
        }
    }
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    Ok(out)
}

/// Which entries a prune would remove now.
pub fn plan(entries: Vec<Entry>, in_use: &BTreeSet<String>, now: u64, min_age: u64) -> Plan {
    let mut plan = Plan::default();
    for e in entries {
        if in_use.contains(&e.package) {
            plan.kept_in_use += 1;
        } else if now.saturating_sub(e.modified) < min_age {
            plan.kept_recent += 1;
        } else {
            plan.remove.push(e);
        }
    }
    plan
}

/// Why `e` must stay right now, if it must: everything `plan` checked, read again.
fn recheck(root: &Path, e: &Entry, in_use: &BTreeSet<String>, now: u64, min_age: u64) -> Option<String> {
    let parent = e.dir.parent()?;
    let inside = parent == root || (parent.parent() == Some(root) && parent.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.starts_with('@')));
    if !inside || !is_real_dir(parent) {
        return Some("not directly in the store".into());
    }
    let md = match std::fs::symlink_metadata(&e.dir) {
        Ok(md) => md,
        Err(_) => return Some("already gone".into()),
    };
    if !md.is_dir() {
        return Some("no longer a plain directory".into());
    }
    if in_use.contains(&e.package) {
        return Some("a lockfile names it now".into());
    }
    if now.saturating_sub(md.mtime().max(0) as u64) < min_age {
        return Some("written recently".into());
    }
    None
}

/// Remove `plan`'s entries. `in_use` must be read again by the caller just before; `busy` says
/// what install is running, if any, and is asked before the first removal and every
/// `BUSY_EVERY` after it.
pub fn apply(root: &Path, plan: &Plan, in_use: &BTreeSet<String>, now: u64, min_age: u64, busy: &dyn Fn() -> Option<String>) -> Applied {
    let mut done = Applied::default();
    for (i, e) in plan.remove.iter().enumerate() {
        if i % BUSY_EVERY == 0 {
            if let Some(what) = busy() {
                done.stopped = Some(what);
                return done;
            }
        }
        if let Some(why) = recheck(root, e, in_use, now, min_age) {
            done.kept.push((e.dir.clone(), why));
            continue;
        }
        // The index link first, and only if it still points at this directory, so Bun never
        // finds a link to a missing package.
        if let Some(link) = &e.link {
            let points_here = std::fs::read_link(link).ok().map(|t| if t.is_absolute() { t } else { link.parent().unwrap_or(root).join(t) }).is_some_and(|t| t == e.dir);
            if points_here {
                if let Err(err) = std::fs::remove_file(link) {
                    done.kept.push((e.dir.clone(), format!("removing its index link failed: {err}")));
                    continue;
                }
            }
        }
        // remove_dir_all removes symlinks inside without following them.
        match std::fs::remove_dir_all(&e.dir) {
            Ok(()) => done.removed += 1,
            Err(err) => {
                done.kept.push((e.dir.clone(), format!("removal failed: {err}")));
                continue;
            }
        }
        // An index directory left empty goes too.
        if let Some(index) = e.link.as_deref().and_then(Path::parent) {
            let _ = std::fs::remove_dir(index);
        }
    }
    done
}

/// Is this process a Bun command that writes the install cache (an install, add, update,
/// `bun x` / `bunx`, `bun pm`, ...)? `bun run`, `bun test` and dev servers are not.
pub fn is_bun_install(args: &[String]) -> bool {
    let Some(a0) = args.first() else { return false };
    let base = a0.rsplit('/').next().unwrap_or(a0);
    if base == "bunx" {
        return true;
    }
    if base != "bun" {
        return false;
    }
    let sub = args[1..].iter().find(|a| !a.starts_with('-')).map(String::as_str);
    matches!(sub, Some("install" | "i" | "add" | "a" | "update" | "remove" | "rm" | "x" | "create" | "c" | "link" | "pm" | "patch" | "init"))
}

/// A running Bun install, described, if there is one.
pub fn bun_busy() -> Option<String> {
    for pid in crate::procinfo::all_pids() {
        if let Some(args) = crate::procinfo::args(pid).filter(|a| is_bun_install(a)) {
            let line = args.join(" ");
            return Some(format!("pid {pid} is running `{}`", line.chars().take(80).collect::<String>()));
        }
    }
    None
}

/// The versions the given worktrees use, from their `bun.lock` files (root and two levels
/// down). Err when one cannot be read, or a worktree has only a binary `bun.lockb`.
pub fn in_use(worktrees: &[PathBuf]) -> Result<(BTreeSet<String>, usize), String> {
    let mut set = BTreeSet::new();
    let mut files = 0;
    for wt in worktrees {
        let tree = crate::presets::Tree::default();
        let locks: Vec<PathBuf> = ["bun.lock", "*/bun.lock", "*/*/bun.lock"].iter().flat_map(|p| tree.expand(wt, p)).collect();
        for b in ["bun.lockb", "*/bun.lockb", "*/*/bun.lockb"].iter().flat_map(|p| tree.expand(wt, p)) {
            if !b.with_extension("lock").exists() {
                return Err(format!("{} has only a binary bun.lockb, which Setu cannot read", b.display()));
            }
        }
        for l in locks {
            let text = std::fs::read_to_string(&l).map_err(|e| format!("reading {}: {e}", l.display()))?;
            set.extend(bun_lock_packages(&text));
            files += 1;
        }
    }
    Ok((set, files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("setu-prune-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Tmp(p.canonicalize().unwrap())
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
            let _ = fs::remove_dir_all(outside(&self.0));
        }
    }

    /// The directory a store's planted symlink points at: a sibling of that store, so tests
    /// running in parallel never share or remove each other's.
    fn outside(t: &Path) -> PathBuf {
        let mut name = t.file_name().unwrap_or_default().to_os_string();
        name.push("-outside");
        t.with_file_name(name)
    }

    const LOCK: &str = r#"{
  "lockfileVersion": 1,
  "workspaces": {
    "": { "name": "app", "dependencies": { "accepts": "^2.0.0" } },
  },
  "trustedDependencies": ["esbuild"],
  "patchedDependencies": { "zod@4.6.7": "patches/zod.patch" },
  "packages": {
    "accepts": ["accepts@2.0.0", "", { "dependencies": { "mime-types": "^3.0.0" } }, "sha512-x"],
    "@ai-sdk/anthropic": ["@ai-sdk/anthropic@4.0.112", "", {}, "sha512-y"],
    "string-width-cjs": ["string-width@4.2.3", "", {}, "sha512-z"],
    "zod":    [ "zod@4.6.7", "", {}, "sha512-w" ],
    "ui": ["ui@workspace:packages/ui"],
  }
}"#;

    #[test]
    fn bun_lock_names_every_resolved_version_and_nothing_else() {
        let got = bun_lock_packages(LOCK);
        let want: BTreeSet<String> = ["accepts@2.0.0", "@ai-sdk/anthropic@4.0.112", "string-width@4.2.3", "zod@4.6.7", "ui@workspace:packages/ui"].iter().map(|s| s.to_string()).collect();
        assert_eq!(got, want, "aliases resolve to the real name; trusted and patched lists are not packages");
    }

    #[test]
    fn entry_names_parse_only_in_the_known_layout() {
        assert_eq!(parse_entry("accepts@2.0.0@@@1"), Some(("accepts", "2.0.0")));
        assert_eq!(parse_entry("zod@4.6.7@@@1_patch_hash=3788ee065d310efd"), Some(("zod", "4.6.7")));
        assert_eq!(parse_entry("pkg@1.0.0-beta.1+build@@@12"), Some(("pkg", "1.0.0-beta.1+build")));
        for bad in ["accepts", "accepts@2.0.0", "x@@@1", "@@@1", "a@1@@@", "a@1@@@x", "a@1@@@1_other", "00000e5c40626918.npm"] {
            assert_eq!(parse_entry(bad), None, "{bad}");
        }
    }

    /// A store with: a used version, an unused old one with its index link, a scoped unused
    /// old one, a patched copy of a used version, a recent unused one, a manifest, and a
    /// symlinked directory that must never be touched.
    fn store(t: &Path, old: u64) {
        let mk = |rel: &str| {
            let d = t.join(rel);
            fs::create_dir_all(d.join("package")).unwrap();
            fs::write(d.join("package/index.js"), rel).unwrap();
            d
        };
        let link = |rel: &str, target: &Path| {
            fs::create_dir_all(t.join(rel).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(target, t.join(rel)).unwrap();
        };
        let a = mk("accepts@2.0.0@@@1");
        link("accepts/2.0.0@@@1", &a);
        let b = mk("accepts@1.3.8@@@1");
        link("accepts/1.3.8@@@1", &b);
        let s = mk("@ai-sdk/anthropic@4.0.96@@@1");
        link("@ai-sdk/anthropic/4.0.96@@@1", &s);
        mk("zod@4.6.7@@@1_patch_hash=3788ee065d310efd");
        mk("fresh@1.0.0@@@1");
        fs::write(t.join("00000e5c40626918.npm"), "manifest").unwrap();
        fs::create_dir_all(outside(t)).unwrap();
        std::os::unix::fs::symlink(outside(t), t.join("evil@1.0.0@@@1")).unwrap();
        // Age everything but fresh@1.0.0.
        for rel in ["accepts@2.0.0@@@1", "accepts@1.3.8@@@1", "@ai-sdk/anthropic@4.0.96@@@1", "zod@4.6.7@@@1_patch_hash=3788ee065d310efd"] {
            let p = std::ffi::CString::new(t.join(rel).as_os_str().as_encoded_bytes()).unwrap();
            let tv = [libc::timeval { tv_sec: old as i64, tv_usec: 0 }; 2];
            // SAFETY: p is NUL-terminated; tv holds the two times utimes reads.
            assert_eq!(unsafe { libc::utimes(p.as_ptr(), tv.as_ptr()) }, 0);
        }
    }

    #[test]
    fn plan_removes_only_old_unused_versions_and_apply_keeps_the_index_consistent() {
        let t = Tmp::new("plan");
        let now = crate::disk::now_secs();
        store(&t.0, now - 30 * 86_400);
        let in_use = bun_lock_packages(LOCK);
        let entries = bun_entries(&t.0).unwrap();
        assert!(!entries.iter().any(|e| e.package.starts_with("evil")), "a symlinked directory is not an entry");
        let p = plan(entries, &in_use, now, crate::settings::store_min_age_secs());
        let names: Vec<&str> = p.remove.iter().map(|e| e.package.as_str()).collect();
        assert_eq!(names, vec!["@ai-sdk/anthropic@4.0.96", "accepts@1.3.8"]);
        assert_eq!((p.kept_in_use, p.kept_recent), (2, 1), "accepts@2.0.0 and the patched zod are in use; fresh is recent");
        let a = apply(&t.0, &p, &in_use, now, crate::settings::store_min_age_secs(), &|| None);
        assert_eq!((a.removed, a.kept.len(), a.stopped.as_deref()), (2, 0, None), "{a:?}");
        assert!(!t.0.join("accepts@1.3.8@@@1").exists() && fs::symlink_metadata(t.0.join("accepts/1.3.8@@@1")).is_err(), "directory and its link are gone");
        assert!(t.0.join("accepts/2.0.0@@@1").exists(), "the used version's link stays");
        assert!(!t.0.join("@ai-sdk/anthropic").exists(), "an emptied index directory goes too");
        assert!(t.0.join("@ai-sdk").is_dir() && t.0.join("00000e5c40626918.npm").is_file() && t.0.join("fresh@1.0.0@@@1").is_dir());
        assert!(outside(&t.0).is_dir(), "nothing behind a symlink is touched");
    }

    #[test]
    fn apply_rechecks_each_entry_and_stops_for_a_running_install() {
        let t = Tmp::new("recheck");
        let now = crate::disk::now_secs();
        store(&t.0, now - 30 * 86_400);
        let p = plan(bun_entries(&t.0).unwrap(), &bun_lock_packages(LOCK), now, crate::settings::store_min_age_secs());
        // A lockfile written since the plan names one of them: it stays.
        let mut later = bun_lock_packages(LOCK);
        later.insert("accepts@1.3.8".into());
        let a = apply(&t.0, &p, &later, now, crate::settings::store_min_age_secs(), &|| None);
        assert_eq!(a.removed, 1);
        assert_eq!(a.kept, vec![(t.0.join("accepts@1.3.8@@@1"), "a lockfile names it now".to_string())]);
        assert!(t.0.join("accepts@1.3.8@@@1").is_dir() && t.0.join("accepts/1.3.8@@@1").exists());
        // A running install stops it before anything is removed.
        let t2 = Tmp::new("busy");
        store(&t2.0, now - 30 * 86_400);
        let p2 = plan(bun_entries(&t2.0).unwrap(), &bun_lock_packages(LOCK), now, crate::settings::store_min_age_secs());
        let a2 = apply(&t2.0, &p2, &bun_lock_packages(LOCK), now, crate::settings::store_min_age_secs(), &|| Some("pid 1 is running `bun install`".into()));
        assert_eq!((a2.removed, a2.stopped.as_deref()), (0, Some("pid 1 is running `bun install`")));
        assert!(t2.0.join("accepts@1.3.8@@@1").is_dir());
    }

    /// Read-only preview against a real Bun cache and real worktrees:
    /// `SETU_PRUNE_STORE=~/.bun/install/cache SETU_PRUNE_REPO=/path/repo.git cargo test -p setu prune_preview -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn prune_preview() {
        let (Some(root), Some(repo)) = (std::env::var_os("SETU_PRUNE_STORE").map(PathBuf::from), std::env::var_os("SETU_PRUNE_REPO").map(PathBuf::from)) else { return };
        let worktrees = crate::naming::list_worktrees(&repo).unwrap();
        let (set, files) = in_use(&worktrees).unwrap();
        let entries = bun_entries(&root.canonicalize().unwrap()).unwrap();
        let total = entries.len();
        let p = plan(entries, &set, crate::disk::now_secs(), crate::settings::store_min_age_secs());
        let (l, pr) = p.remove.iter().fold((0u64, 0u64), |(l, p), e| {
            let s = crate::disk_measure::measure(&e.dir);
            (l + s.logical, p + s.private)
        });
        eprintln!("{} worktrees, {files} bun.lock files, {} versions named; {total} cache entries", worktrees.len(), set.len());
        eprintln!("remove {} ({:.1} MB logical, {:.1} MB private); kept {} in use, {} recent", p.remove.len(), l as f64 / 1e6, pr as f64 / 1e6, p.kept_in_use, p.kept_recent);
        eprintln!("busy: {:?}", bun_busy());
    }

    #[test]
    fn install_like_bun_commands_are_told_from_the_rest() {
        let a = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        for yes in ["bun install", "/Users/x/.bun/bin/bun install --frozen-lockfile", "bun i", "bun add zod", "bun --silent update", "bunx tsc", "/opt/bunx prettier", "bun x vite", "bun pm cache rm"] {
            assert!(is_bun_install(&a(yes)), "{yes}");
        }
        for no in ["bun run dev", "bun dev", "bun test", "bun --no-env-file test x", "bun ./server.ts", "node install", "bundle install", "bun"] {
            assert!(!is_bun_install(&a(no)), "{no}");
        }
    }

    #[test]
    fn a_binary_lockfile_alone_stops_the_prune_and_bun_lock_beside_it_is_fine() {
        let t = Tmp::new("lockb");
        fs::write(t.0.join("bun.lockb"), [0u8, 1, 2]).unwrap();
        assert!(in_use(std::slice::from_ref(&t.0)).unwrap_err().contains("binary bun.lockb"));
        fs::write(t.0.join("bun.lock"), LOCK).unwrap();
        fs::create_dir_all(t.0.join("apps/web")).unwrap();
        fs::write(t.0.join("apps/web/bun.lock"), r#"{"packages": {"left-pad": ["left-pad@1.3.0", ""]}}"#).unwrap();
        let (set, files) = in_use(std::slice::from_ref(&t.0)).unwrap();
        assert_eq!(files, 2);
        assert!(set.contains("accepts@2.0.0") && set.contains("left-pad@1.3.0"));
    }
}

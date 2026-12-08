//! Ecosystem presets as embedded TOML data: detection, merge with project config, and path expansion.

use crate::config::{convert_disk, RawDisk};
use crate::model::{DiskItem, DiskStore};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

/// A disk item as written in config: the item plus the `disabled` flag.
#[derive(Debug, Clone, PartialEq)]
pub struct RawItem {
    pub item: DiskItem,
    /// Removes the same-named item contributed by a preset.
    pub disabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetFile {
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    detect: Detect,
    #[serde(default)]
    disk: RawDisk,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Detect {
    #[serde(default)]
    any_of: Vec<String>,
    #[serde(default)]
    none_of: Vec<String>,
}

struct Preset {
    name: &'static str,
    priority: i32,
    any_of: Vec<String>,
    none_of: Vec<String>,
    items: Vec<RawItem>,
    stores: Vec<DiskStore>,
}

const SOURCES: &[(&str, &str)] = &[
    ("node-bun", include_str!("../presets/node-bun.toml")),
    ("node-pnpm", include_str!("../presets/node-pnpm.toml")),
    ("node-npm", include_str!("../presets/node-npm.toml")),
    ("next", include_str!("../presets/next.toml")),
    ("vite", include_str!("../presets/vite.toml")),
    ("js-build", include_str!("../presets/js-build.toml")),
    ("python-uv", include_str!("../presets/python-uv.toml")),
    ("rust-cargo", include_str!("../presets/rust-cargo.toml")),
    ("go", include_str!("../presets/go.toml")),
    ("ruby-bundler", include_str!("../presets/ruby-bundler.toml")),
    ("elixir-mix", include_str!("../presets/elixir-mix.toml")),
];

fn parse_preset(name: &'static str, text: &str) -> Result<Preset> {
    let f: PresetFile = toml::from_str(text).with_context(|| format!("preset {name}"))?;
    let (items, stores) = convert_disk(f.disk).with_context(|| format!("preset {name}"))?;
    Ok(Preset { name, priority: f.priority, any_of: f.detect.any_of, none_of: f.detect.none_of, items, stores })
}

#[expect(clippy::panic, reason = "presets are compiled in; a malformed one is a build bug that `shipped_presets_parse` catches")]
fn all() -> &'static [Preset] {
    static CELL: OnceLock<Vec<Preset>> = OnceLock::new();
    CELL.get_or_init(|| {
        SOURCES.iter().map(|(n, t)| parse_preset(n, t).unwrap_or_else(|e| panic!("{e:#}"))).collect()
    })
}

/// Does `name` match one path segment of `pat`, where `*` matches any run of characters?
fn seg_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if pi < p.len() && p[pi] == n[ni] {
            pi += 1;
            ni += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// One directory's UTF-8 entry names with their kinds.
type Listing = Rc<[(String, Kind)]>;

/// What an entry is, read without following symlinks: a symlink to a directory is `Other`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Dir,
    Other,
}

/// Directory listings and `lstat` results under one root, each read once and shared by every
/// pattern expanded against it. The disk report expands about 20 item patterns per worktree,
/// mostly over the same top three levels: listing each directory once, and taking entry types
/// from the listing instead of an `lstat` per entry, is what keeps that fast across hundreds of
/// worktrees. Use one per root and per pass: it does not see later changes on disk.
#[derive(Default)]
pub struct Tree {
    lists: RefCell<HashMap<PathBuf, Listing>>,
    stats: RefCell<HashMap<PathBuf, Option<Kind>>>,
}

impl Tree {
    /// The UTF-8 names in `dir` with their kinds; an unreadable `dir` lists as empty.
    fn list(&self, dir: &Path) -> Listing {
        if let Some(l) = self.lists.borrow().get(dir) {
            return l.clone();
        }
        let l: Listing = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let name = e.file_name().into_string().ok()?;
                        // The listing's own type (d_type), which never follows a symlink.
                        let kind = if e.file_type().is_ok_and(|t| t.is_dir()) { Kind::Dir } else { Kind::Other };
                        Some((name, kind))
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.lists.borrow_mut().insert(dir.to_path_buf(), l.clone());
        l
    }

    /// `lstat`, cached; None when nothing is there. Literal names keep using `lstat` so they
    /// match exactly as before (a case-insensitive volume finds `Dist` for `dist`).
    fn stat(&self, p: &Path) -> Option<Kind> {
        if let Some(k) = self.stats.borrow().get(p) {
            return *k;
        }
        let k = std::fs::symlink_metadata(p).ok().map(|m| if m.is_dir() { Kind::Dir } else { Kind::Other });
        self.stats.borrow_mut().insert(p.to_path_buf(), k);
        k
    }

    fn is_real_dir(&self, p: &Path) -> bool {
        self.stat(p) == Some(Kind::Dir)
    }

    /// See `expand_paths`.
    pub fn expand(&self, root: &Path, pattern: &str) -> Vec<PathBuf> {
        let segs: Vec<&str> = pattern.split('/').collect();
        let mut cur = vec![root.to_path_buf()];
        for (i, seg) in segs.iter().enumerate() {
            let last = i + 1 == segs.len();
            let mut next = Vec::new();
            for dir in &cur {
                if seg.contains('*') {
                    for (name, kind) in self.list(dir).iter() {
                        if name == "node_modules" || name == ".git" || !seg_match(seg, name) {
                            continue;
                        }
                        if last || *kind == Kind::Dir {
                            next.push(dir.join(name));
                        }
                    }
                } else {
                    let p = dir.join(seg);
                    // Literal segments: the final one need only exist (even as a symlink).
                    if last {
                        if self.stat(&p).is_some() {
                            next.push(p);
                        }
                    } else if self.is_real_dir(&p) {
                        next.push(p);
                    }
                }
            }
            cur = next;
            if cur.is_empty() {
                break;
            }
        }
        cur.sort();
        cur.dedup();
        cur
    }

    /// Every existing path of a disk item under `root` that its markers allow, sorted. This is
    /// the one place item paths are expanded, so the disk report, disk clean and `rm` (which
    /// skips archiving declared paths) always agree on what an item covers.
    pub fn item_paths(&self, root: &Path, item: &DiskItem) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = item
            .paths
            .iter()
            .flat_map(|p| self.expand(root, p))
            .filter(|p| self.marked(p.parent(), &item.next_to) && self.marked(Some(p.as_path()), &item.contains))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Does `dir` hold an entry named like one of `markers` (empty: no requirement)? Never
    /// follows a symlinked `dir`; the marker itself may be any kind of entry.
    fn marked(&self, dir: Option<&Path>, markers: &[String]) -> bool {
        if markers.is_empty() {
            return true;
        }
        let Some(dir) = dir.filter(|d| self.is_real_dir(d)) else { return false };
        markers.iter().any(|m| {
            if m.contains('*') {
                self.list(dir).iter().any(|(n, _)| seg_match(m, n))
            } else {
                self.stat(&dir.join(m)).is_some()
            }
        })
    }
}

/// Expand `pattern` (relative, `/`-separated, `*` wildcards within a segment) under `root`.
/// Never follows symlinks: a symlinked directory is not descended into, but a symlink that
/// is the final match is returned so callers can refuse it. Wildcard segments never match
/// `node_modules` or `.git`. Only existing paths are returned, sorted. Expanding several
/// patterns under one root: share a `Tree`.
pub fn expand_paths(root: &Path, pattern: &str) -> Vec<PathBuf> {
    Tree::default().expand(root, pattern)
}

fn matches(root: &Path, marker: &str) -> bool {
    !expand_paths(root, marker).is_empty()
}

/// Where `auto` looks for marker files.
pub enum Markers<'a> {
    /// A checkout on disk.
    Dir(&'a Path),
    /// Tracked file paths, relative and `/`-separated: the repo's default branch.
    Tree(&'a [String]),
}

/// Does a tracked path match `marker` segment for segment? Same rules as on disk: `*` within a
/// segment, and a wildcard never matches `node_modules` or `.git`.
fn tree_matches(files: &[String], marker: &str) -> bool {
    let segs: Vec<&str> = marker.split('/').collect();
    files.iter().any(|f| {
        let parts: Vec<&str> = f.split('/').collect();
        parts.len() == segs.len()
            && segs.iter().zip(&parts).all(|(s, p)| {
                if s.contains('*') {
                    *p != "node_modules" && *p != ".git" && seg_match(s, p)
                } else {
                    s == p
                }
            })
    })
}

/// Deepest marker any preset uses, in path segments: tree listings keep only paths this deep.
const MARKER_DEPTH: usize = 3;

/// Files tracked on `repo`'s default branch, at most `MARKER_DEPTH` segments deep: the
/// remote's (`origin/HEAD`) when there is one, since a bare repo's own `main` is often never
/// updated by fetch, else `HEAD`. None when git cannot list either (no repo, no commits).
/// Detection reads this instead of a checkout so that an old or unusual first worktree
/// cannot hide the project's real markers.
pub fn default_branch_files(repo: &Path) -> Option<Vec<String>> {
    let out = ["refs/remotes/origin/HEAD", "HEAD"].iter().find_map(|r| {
        let o = std::process::Command::new("git").arg("-C").arg(repo).args(["ls-tree", "-r", "-z", "--name-only", r]).output().ok()?;
        o.status.success().then_some(o)
    })?;
    let files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::str::from_utf8(s).ok())
        .filter(|s| s.split('/').count() <= MARKER_DEPTH)
        .map(String::from)
        .collect();
    Some(files)
}

/// Presets whose markers match, highest priority first, then by name.
pub fn detect_in(markers: &Markers) -> Vec<&'static str> {
    let hit = |m: &String| match markers {
        Markers::Dir(d) => matches(d, m),
        Markers::Tree(files) => tree_matches(files, m),
    };
    let mut hits: Vec<&Preset> = all().iter().filter(|p| p.any_of.iter().any(hit) && !p.none_of.iter().any(hit)).collect();
    hits.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.name.cmp(b.name)));
    hits.into_iter().map(|p| p.name).collect()
}

/// Resolve the requested presets ("auto" detects from `markers`) and merge their items and
/// stores with the project's own. Project items replace preset items by name; a project item
/// with `disabled` removes it. Stores dedupe by name, project wins.
pub fn resolve(
    requested: &[String],
    markers: Option<&Markers>,
    project_items: &[RawItem],
    project_stores: &[DiskStore],
) -> Result<(Vec<String>, Vec<DiskItem>, Vec<DiskStore>)> {
    let mut names: Vec<&str> = Vec::new();
    for r in requested {
        if r == "auto" {
            if let Some(m) = markers {
                names.extend(detect_in(m));
            }
        } else if all().iter().any(|p| p.name == r) {
            names.push(r);
        } else {
            let known = SOURCES.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ");
            bail!("unknown preset {r:?} (known: {known})");
        }
    }
    let mut seen = Vec::new();
    names.retain(|n| {
        let fresh = !seen.contains(n);
        seen.push(*n);
        fresh
    });

    let mut items: Vec<DiskItem> = Vec::new();
    let mut stores: Vec<DiskStore> = Vec::new();
    let put_item = |items: &mut Vec<DiskItem>, it: &DiskItem| match items.iter_mut().find(|x| x.name == it.name) {
        Some(x) => *x = it.clone(),
        None => items.push(it.clone()),
    };
    let put_store = |stores: &mut Vec<DiskStore>, s: &DiskStore| match stores.iter_mut().find(|x| x.name == s.name) {
        Some(x) => *x = s.clone(),
        None => stores.push(s.clone()),
    };
    for n in &names {
        let p = all().iter().find(|p| p.name == *n).ok_or_else(|| anyhow!("preset {n} vanished"))?;
        p.items.iter().filter(|i| !i.disabled).for_each(|i| put_item(&mut items, &i.item));
        p.stores.iter().for_each(|s| put_store(&mut stores, s));
    }
    for ri in project_items {
        if ri.disabled {
            items.retain(|x| x.name != ri.item.name);
        } else {
            put_item(&mut items, &ri.item);
        }
    }
    project_stores.iter().for_each(|s| put_store(&mut stores, s));
    Ok((names.into_iter().map(String::from).collect(), items, stores))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item_paths(root: &Path, item: &DiskItem) -> Vec<PathBuf> {
        Tree::default().item_paths(root, item)
    }
    use crate::model::DiskKind;
    use std::time::Duration;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("setu-presets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "").unwrap();
    }

    fn item(name: &str, paths: &[&str], disabled: bool) -> RawItem {
        let item = DiskItem {
            name: name.into(),
            kind: DiskKind::Cache,
            paths: paths.iter().map(|s| s.to_string()).collect(),
            clean_after: Some(Duration::from_secs(60)),
            install: None,
            next_to: vec![],
            contains: vec![],
        };
        RawItem { item, disabled }
    }

    #[test]
    fn shipped_presets_parse() {
        assert_eq!(all().len(), SOURCES.len());
        let next = all().iter().find(|p| p.name == "next").unwrap();
        assert_eq!(next.items.len(), 4);
        assert_eq!(next.items[2].item.clean_after, Some(Duration::from_secs(7 * 86400)));
    }

    #[test]
    fn markers_decide_which_matches_an_item_covers() {
        let root = tmp("markers");
        // A JS package with build output, a dist with no package.json beside it, a tracked-looking
        // docs/dist, a cache that carries its tag, and one that does not.
        touch(&root, "apps/web/package.json");
        touch(&root, "apps/web/dist/main.js");
        touch(&root, "tools/dist/notes.txt");
        touch(&root, "packages/ui/package.json");
        touch(&root, "packages/ui/build/index.js");
        touch(&root, "apps/web/.cache/CACHEDIR.TAG");
        touch(&root, "apps/other/.cache/data");
        touch(&root, "apps/next/next.config.mjs");
        touch(&root, "apps/next/out/index.html");
        let mut dist = item("dist", &["*/*/dist", "*/dist"], false).item;
        dist.next_to = vec!["package.json".into()];
        assert_eq!(item_paths(&root, &dist), vec![root.join("apps/web/dist")], "tools/dist has no package.json beside it");
        let mut build = item("build", &["*/*/build"], false).item;
        build.next_to = vec!["nope.json".into(), "package.json".into()];
        assert_eq!(item_paths(&root, &build), vec![root.join("packages/ui/build")], "any one marker is enough");
        let mut cache = item("cache", &["*/*/.cache"], false).item;
        cache.contains = vec!["CACHEDIR.TAG".into()];
        assert_eq!(item_paths(&root, &cache), vec![root.join("apps/web/.cache")]);
        let mut out = item("out", &["*/*/out"], false).item;
        out.next_to = vec!["next.config.*".into()];
        assert_eq!(item_paths(&root, &out), vec![root.join("apps/next/out")], "a marker may use *");
        // Without markers an item covers every match, as before.
        let plain = item("dist", &["*/*/dist", "*/dist"], false).item;
        assert_eq!(item_paths(&root, &plain), vec![root.join("apps/web/dist"), root.join("tools/dist")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Read-only: what the js-build items match in real worktrees and whether each passes the
    /// clean checks. `SETU_PRESET_SCAN=/repo.git SETU_PRESET_N=60 cargo test -p setu preset_scan -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn preset_scan() {
        let Some(repo) = std::env::var_os("SETU_PRESET_SCAN").map(PathBuf::from) else { return };
        let n: usize = std::env::var("SETU_PRESET_N").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
        let out = std::process::Command::new("git").arg("-C").arg(&repo).args(["worktree", "list", "--porcelain"]).output().unwrap();
        let wts: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from).filter(|p| p.join(".git").is_file()).take(n).collect();
        let p = all().iter().find(|p| p.name == "js-build").unwrap();
        let mut counts: std::collections::BTreeMap<String, (usize, usize, u64)> = Default::default();
        let mut refused: std::collections::BTreeMap<String, usize> = Default::default();
        for wt in &wts {
            for i in &p.items {
                for path in item_paths(wt, &i.item) {
                    let e = counts.entry(i.item.name.clone()).or_default();
                    e.0 += 1;
                    match crate::disk::check_safe(wt, &path) {
                        Ok(()) => {
                            e.1 += 1;
                            e.2 += crate::disk_measure::measure(&path).private;
                        }
                        Err(r) => *refused.entry(format!("{}: {}", i.item.name, r.split(':').next_back().unwrap_or(&r).trim())).or_default() += 1,
                    }
                }
            }
        }
        eprintln!("{} worktrees", wts.len());
        for (name, (m, ok, private)) in counts {
            eprintln!("{name:>12}: {m} matched, {ok} pass the clean checks, {:.1} MB private in those", private as f64 / 1e6);
        }
        for (r, c) in refused {
            eprintln!("  refused {c}x: {r}");
        }
    }

    /// The matcher before `Tree`: one `read_dir` per pattern and an `lstat` per entry. Kept as
    /// the reference that `tree_matches_the_old_matcher_on_real_worktrees` compares against.
    mod old {
        use super::super::seg_match;
        use crate::model::DiskItem;
        use std::path::{Path, PathBuf};

        fn is_real_dir(p: &Path) -> bool {
            std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
        }

        pub fn expand_paths(root: &Path, pattern: &str) -> Vec<PathBuf> {
            let segs: Vec<&str> = pattern.split('/').collect();
            let mut cur = vec![root.to_path_buf()];
            for (i, seg) in segs.iter().enumerate() {
                let last = i + 1 == segs.len();
                let mut next = Vec::new();
                for dir in &cur {
                    if seg.contains('*') {
                        let Ok(rd) = std::fs::read_dir(dir) else { continue };
                        for e in rd.flatten() {
                            let name = e.file_name();
                            let Some(name) = name.to_str() else { continue };
                            if name == "node_modules" || name == ".git" || !seg_match(seg, name) {
                                continue;
                            }
                            let p = dir.join(name);
                            if last || is_real_dir(&p) {
                                next.push(p);
                            }
                        }
                    } else {
                        let p = dir.join(seg);
                        if last {
                            if std::fs::symlink_metadata(&p).is_ok() {
                                next.push(p);
                            }
                        } else if is_real_dir(&p) {
                            next.push(p);
                        }
                    }
                }
                cur = next;
                if cur.is_empty() {
                    break;
                }
            }
            cur.sort();
            cur.dedup();
            cur
        }

        fn marked(dir: Option<&Path>, markers: &[String]) -> bool {
            if markers.is_empty() {
                return true;
            }
            let Some(dir) = dir.filter(|d| is_real_dir(d)) else { return false };
            markers.iter().any(|m| {
                if m.contains('*') {
                    std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| e.file_name().to_str().is_some_and(|n| seg_match(m, n))))
                } else {
                    std::fs::symlink_metadata(dir.join(m)).is_ok()
                }
            })
        }

        pub fn item_paths(root: &Path, item: &DiskItem) -> Vec<PathBuf> {
            let mut out: Vec<PathBuf> =
                item.paths.iter().flat_map(|p| expand_paths(root, p)).filter(|p| marked(p.parent(), &item.next_to) && marked(Some(p.as_path()), &item.contains)).collect();
            out.sort();
            out.dedup();
            out
        }
    }

    /// `SETU_PRESET_SCAN=<bare repo> cargo test tree_matches -- --ignored --nocapture`: every
    /// shipped item over every worktree, old matcher against `Tree`, same paths, both timed.
    #[test]
    #[ignore]
    fn tree_matches_the_old_matcher_on_real_worktrees() {
        let Some(repo) = std::env::var_os("SETU_PRESET_SCAN").map(PathBuf::from) else { return };
        let out = std::process::Command::new("git").arg("-C").arg(&repo).args(["worktree", "list", "--porcelain"]).output().unwrap();
        let wts: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from).filter(|p| p.join(".git").is_file()).collect();
        let items: Vec<&DiskItem> = all().iter().flat_map(|p| p.items.iter().map(|i| &i.item)).collect();
        // Warm the file system cache first, so neither timing pays for cold metadata.
        for w in &wts {
            items.iter().for_each(|i| drop(old::item_paths(w, i)));
        }
        let t = std::time::Instant::now();
        let before: Vec<Vec<PathBuf>> = wts.iter().flat_map(|w| items.iter().map(move |i| old::item_paths(w, i))).collect();
        let old_time = t.elapsed();
        let t = std::time::Instant::now();
        let after: Vec<Vec<PathBuf>> = wts.iter().flat_map(|w| {
            let tree = Tree::default();
            items.iter().map(|i| tree.item_paths(w, i)).collect::<Vec<_>>()
        }).collect();
        let new_time = t.elapsed();
        let found: usize = after.iter().map(Vec::len).sum();
        eprintln!("{} worktrees x {} items: {found} paths; old {old_time:.2?}, Tree {new_time:.2?}", wts.len(), items.len());
        assert_eq!(before, after, "Tree must find exactly what the old matcher found");
    }

    #[test]
    fn js_build_preset_detects_on_package_json_and_requires_its_markers() {
        let p = all().iter().find(|p| p.name == "js-build").unwrap();
        assert_eq!(p.any_of, vec!["package.json".to_string()]);
        for i in &p.items {
            assert!(!i.item.next_to.is_empty(), "{} must carry a marker", i.item.name);
            assert!(i.item.clean_after.is_some());
            assert!(i.item.kind != DiskKind::Deps);
        }
    }

    #[test]
    fn segment_matching() {
        assert!(seg_match("next.config.*", "next.config.ts"));
        assert!(seg_match("*", "anything"));
        assert!(seg_match("a*c", "abbc"));
        assert!(!seg_match("next.config.*", "next.config"));
        assert!(!seg_match("a*c", "abd"));
        assert!(seg_match("*.*", "a.b"));
    }

    #[test]
    fn detects_from_the_default_branch_tree() {
        let files: Vec<String> = ["Cargo.toml", "apps/web/next.config.mjs", "bun.lock", "node_modules/x/vite.config.js"].iter().map(|s| s.to_string()).collect();
        assert_eq!(detect_in(&Markers::Tree(&files)), ["next", "node-bun", "rust-cargo"]);
        // A marker deeper than the pattern, or only inside node_modules, does not count.
        let deep: Vec<String> = vec!["a/b/c/next.config.js".into(), "node_modules/next.config.js".into()];
        assert!(detect_in(&Markers::Tree(&deep)).is_empty());
    }

    #[test]
    fn tree_listing_is_deep_enough_for_every_marker() {
        let deepest = all().iter().flat_map(|p| p.any_of.iter().chain(&p.none_of)).map(|m| m.split('/').count()).max().unwrap();
        assert!(deepest <= MARKER_DEPTH, "a preset marker is {deepest} segments deep; raise MARKER_DEPTH");
    }

    #[test]
    fn default_branch_files_read_a_bare_repo() {
        let d = tmp("tree");
        let g = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=e@e", "-c", "user.name=e", "-c", "commit.gpgsign=false"]).args(args).output().unwrap().status.success();
            assert!(ok, "git {args:?}");
        };
        let seed = d.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        g(&seed, &["init", "-q", "-b", "main"]);
        touch(&seed, "Cargo.toml");
        touch(&seed, "a/b/c/d/deep.txt");
        g(&seed, &["add", "-A"]);
        g(&seed, &["commit", "-q", "-m", "init"]);
        g(&d, &["clone", "-q", "--bare", "seed", "r.git"]);
        let files = default_branch_files(&d.join("r.git")).unwrap();
        assert_eq!(files, ["Cargo.toml"]);
        assert_eq!(detect_in(&Markers::Tree(&files)), ["rust-cargo"]);
        // A bare repo whose own main is stale: the remote's default branch wins.
        let r = d.join("r.git");
        g(&r, &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
        touch(&seed, "apps/web/next.config.js");
        g(&seed, &["add", "-A"]);
        g(&seed, &["commit", "-q", "-m", "next"]);
        g(&r, &["fetch", "-q", "origin"]);
        g(&r, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        assert_eq!(detect_in(&Markers::Tree(&default_branch_files(&r).unwrap())), ["next", "rust-cargo"]);
        assert!(default_branch_files(&d.join("missing")).is_none());
    }

    #[test]
    fn detects_bun_and_nested_next() {
        let d = tmp("detect");
        touch(&d, "bun.lock");
        touch(&d, "apps/web/next.config.mjs");
        touch(&d, "Cargo.toml");
        assert_eq!(detect_in(&Markers::Dir(&d)), ["next", "node-bun", "rust-cargo"]);
        let e = tmp("detect-empty");
        assert!(detect_in(&Markers::Dir(&e)).is_empty());
        // Markers inside node_modules do not count.
        touch(&e, "node_modules/x/next.config.js");
        assert!(detect_in(&Markers::Dir(&e)).is_empty());
    }

    #[test]
    fn resolve_auto_merge_override_disable() {
        let d = tmp("resolve");
        touch(&d, "bun.lock");
        touch(&d, "next.config.js");
        let req = vec!["auto".to_string()];
        let (names, items, stores) = resolve(&req, Some(&Markers::Dir(&d)), &[], &[]).unwrap();
        assert_eq!(names, ["next", "node-bun"]);
        let n: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(n, ["next-dev-cache", "next-build-cache", "next-dev-output", "next-build-output", "node_modules"]);
        assert_eq!(stores.len(), 1);
        assert_eq!(stores[0].warn_below, Some(1 << 30));

        let store = DiskStore { name: "bun-cache".into(), path: "/x".into(), warn_below: None, prune: None };
        let proj = [item("next-dev-cache", &["custom"], false), item("next-build-cache", &[], true), item("extra", &["e"], false)];
        let (_, items, stores) = resolve(&req, Some(&Markers::Dir(&d)), &proj, std::slice::from_ref(&store)).unwrap();
        let n: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(n, ["next-dev-cache", "next-dev-output", "next-build-output", "node_modules", "extra"]);
        assert_eq!(items[0].paths, ["custom"]);
        assert_eq!(stores, vec![store]);
    }

    #[test]
    fn resolve_explicit_and_errors() {
        let (names, items, _) = resolve(&["go".into(), "go".into()], None, &[], &[]).unwrap();
        assert_eq!(names, ["go"]);
        assert!(items.is_empty());
        let e = resolve(&["nope".into()], None, &[], &[]).unwrap_err();
        assert!(e.to_string().contains("unknown preset"));
        let (names, ..) = resolve(&["auto".into()], None, &[], &[]).unwrap();
        assert!(names.is_empty());
        let (names, items, _) = resolve(&[], None, &[item("a", &["a"], false)], &[]).unwrap();
        assert!(names.is_empty() && items.len() == 1);
    }

    #[test]
    fn expands_star_segments() {
        let d = tmp("expand");
        std::fs::create_dir_all(d.join(".next/cache")).unwrap();
        std::fs::create_dir_all(d.join("apps/web/.next/cache")).unwrap();
        std::fs::create_dir_all(d.join("apps/api/.next/cache")).unwrap();
        std::fs::create_dir_all(d.join("a/b/c/.next/cache")).unwrap();
        let r = |p: &str| expand_paths(&d, p);
        assert_eq!(r(".next/cache"), [d.join(".next/cache")]);
        assert_eq!(r("*/*/.next/cache"), [d.join("apps/api/.next/cache"), d.join("apps/web/.next/cache")]);
        assert!(r("*/.next/cache").is_empty());
        assert!(r("missing/x").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_not_followed_and_node_modules_skipped() {
        use std::os::unix::fs::symlink;
        let d = tmp("symlink");
        let outside = tmp("symlink-outside");
        std::fs::create_dir_all(outside.join(".next/cache")).unwrap();
        symlink(&outside, d.join("link")).unwrap();
        std::fs::create_dir_all(d.join("real/.next/cache")).unwrap();
        // A symlinked directory is not descended into.
        assert_eq!(expand_paths(&d, "*/.next/cache"), [d.join("real/.next/cache")]);
        assert!(expand_paths(&d, "link/.next/cache").is_empty());
        // A symlink at the final segment is returned for the safety layer to refuse.
        symlink(&outside, d.join("real/.next/dev")).unwrap();
        assert_eq!(expand_paths(&d, "real/.next/dev"), [d.join("real/.next/dev")]);
        assert_eq!(expand_paths(&d, "*/.next/dev"), [d.join("real/.next/dev")]);
        // `*` never walks node_modules or .git; literal segments may.
        std::fs::create_dir_all(d.join("node_modules/pkg/.next/cache")).unwrap();
        std::fs::create_dir_all(d.join(".git/x/.next/cache")).unwrap();
        std::fs::create_dir_all(d.join("real/node_modules/.vite")).unwrap();
        assert_eq!(expand_paths(&d, "*/.next/cache"), [d.join("real/.next/cache")]);
        assert_eq!(expand_paths(&d, "*/node_modules/.vite"), [d.join("real/node_modules/.vite")]);
        assert_eq!(expand_paths(&d, "node_modules/pkg/.next/cache").len(), 1);
    }
}

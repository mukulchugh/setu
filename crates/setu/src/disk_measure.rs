//! Clone-aware directory sizing (APFS). `logical` is the sum of file lengths; `private` is the
//! bytes that would actually be freed by deleting the files (shared clone extents excluded).

use serde::Serialize;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Size {
    pub logical: u64,
    pub private: u64,
    pub files: u64,
    pub errors: u64,
}

/// Walk `root` (no symlink following, single device, nested `.git` skipped) and total its files.
pub fn measure(root: &Path) -> Size {
    measure_except(root, &std::collections::BTreeSet::new())
}

/// `measure`, not descending into the directories in `skip` (absolute paths under `root`).
pub fn measure_except(root: &Path, skip: &std::collections::BTreeSet<PathBuf>) -> Size {
    measure_with(root, skip, default_threads())
}

/// Threads one measurement uses by default: the cores, at most 8 (more only contend on the
/// file system's metadata locks).
pub fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)
}

/// `measure_except` on `threads` threads. Each directory is read once with every attribute
/// sizing needs (on macOS one `getattrlistbulk` call per batch of entries instead of an `lstat`
/// and a `getattrlist` per file), and idle threads take pending directories from busy ones, so
/// one deep tree such as `node_modules` keeps every thread working.
pub fn measure_with(root: &Path, skip: &std::collections::BTreeSet<PathBuf>, threads: usize) -> Size {
    let mut size = Size::default();
    let root_md = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                size.errors += 1;
            }
            return size;
        }
    };
    if root_md.file_type().is_symlink() {
        return size;
    }
    if root_md.is_file() {
        add_file(root, &root_md, &mut size);
        return size;
    }
    let work = Work::new(root.to_path_buf());
    let dev = root_md.dev();
    if threads <= 1 {
        // A caller that already runs many measurements at once: no extra thread per call.
        size.add(walk(&work, dev, skip));
        return size;
    }
    let chore = crate::prio::is_chore();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads.max(1))
            .map(|_| {
                s.spawn(|| {
                    crate::prio::follow(chore);
                    walk(&work, dev, skip)
                })
            })
            .collect();
        for h in handles {
            match h.join() {
                Ok(part) => size.add(part),
                Err(_) => size.errors += 1,
            }
        }
    });
    size
}

impl Size {
    fn add(&mut self, o: Size) {
        self.logical += o.logical;
        self.private += o.private;
        self.files += o.files;
        self.errors += o.errors;
    }
}

/// Directories waiting to be read, shared by the walking threads. `pending` counts every
/// directory found and not yet finished, in the queue or in a thread's own stack; the walk ends
/// when it reaches zero.
struct Work {
    queue: Mutex<Vec<PathBuf>>,
    ready: Condvar,
    pending: AtomicUsize,
    idle: AtomicUsize,
}

impl Work {
    fn new(root: PathBuf) -> Work {
        Work { queue: Mutex::new(vec![root]), ready: Condvar::new(), pending: AtomicUsize::new(1), idle: AtomicUsize::new(0) }
    }

    /// The next shared directory, waiting while other threads may still find more. None at the end.
    fn take(&self) -> Option<PathBuf> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(d) = q.pop() {
                return Some(d);
            }
            if self.pending.load(Ordering::Acquire) == 0 {
                return None;
            }
            self.idle.fetch_add(1, Ordering::AcqRel);
            q = self.ready.wait(q).unwrap_or_else(|e| e.into_inner());
            self.idle.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Hand half of a thread's own stack to the queue when another thread is waiting.
    fn share(&self, local: &mut Vec<PathBuf>) {
        if local.len() > 1 && self.idle.load(Ordering::Acquire) > 0 {
            let half = local.split_off(local.len() / 2);
            self.queue.lock().unwrap_or_else(|e| e.into_inner()).extend(half);
            self.ready.notify_all();
        }
    }

    /// One directory finished; the last one wakes every waiting thread to stop.
    fn done(&self) {
        if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            self.ready.notify_all();
        }
    }
}

/// One thread of a measurement: its own depth-first stack, refilled from and shared with `work`.
fn walk(work: &Work, dev: u64, skip: &std::collections::BTreeSet<PathBuf>) -> Size {
    let mut size = Size::default();
    let mut local: Vec<PathBuf> = Vec::new();
    let mut buf = sys::Buffer::default();
    while let Some(dir) = local.pop().or_else(|| work.take()) {
        match sys::read_dir(&dir, &mut buf) {
            Ok(entries) => {
                let before = local.len();
                for e in entries {
                    match e.kind {
                        Kind::Dir => {
                            let path = dir.join(&e.name);
                            if e.dev == dev && e.name != ".git" && !skip.contains(&path) {
                                local.push(path);
                            }
                        }
                        Kind::File => {
                            size.files += 1;
                            size.logical += e.len;
                            size.private += match e.private {
                                Some(p) => p,
                                None => {
                                    size.errors += 1;
                                    fallback_private(&dir.join(&e.name), e.len)
                                }
                            };
                        }
                        // A symlink counts as 0 and is never followed; other types hold no data.
                        Kind::Symlink | Kind::Other => {}
                    }
                }
                work.pending.fetch_add(local.len() - before, Ordering::AcqRel);
            }
            Err(_) => size.errors += 1,
        }
        work.done();
        work.share(&mut local);
    }
    size
}

/// What a directory read says about one entry.
struct Entry {
    name: std::ffi::OsString,
    kind: Kind,
    dev: u64,
    /// Data length (files only).
    len: u64,
    /// Bytes not shared with any clone, when the OS reported it (files only).
    private: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Dir,
    File,
    Symlink,
    Other,
}

/// Private size of one file when the directory read did not report it: the per-file call, else
/// its allocated blocks, else its length.
fn fallback_private(path: &Path, len: u64) -> u64 {
    private_size(path).or_else(|| fs::symlink_metadata(path).ok().map(|m| m.blocks() * 512)).unwrap_or(len)
}

fn add_file(path: &Path, md: &fs::Metadata, size: &mut Size) {
    size.files += 1;
    size.logical += md.len();
    match private_size(path) {
        Some(p) => size.private += p,
        None => {
            size.errors += 1;
            size.private += md.blocks() * 512;
        }
    }
}

/// Private (not shared with any clone) bytes of a single file. None if the OS call fails.
pub fn private_size(path: &Path) -> Option<u64> {
    sys::private_size(path)
}

#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::{c_void, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // sys/attr.h: FSOPT_NOFOLLOW 0x1, FSOPT_ATTR_CMN_EXTENDED 0x20 (makes attrlist.forkattr carry
    // the ATTR_CMNEXT_* bits), ATTR_CMNEXT_PRIVATESIZE 0x8 (off_t of bytes not shared by clones).
    const FSOPT_NOFOLLOW: u32 = 0x1;
    const FSOPT_ATTR_CMN_EXTENDED: u32 = 0x20;
    const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x0000_0008;
    const ATTR_BIT_MAP_COUNT: u16 = 5;

    pub fn private_size(path: &Path) -> Option<u64> {
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut al = libc::attrlist {
            bitmapcount: ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: 0,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: ATTR_CMNEXT_PRIVATESIZE,
        };
        // Reply layout: u32 total length, then the off_t private size (4-byte packed on Darwin).
        let mut buf = [0u8; 16];
        // SAFETY: c is NUL-terminated, al and buf are valid for the sizes passed.
        let r = unsafe {
            libc::getattrlist(
                c.as_ptr(),
                &mut al as *mut _ as *mut c_void,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                FSOPT_NOFOLLOW | FSOPT_ATTR_CMN_EXTENDED,
            )
        };
        if r != 0 {
            return None;
        }
        let len = u32::from_ne_bytes(buf[0..4].try_into().ok()?);
        if len < 12 {
            return None;
        }
        Some(i64::from_ne_bytes(buf[4..12].try_into().ok()?).max(0) as u64)
    }
    /// Reused per thread: one directory read fills it with as many entries as fit.
    pub struct Buffer(Vec<u8>);

    impl Default for Buffer {
        fn default() -> Self {
            Buffer(vec![0; 128 * 1024])
        }
    }

    // sys/vnode.h `enum vtype`.
    const VREG: u32 = 1;
    const VDIR: u32 = 2;
    const VLNK: u32 = 5;

    /// Every entry of `dir` with its type, device, length and private size, by `getattrlistbulk`.
    /// Requested attributes come back packed in this order (sys/attr.h): the entry length, the
    /// returned-attributes set, the name reference, the device, the object type, the data length,
    /// then the private size. `FSOPT_PACK_INVAL_ATTRS` keeps every slot present for every entry.
    pub fn read_dir(dir: &Path, buf: &mut Buffer) -> std::io::Result<Vec<super::Entry>> {
        use std::io::{Error, ErrorKind};
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let c = CString::new(dir.as_os_str().as_bytes()).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
        // SAFETY: c is NUL-terminated; the returned fd is owned below.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: fd is a fresh descriptor nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut al = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_NAME | libc::ATTR_CMN_DEVID | libc::ATTR_CMN_OBJTYPE,
            volattr: 0,
            dirattr: 0,
            fileattr: libc::ATTR_FILE_DATALENGTH,
            forkattr: ATTR_CMNEXT_PRIVATESIZE,
        };
        let options = (libc::FSOPT_NOFOLLOW | libc::FSOPT_PACK_INVAL_ATTRS | libc::FSOPT_ATTR_CMN_EXTENDED) as u64;
        let mut out = Vec::new();
        loop {
            // SAFETY: fd is an open directory; al and the buffer are valid for the sizes passed.
            let n = unsafe { libc::getattrlistbulk(fd.as_raw_fd(), &mut al as *mut _ as *mut c_void, buf.0.as_mut_ptr() as *mut c_void, buf.0.len(), options) };
            if n < 0 {
                return Err(Error::last_os_error());
            }
            if n == 0 {
                return Ok(out);
            }
            let mut at = 0usize;
            for _ in 0..n {
                let entry = parse(&buf.0, at).ok_or_else(|| Error::new(ErrorKind::InvalidData, "malformed getattrlistbulk reply"))?;
                at += entry.0;
                out.push(entry.1);
            }
        }
    }

    /// One packed entry at `at`: its length in bytes and what it says. None if it does not fit.
    fn parse(b: &[u8], at: usize) -> Option<(usize, super::Entry)> {
        fn u32_at(b: &[u8], i: usize) -> Option<u32> {
            Some(u32::from_ne_bytes(b.get(i..i + 4)?.try_into().ok()?))
        }
        fn i32_at(b: &[u8], i: usize) -> Option<i32> {
            Some(i32::from_ne_bytes(b.get(i..i + 4)?.try_into().ok()?))
        }
        fn i64_at(b: &[u8], i: usize) -> Option<i64> {
            Some(i64::from_ne_bytes(b.get(i..i + 8)?.try_into().ok()?))
        }
        let len = u32_at(b, at)? as usize;
        let end = at.checked_add(len)?;
        let e = b.get(..end)?;
        // attribute_set_t: commonattr, volattr, dirattr, fileattr, forkattr.
        let fork = u32_at(e, at + 4 + 16)?;
        let name_ref = at + 24;
        let name_off = i32_at(e, name_ref)?;
        let name_len = u32_at(e, name_ref + 4)? as usize;
        let name_start = usize::try_from(name_ref as i64 + name_off as i64).ok()?;
        // The name is NUL-terminated and its length includes the NUL.
        let name = e.get(name_start..name_start + name_len.checked_sub(1)?)?;
        // dev_t is an i32; widen it the way `MetadataExt::dev` does so the two compare equal.
        let dev = i32_at(e, at + 32)? as u64;
        let objtype = u32_at(e, at + 36)?;
        let data_len = i64_at(e, at + 40)?.max(0) as u64;
        let private = (fork & ATTR_CMNEXT_PRIVATESIZE != 0).then(|| i64_at(e, at + 48)).flatten().map(|p| p.max(0) as u64);
        let kind = match objtype {
            VREG => super::Kind::File,
            VDIR => super::Kind::Dir,
            VLNK => super::Kind::Symlink,
            _ => super::Kind::Other,
        };
        let name = std::ffi::OsStr::from_bytes(name).to_os_string();
        Some((len, super::Entry { name, kind, dev, len: data_len, private }))
    }
}

#[cfg(not(target_os = "macos"))]
mod sys {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    pub fn private_size(path: &Path) -> Option<u64> {
        std::fs::symlink_metadata(path).ok().map(|m| m.blocks() * 512)
    }

    #[derive(Default)]
    pub struct Buffer;

    /// Every entry of `dir`, with `lstat` per entry (no bulk call off macOS).
    pub fn read_dir(dir: &Path, _buf: &mut Buffer) -> std::io::Result<Vec<super::Entry>> {
        let mut out = Vec::new();
        for ent in std::fs::read_dir(dir)? {
            let ent = ent?;
            let md = std::fs::symlink_metadata(ent.path())?;
            let ft = md.file_type();
            let kind = if ft.is_symlink() {
                super::Kind::Symlink
            } else if ft.is_dir() {
                super::Kind::Dir
            } else if ft.is_file() {
                super::Kind::File
            } else {
                super::Kind::Other
            };
            out.push(super::Entry { name: ent.file_name(), kind, dev: md.dev(), len: md.len(), private: Some(md.blocks() * 512) });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use std::process::Command;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("setu-measure-{}-{}", tag, std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn random_file(path: &Path, len: usize) {
        let mut v = vec![0u8; len];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15 ^ len as u64;
        for b in v.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        fs::write(path, v).unwrap();
        // Blocks are allocated lazily; flush so private size reflects the data.
        fs::File::open(path).unwrap().sync_all().unwrap();
    }

    const MIB4: usize = 4 * 1024 * 1024;

    /// The walk this module used before the parallel one: one thread, `lstat` plus a per-file
    /// private-size call. Kept as the reference the fast walk must agree with exactly.
    fn reference(root: &Path, skip: &std::collections::BTreeSet<PathBuf>) -> Size {
        let mut size = Size::default();
        let Ok(root_md) = fs::symlink_metadata(root) else { return size };
        if root_md.file_type().is_symlink() {
            return size;
        }
        let dev = root_md.dev();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else {
                size.errors += 1;
                continue;
            };
            for ent in rd.flatten() {
                let path = ent.path();
                let md = fs::symlink_metadata(&path).unwrap();
                let ft = md.file_type();
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    if md.dev() == dev && ent.file_name() != ".git" && !skip.contains(&path) {
                        stack.push(path);
                    }
                } else if ft.is_file() {
                    add_file(&path, &md, &mut size);
                }
            }
        }
        size
    }

    /// A tree with depth, width, clones, symlinks, a nested `.git`, an empty dir and odd names.
    fn sample_tree(root: &Path) {
        for i in 0..40 {
            let d = root.join(format!("pkg-{i}/lib/deep/er"));
            fs::create_dir_all(&d).unwrap();
            for j in 0..(i % 7) {
                fs::write(d.join(format!("f{j}.js")), vec![b'x'; 100 * j + i]).unwrap();
            }
            fs::write(root.join(format!("pkg-{i}/package.json")), format!("{{\"n\":{i}}}")).unwrap();
        }
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::create_dir_all(root.join("pkg-1/.git/objects")).unwrap();
        fs::write(root.join("pkg-1/.git/objects/blob"), vec![9u8; 50_000]).unwrap();
        fs::write(root.join("name with spaces & ünïcode"), vec![1u8; 777]).unwrap();
        random_file(&root.join("big"), MIB4 / 4);
        let _ = Command::new("cp").arg("-c").arg(root.join("big")).arg(root.join("big-clone")).status();
        std::os::unix::fs::symlink(root.join("big"), root.join("link-to-big")).unwrap();
        std::os::unix::fs::symlink(root.join("pkg-2"), root.join("link-to-dir")).unwrap();
    }

    #[test]
    fn parallel_walk_matches_the_reference_walk_exactly() {
        let t = Tmp::new("par");
        sample_tree(&t.0);
        let skip: std::collections::BTreeSet<PathBuf> = [t.0.join("pkg-3"), t.0.join("pkg-4/lib")].into();
        for (sk, label) in [(std::collections::BTreeSet::new(), "all"), (skip, "skip")] {
            let want = reference(&t.0, &sk);
            assert!(want.files > 100 && want.errors == 0, "{label}: {want:?}");
            for threads in [1, 2, 8, 32] {
                assert_eq!(measure_with(&t.0, &sk, threads), want, "{label}, {threads} threads");
            }
        }
    }

    #[test]
    fn unreadable_directory_counts_one_error_and_the_rest_is_measured() {
        use std::os::unix::fs::PermissionsExt;
        let t = Tmp::new("perm");
        fs::create_dir_all(t.0.join("ok")).unwrap();
        fs::write(t.0.join("ok/f"), vec![1u8; 300]).unwrap();
        fs::create_dir_all(t.0.join("locked")).unwrap();
        fs::write(t.0.join("locked/f"), vec![1u8; 300]).unwrap();
        fs::set_permissions(t.0.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let s = measure_with(&t.0, &Default::default(), 4);
        fs::set_permissions(t.0.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!((s.files, s.logical, s.errors), (1, 300, 1), "{s:?}");
    }

    /// Timing on a real tree: `SETU_MEASURE_BENCH=/path cargo test -p setu bench_measure -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_measure() {
        let Some(root) = std::env::var_os("SETU_MEASURE_BENCH").map(PathBuf::from) else { return };
        let none = std::collections::BTreeSet::new();
        // SETU_MEASURE_ONLY_NEW=1 skips the slow reference walk on very large trees.
        let only_new = std::env::var_os("SETU_MEASURE_ONLY_NEW").is_some();
        let t = std::time::Instant::now();
        let old = if only_new { Size::default() } else { reference(&root, &none) };
        let t_old = t.elapsed();
        let threads = std::env::var("SETU_MEASURE_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or_else(default_threads);
        let t = std::time::Instant::now();
        let new = measure_with(&root, &none, threads);
        let t_new = t.elapsed();
        eprintln!("reference: {t_old:?} {old:?}\nparallel bulk ({threads} threads): {t_new:?} {new:?}");
        if !only_new {
            assert_eq!((new.files, new.logical), (old.files, old.logical));
        }
    }

    #[test]
    fn missing_root_is_default() {
        assert_eq!(measure(Path::new("/nonexistent/setu-measure")), Size::default());
    }

    #[test]
    fn logical_sum_and_nested_git_skipped() {
        let t = Tmp::new("sum");
        fs::create_dir_all(t.0.join("a/b")).unwrap();
        fs::write(t.0.join("a/one"), vec![1u8; 1000]).unwrap();
        fs::write(t.0.join("a/b/two"), vec![2u8; 2500]).unwrap();
        fs::create_dir_all(t.0.join("a/.git")).unwrap();
        fs::write(t.0.join("a/.git/obj"), vec![3u8; 99999]).unwrap();
        let s = measure(&t.0);
        assert_eq!(s.logical, 3500);
        assert_eq!(s.files, 2);
        assert_eq!(s.errors, 0);
        assert!(s.private >= 3500 || s.private > 0);
    }

    #[test]
    fn symlinks_not_counted_or_followed() {
        let outside = Tmp::new("out");
        let big = outside.0.join("big");
        random_file(&big, MIB4);
        let inside_dir = outside.0.join("dir");
        fs::create_dir_all(&inside_dir).unwrap();
        fs::write(inside_dir.join("f"), vec![0u8; 5000]).unwrap();
        let t = Tmp::new("sym");
        std::os::unix::fs::symlink(&big, t.0.join("lnk")).unwrap();
        std::os::unix::fs::symlink(&inside_dir, t.0.join("dlnk")).unwrap();
        fs::write(t.0.join("real"), vec![1u8; 10]).unwrap();
        let s = measure(&t.0);
        assert_eq!(s.logical, 10);
        assert_eq!(s.files, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fresh_file_private_is_full() {
        let t = Tmp::new("fresh");
        let f = t.0.join("f");
        random_file(&f, MIB4);
        let p = private_size(&f).unwrap();
        assert!(p >= MIB4 as u64 - 64 * 1024 && p <= MIB4 as u64 + 64 * 1024, "{p}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn clone_private_size() {
        let t = Tmp::new("clone");
        let a = t.0.join("a");
        let b = t.0.join("b");
        random_file(&a, MIB4);
        let st = Command::new("cp").arg("-c").arg(&a).arg(&b).status().unwrap();
        assert!(st.success());
        let (pa, pb) = (private_size(&a).unwrap(), private_size(&b).unwrap());
        if pa >= MIB4 as u64 - 64 * 1024 {
            eprintln!("temp dir is not on APFS; clone semantics unavailable, skipping");
            return;
        }
        assert!(pa < 64 * 1024 && pb < 64 * 1024, "{pa} {pb}");
        let s = measure(&t.0);
        assert_eq!(s.logical, 2 * MIB4 as u64);
        assert!(s.private < 128 * 1024, "{}", s.private);
        fs::remove_file(&a).unwrap();
        let pb = private_size(&b).unwrap();
        assert!(pb >= MIB4 as u64 - 64 * 1024 && pb <= MIB4 as u64 + 64 * 1024, "{pb}");
    }
}

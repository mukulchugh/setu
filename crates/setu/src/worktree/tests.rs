use super::*;
use crate::model::{DiskItem, DiskKind};
use std::fs;
use std::sync::Mutex;

pub(crate) fn g(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always", "-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

pub(crate) struct Fx {
    pub(crate) root: PathBuf,
    pub(crate) origin: PathBuf,
    pub(crate) repo: PathBuf,
    pub(crate) pdir: PathBuf,
    pub(crate) ops: Db,
    pub(crate) logs: PathBuf,
    pub(crate) archives: PathBuf,
    pub(crate) cfg: ProjectConfig,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// origin.git (bare) <- app.git (bare clone WITH a remote-tracking refspec) + app/main worktree.
pub(crate) fn fx(tag: &str) -> Fx {
    let root = canon(&std::env::temp_dir()).join(format!("setu-wt-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let seed = root.join("seed");
    fs::create_dir_all(&seed).unwrap();
    g(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join(".gitignore"), "*.db\n.env.local\n.next/\nnode_modules/\nscratch/\nsetup-*.txt\n").unwrap();
    fs::write(seed.join("README.md"), "hi\n").unwrap();
    g(&seed, &["add", "."]);
    g(&seed, &["commit", "-q", "-m", "init"]);
    g(&root, &["clone", "-q", "--bare", "seed", "origin.git"]);
    g(&root, &["clone", "-q", "--bare", "origin.git", "app.git"]);
    let repo = root.join("app.git");
    g(&repo, &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
    g(&repo, &["fetch", "-q", "origin"]);
    assert!(!g(&repo, &["rev-parse", "origin/main"]).is_empty(), "fixture: origin/main must resolve");
    let pdir = root.join("app");
    g(&repo, &["worktree", "add", "-q", pdir.join("main").to_str().unwrap(), "main"]);
    let cfg = ProjectConfig {
        project: "app".into(),
        repo: repo.clone(),
        domain: "app.local".into(),
        idle: Duration::from_secs(60),
        aliases: vec![],
        max_running: 3,
        ports: vec![],
        env: Default::default(),
        procs: Default::default(),
        presets: vec![],
        disk_items: vec![
            DiskItem { name: "deps".into(), kind: DiskKind::Deps, paths: vec!["node_modules".into()], clean_after: None, install: None, next_to: vec![], contains: vec![] },
            DiskItem { name: "next".into(), kind: DiskKind::Cache, paths: vec![".next".into(), "scratch/.next".into()], clean_after: None, install: None, next_to: vec![], contains: vec![] },
        ],
        stores: vec![],
        worktree: WorktreeCfg { min_free: Some(0), ..Default::default() },
        setup_steps: vec![],
        auto_install: true,
    };
    Fx { origin: root.join("origin.git"), ops: Db::open(&root.join("ops/setu.db")).unwrap(), logs: root.join("logs"), archives: root.join("archives"), root, repo, pdir, cfg }
}

pub(crate) fn new_wt(f: &Fx, branch: &str) -> NewOutcome {
    create(&f.cfg, branch, None, &BTreeSet::new(), &f.ops, &f.logs, |_, _| Ok(BTreeMap::new())).unwrap()
}

#[derive(Default)]
struct Host {
    claim: Option<String>,
    running: Option<String>,
    /// Run the teardown statements, then fail before commit (a crash inside steps 5 to 7).
    fail_commit: bool,
    fail_after: Mutex<Option<Step>>,
    calls: Mutex<Vec<&'static str>>,
}

impl RmHost for Host {
    fn stop(&self) -> Result<()> {
        self.calls.lock().unwrap().push("stop");
        Ok(())
    }
    fn claim_holder(&self) -> Option<String> {
        self.claim.clone()
    }
    fn running(&self) -> Option<String> {
        self.running.clone()
    }
    fn drop_state(&self) -> Result<()> {
        self.calls.lock().unwrap().push("drop");
        Ok(())
    }
    fn release_lease(&self) -> Result<()> {
        self.calls.lock().unwrap().push("lease");
        Ok(())
    }
    fn commit_teardown(&self, db: &Db, extra: &mut dyn FnMut(&crate::db::Conn) -> Result<()>) -> Result<()> {
        db.tx(|tx| {
            extra(tx)?;
            if self.fail_commit {
                bail!("simulated crash before commit");
            }
            Ok(())
        })
    }
    fn after_step(&self, step: Step) -> Result<()> {
        if *self.fail_after.lock().unwrap() == Some(step) {
            bail!("simulated crash after {step:?}");
        }
        Ok(())
    }
}

fn do_rm(f: &Fx, run: &str, wt: &Path, force: bool, host: &Host) -> Result<RmOutcome> {
    let declared = f.cfg.disk_items.clone();
    rm(&RmCtx { project: "app", run, worktree: wt, repo: &f.repo, declared: &declared, archive_root: &f.archives, db: &f.ops, force, host, archive_cap: None, merge_proof: None })
}

fn input() -> GuardInput {
    GuardInput { is_main: false, dirty: Fact::Known(vec![]), unpushed: Fact::Known(vec![]), fetch: Fact::Known(()), procs: vec![], procs_error: None, claim: None, running: None, force: false }
}

fn codes(i: &GuardInput) -> Vec<&'static str> {
    guards(i).into_iter().map(|r| r.code).collect()
}

// ---- guards (pure)

#[test]
fn guards_clean_input_has_no_reasons() {
    assert!(guards(&input()).is_empty());
}

#[test]
fn guards_each_reason() {
    assert_eq!(codes(&GuardInput { is_main: true, ..input() }), ["main"]);
    assert_eq!(codes(&GuardInput { dirty: Fact::Known(vec!["?? a".into()]), ..input() }), ["dirty"]);
    assert_eq!(codes(&GuardInput { dirty: Fact::Unknown("timed out".into()), ..input() }), ["dirty"]);
    assert_eq!(codes(&GuardInput { unpushed: Fact::Known(vec!["abc1234 wip".into()]), ..input() }), ["unpushed"]);
    assert_eq!(codes(&GuardInput { unpushed: Fact::Unknown("x".into()), ..input() }), ["unpushed"]);
    assert_eq!(codes(&GuardInput { fetch: Fact::Unknown("offline".into()), ..input() }), ["fetch"]);
    assert_eq!(codes(&GuardInput { procs: vec![42], ..input() }), ["processes"]);
    assert_eq!(codes(&GuardInput { claim: Some("agent-a".into()), ..input() }), ["claim"]);
    assert_eq!(codes(&GuardInput { running: Some("running".into()), ..input() }), ["running"]);
    let all = GuardInput {
        is_main: true,
        dirty: Fact::Known(vec!["x".into()]),
        unpushed: Fact::Known(vec!["y".into()]),
        fetch: Fact::Unknown("z".into()),
        procs: vec![1],
        procs_error: None,
        claim: Some("a".into()),
        running: Some("running".into()),
        force: false,
    };
    assert_eq!(codes(&all).len(), 7);
}

#[test]
fn force_skips_only_dirty_unpushed_and_fetch() {
    let all = GuardInput {
        is_main: true,
        dirty: Fact::Known(vec!["x".into()]),
        unpushed: Fact::Known(vec!["y".into()]),
        fetch: Fact::Unknown("z".into()),
        procs: vec![1],
        procs_error: None,
        claim: Some("a".into()),
        running: Some("running".into()),
        force: true,
    };
    assert_eq!(codes(&all), ["main", "claim", "running", "processes"]);
    assert_eq!(codes(&GuardInput { force: true, procs_error: Some("unavailable procfs".into()), ..input() }), ["processes"]);
}

// ---- guards (facts from real repos)

#[test]
fn facts_clean_dirty_untracked_unpushed() {
    let f = fx("facts");
    let o = new_wt(&f, "feat/x");
    let ctx = |force| FactCtx { is_main: false, claim: None, running: None, force, skip_procs: true };
    assert!(guards(&collect_facts(&o.path, ctx(false))).is_empty(), "fresh worktree is clean");
    // untracked
    fs::write(o.path.join("new.txt"), "x").unwrap();
    assert_eq!(codes(&collect_facts(&o.path, ctx(false))), ["dirty"]);
    fs::remove_file(o.path.join("new.txt")).unwrap();
    // modified tracked file
    fs::write(o.path.join("README.md"), "changed\n").unwrap();
    assert_eq!(codes(&collect_facts(&o.path, ctx(false))), ["dirty"]);
    g(&o.path, &["commit", "-q", "-am", "local only"]);
    assert_eq!(codes(&collect_facts(&o.path, ctx(false))), ["unpushed"]);
    assert!(guards(&collect_facts(&o.path, ctx(true))).is_empty(), "force skips unpushed");
    // pushing makes it safe, and a merged-away remote branch is verified by the fresh fetch
    g(&o.path, &["push", "-q", "origin", "feat/x"]);
    assert!(guards(&collect_facts(&o.path, ctx(false))).is_empty());
}

#[test]
fn facts_fetch_failure_is_a_reason() {
    let f = fx("fetchfail");
    let o = new_wt(&f, "feat/y");
    g(&f.repo, &["config", "remote.origin.url", "/nonexistent/nowhere.git"]);
    let got = guards(&collect_facts(&o.path, FactCtx { is_main: false, claim: None, running: None, force: false, skip_procs: true }));
    assert!(got.iter().any(|r| r.code == "fetch"), "{got:?}");
}

#[test]
fn facts_detached_head_commit_is_unpushed() {
    let f = fx("detached");
    let o = new_wt(&f, "feat/d");
    g(&o.path, &["checkout", "-q", "--detach"]);
    fs::write(o.path.join("README.md"), "detached work\n").unwrap();
    g(&o.path, &["commit", "-q", "-am", "only on detached head"]);
    let got = guards(&collect_facts(&o.path, FactCtx { is_main: false, claim: None, running: None, force: false, skip_procs: true }));
    assert!(got.iter().any(|r| r.code == "unpushed"), "{got:?}");
}

#[test]
fn facts_process_inside_is_a_reason() {
    let f = fx("proc");
    let o = new_wt(&f, "feat/p");
    let mut child = Command::new("sleep").arg("30").current_dir(&o.path).spawn().unwrap();
    let got = guards(&collect_facts(&o.path, FactCtx { is_main: false, claim: None, running: None, force: false, skip_procs: false }));
    let skipped = guards(&collect_facts(&o.path, FactCtx { is_main: false, claim: None, running: None, force: false, skip_procs: true }));
    let _ = child.kill();
    let _ = child.wait();
    assert!(got.iter().any(|r| r.code == "processes"), "{got:?}");
    assert!(skipped.is_empty());
}

#[test]
fn a_worktree_daemon_is_detached_and_runs_from_its_dependencies() {
    let wt = Path::new("/w/feat-a");
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let nx = a(&["node", "/w/feat-a/node_modules/nx/dist/src/daemon/server/start.js"]);
    assert!(is_worktree_daemon(wt, 1, &nx), "a detached Nx daemon from the worktree's own node_modules");
    assert!(is_worktree_daemon(wt, 1, &a(&["node", "--conditions", "development", "/w/feat-a/apps/web/node_modules/x/d.js"])));
    assert!(!is_worktree_daemon(wt, 4242, &nx), "attached to a live parent (an agent's shell): not ours to stop");
    assert!(!is_worktree_daemon(wt, 1, &a(&["node", "/w/feat-b/node_modules/nx/start.js"])), "another worktree's");
    assert!(!is_worktree_daemon(wt, 1, &a(&["node", "/w/feat-a/scripts/serve.js"])), "the project's own code, not a dependency");
    assert!(!is_worktree_daemon(wt, 1, &a(&["/w/feat-a/node_modules/.bin/x"])), "argv[0] alone is not enough: the program, not a script it runs");
    assert!(!is_worktree_daemon(wt, 1, &a(&["rg", "-n", "x", "."])));
}

/// `setu rm` stops a daemon the worktree left behind (an Nx daemon, say) instead of refusing,
/// and still refuses for anything else working in the worktree.
#[cfg(target_os = "macos")]
#[test]
fn rm_stops_the_worktrees_own_daemons() {
    // Stopping a daemon writes a history event to the database under SETU_HOME: hold the shared
    // sandbox so that write lands here, never in another test's home.
    let _sb = crate::env::tests::sandbox();
    let f = fx("daemons");
    let o = new_wt(&f, "feat/d");
    let w = o.path.canonicalize().unwrap();
    let script = w.join("node_modules/tool/daemon.sh");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(&script, "sleep 30\n").unwrap();
    // Detach it the way tool daemons do: the starting shell exits, launchd adopts it.
    Command::new("sh").arg("-c").arg(format!("nohup sh {} >/dev/null 2>&1 &", script.display())).current_dir(&w).status().unwrap();
    let mut daemon = None;
    for _ in 0..50 {
        daemon = crate::procinfo::pids_with_cwd_under(&w).into_iter().find(|p| crate::procinfo::args(*p).is_some_and(|a| a.iter().any(|x| x.ends_with("daemon.sh"))));
        if daemon.is_some_and(|p| crate::procinfo::ident(p).is_some_and(|i| i.ppid == 1)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let daemon = daemon.expect("the test daemon started");
    let h = Host::default();
    do_rm(&f, "feat-d", &o.path, false, &h).unwrap();
    assert!(!o.path.exists(), "the worktree is removed");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!crate::procinfo::alive(daemon), "its daemon was stopped");
}

// ---- base, new

#[test]
fn base_resolution() {
    let f = fx("base");
    assert_eq!(resolve_base(&f.repo, &WorktreeCfg::default(), None).unwrap(), "origin/main");
    // origin grows a staging branch; after a fetch it wins
    g(&f.origin, &["branch", "staging", "main"]);
    g(&f.repo, &["fetch", "-q", "origin"]);
    assert_eq!(resolve_base(&f.repo, &WorktreeCfg::default(), None).unwrap(), "origin/staging");
    let cfg = WorktreeCfg { base: Some("origin/main".into()), ..Default::default() };
    assert_eq!(resolve_base(&f.repo, &cfg, None).unwrap(), "origin/main");
    assert_eq!(resolve_base(&f.repo, &cfg, Some("origin/staging")).unwrap(), "origin/staging", "--from beats config");
    assert!(resolve_base(&f.repo, &cfg, Some("origin/nope")).is_err());
    assert!(resolve_base(&f.repo, &cfg, Some("--upload-pack=x")).is_err());
}

#[test]
fn a_local_branch_name_resolves_to_origin_unless_it_has_commits_of_its_own() {
    let f = fx("stale-local");
    let main = WorktreeCfg::default();
    // Same commit: origin/main has everything local main has.
    assert_eq!(resolve_base(&f.repo, &main, Some("main")).unwrap(), "origin/main");
    // origin moves on; the fetch updates origin/main but never local main.
    let seed = f.root.join("seed");
    fs::write(seed.join("later.txt"), "later\n").unwrap();
    g(&seed, &["add", "."]);
    g(&seed, &["commit", "-q", "-m", "later"]);
    g(&seed, &["push", "-q", f.origin.to_str().unwrap(), "main"]);
    g(&f.repo, &["fetch", "-q", "origin"]);
    assert_ne!(g(&f.repo, &["rev-parse", "main"]), g(&f.repo, &["rev-parse", "origin/main"]), "fixture: local main is behind");
    assert_eq!(resolve_base(&f.repo, &main, Some("main")).unwrap(), "origin/main", "--from main is not stale");
    let cfg = WorktreeCfg { base: Some("main".into()), ..Default::default() };
    assert_eq!(resolve_base(&f.repo, &cfg, None).unwrap(), "origin/main", "[worktree] base = \"main\" is not stale either");
    // Explicit remote refs and commits are untouched.
    assert_eq!(resolve_base(&f.repo, &main, Some("origin/main")).unwrap(), "origin/main");
    // A local branch with no origin counterpart is used as named.
    g(&f.repo, &["branch", "solo", "main"]);
    assert_eq!(resolve_base(&f.repo, &main, Some("solo")).unwrap(), "solo");
    // Local commits of its own: used as named, never silently dropped.
    let wt = f.pdir.join("main");
    fs::write(wt.join("mine.txt"), "mine\n").unwrap();
    g(&wt, &["add", "."]);
    g(&wt, &["commit", "-q", "-m", "mine"]);
    assert_eq!(resolve_base(&f.repo, &main, Some("main")).unwrap(), "main");
}

#[test]
fn new_links_copies_runs_setup_and_stays_clean() {
    let mut f = fx("new");
    let main = f.pdir.join("main");
    fs::write(main.join(".env.local"), "TOKEN=fake\n").unwrap();
    fs::write(main.join("seed.db"), "seed-data").unwrap();
    fs::write(main.join("README.md"), "tracked\n").unwrap();
    f.cfg.worktree.link = vec![".env.local".into(), "missing.env".into()];
    f.cfg.worktree.copy = vec!["seed.db".into(), "README.md".into()];
    f.cfg.setup_steps = vec![
        SetupStep { name: "one".into(), run: "echo step-one-out; echo $SETU_TEST > setup-1.txt".into(), inputs: vec![] },
        SetupStep { name: "two".into(), run: "echo two > setup-2.txt".into(), inputs: vec![] },
    ];
    let out = create(&f.cfg, "feat/x", None, &BTreeSet::new(), &f.ops, &f.logs, |p, run| {
        assert_eq!(run, "feat-x");
        assert!(p.exists());
        Ok(BTreeMap::from([("SETU_TEST".to_string(), "from-run-env".to_string())]))
    })
    .unwrap();
    assert_eq!(out.base, "origin/main");
    assert_eq!(out.path, canon(&f.pdir.join("feat/x")));
    assert!(fs::symlink_metadata(out.path.join(".env.local")).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(out.path.join(".env.local")).unwrap(), "TOKEN=fake\n");
    assert_eq!(fs::read_to_string(out.path.join("seed.db")).unwrap(), "seed-data");
    assert!(!fs::symlink_metadata(out.path.join("seed.db")).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(out.path.join("README.md")).unwrap(), "hi\n", "tracked files are not copied over the checkout");
    assert!(out.warnings.iter().any(|w| w.contains("missing.env")));
    assert!(out.warnings.iter().any(|w| w.contains("README.md") && w.contains("not git-ignored")));
    assert_eq!(out.setup.len(), 2);
    assert_eq!(fs::read_to_string(out.path.join("setup-1.txt")).unwrap().trim(), "from-run-env");
    let log = fs::read_to_string(out.setup_log.unwrap()).unwrap();
    assert!(log.contains("step-one-out") && log.contains("setup two ok"), "{log}");
    assert_eq!(g(&out.path, &["status", "--porcelain"]), "", "links and setup output must not make the worktree dirty");
    assert!(g(&out.path, &["rev-parse", "--abbrev-ref", "HEAD"]).contains("feat/x"));
}

#[test]
fn new_refusals_and_failing_setup_keeps_worktree() {
    let mut f = fx("newbad");
    let run = |f: &Fx, b: &str, existing: &BTreeSet<String>| create(&f.cfg, b, None, existing, &f.ops, &f.logs, |_, _| Ok(BTreeMap::new()));
    assert!(run(&f, "-x", &BTreeSet::new()).is_err());
    assert!(run(&f, "bad name", &BTreeSet::new()).is_err());
    assert!(run(&f, "a..b", &BTreeSet::new()).is_err());
    assert!(run(&f, "main", &BTreeSet::new()).unwrap_err().to_string().contains("main worktree"), "main is reserved");
    new_wt(&f, "feat/a");
    assert!(run(&f, "feat/a", &BTreeSet::new()).is_err(), "existing worktree");
    g(&f.repo, &["branch", "old-branch", "main"]);
    assert!(run(&f, "old-branch", &BTreeSet::new()).unwrap_err().to_string().contains("restore"));
    assert!(run(&f, "feat/b", &BTreeSet::from(["app/feat-b".to_string()])).unwrap_err().to_string().contains("already exists"));
    // run-name collision with a different path: feat-c vs feat/c
    new_wt(&f, "feat-c");
    assert!(run(&f, "feat/c", &BTreeSet::new()).is_err());
    // disk floor
    f.cfg.worktree.min_free = Some(u64::MAX);
    assert!(run(&f, "feat/d", &BTreeSet::new()).unwrap_err().to_string().contains("free"));
    f.cfg.worktree.min_free = Some(0);
    // failing setup leaves the worktree in place and says so
    f.cfg.setup_steps = vec![SetupStep { name: "boom".into(), run: "exit 3".into(), inputs: vec![] }];
    let e = run(&f, "feat/e", &BTreeSet::new()).unwrap_err();
    assert!(format!("{e:#}").contains("boom") && format!("{e:#}").contains("kept"), "{e:#}");
    assert!(f.pdir.join("feat/e").exists());
    // a pending removal blocks new
    let key = "app/feat-f";
    let rec = OpRecord { version: 1, id: "x".into(), project: "app".into(), run: "feat-f".into(), worktree: f.pdir.join("feat/f"), branch: None, head: None, step: Step::Archive, archive: None, archived_files: 0, started: 0, updated: 0, finished: None, last_error: None, backup_ref: None, delete_started: false, trashed: None };
    save_op(&f.ops, &rec).unwrap();
    assert!(pending_removal(&f.ops, key));
    assert!(run(&f, "feat/f", &BTreeSet::new()).unwrap_err().to_string().contains("pending"));
}

#[test]
fn new_tracks_an_existing_remote_branch() {
    let f = fx("remotebranch");
    let o = new_wt(&f, "feat/r");
    fs::write(o.path.join("a.txt"), "a").unwrap();
    g(&o.path, &["add", "."]);
    g(&o.path, &["commit", "-q", "-m", "a"]);
    g(&o.path, &["push", "-q", "origin", "feat/r"]);
    // remove the local worktree and branch, keep the remote branch
    g(&f.repo, &["worktree", "remove", "--force", o.path.to_str().unwrap()]);
    g(&f.repo, &["branch", "-D", "feat/r"]);
    let again = new_wt(&f, "feat/r");
    assert_eq!(again.base, "origin/feat/r");
    assert!(again.path.join("a.txt").exists());
}

#[test]
fn adopt_and_scratch_patterns_are_validated_and_match_segment_by_segment() {
    for ok in ["/tmp/merge-check-*", "~/Work/agents/*/task/*", "/private/tmp/x?"] {
        validate_path_pattern(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in ["tmp/x", "/", "/*", "/tmp/*", "~/*/x", "/tmp//x", "/tmp/../x", "/a/b/**", "~"] {
        assert!(validate_path_pattern(bad).is_err(), "{bad} should be refused");
    }
    let d = canon(&std::env::temp_dir()).join(format!("setu-pat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let w = d.join("checks/merge-check-ab12");
    std::fs::create_dir_all(&w).unwrap();
    let pat = |p: &str| vec![format!("{}/{p}", d.display())];
    assert!(path_matches(&pat("checks/merge-check-*"), &w));
    assert!(path_matches(&pat("*/merge-check-????"), &w));
    assert!(!path_matches(&pat("checks/merge-*-x"), &w));
    // Same number of segments only: a pattern for the parent does not match a child.
    assert!(!path_matches(&pat("checks"), &w));
    assert!(!path_matches(&pat("checks/merge-check-ab12/*"), &w));
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(target_os = "macos")]
#[test]
fn a_tmp_pattern_matches_the_resolved_private_tmp_path() {
    let w = std::path::PathBuf::from(format!("/tmp/setu-pat-{}", std::process::id()));
    std::fs::create_dir_all(&w).unwrap();
    let real = w.canonicalize().unwrap();
    assert!(real.starts_with("/private/tmp"));
    assert!(path_matches(&["/tmp/setu-pat-*".to_string()], &real));
    assert!(path_matches(&["/private/tmp/setu-pat-*".to_string()], &w));
    let _ = std::fs::remove_dir_all(&w);
}

#[test]
fn adopt_checks_membership_only() {
    let f = fx("adopt");
    let o = new_wt(&f, "feat/ad");
    let (p, run) = adopt_check(&f.cfg, &o.path).unwrap();
    assert_eq!(run, "feat-ad");
    assert_eq!(p, o.path);
    assert!(adopt_check(&f.cfg, &f.root).is_err());
}

// ---- archive selection

#[test]
fn archive_selection_honours_item_markers() {
    let f = fx("selmark");
    let o = new_wt(&f, "feat/m");
    let w = &o.path;
    // scratch/ is ignored. web/dist sits beside a package.json; tools/dist does not.
    for p in ["scratch/web/package.json", "scratch/web/dist/main.js", "scratch/tools/dist/notes.txt"] {
        fs::create_dir_all(w.join(p).parent().unwrap()).unwrap();
        fs::write(w.join(p), "x").unwrap();
    }
    let dist = DiskItem { name: "js-dist".into(), kind: crate::model::DiskKind::Output, paths: vec!["scratch/*/dist".into()], clean_after: None, install: None, next_to: vec!["package.json".into()], contains: vec![] };
    let got: Vec<String> = irreplaceable(w, &[dist]).unwrap().iter().map(|p| p.to_string_lossy().trim_end_matches('/').to_string()).collect();
    assert!(!got.iter().any(|p| p.starts_with("scratch/web/dist")), "build output beside its marker is regenerable: {got:?}");
    assert!(got.iter().any(|p| p.starts_with("scratch/tools/dist") || p == "scratch/tools"), "an unmarked dist is archived: {got:?}");
    assert!(got.iter().any(|p| p == "scratch/web/package.json"), "{got:?}");
}

/// A production Next.js build is regenerable and stays out of the archive; secrets beside it,
/// and a look-alike folder without the build's BUILD_ID, are still archived.
#[test]
fn archive_skips_next_build_output_but_keeps_secrets() {
    let f = fx("nextout");
    let o = new_wt(&f, "feat/n");
    let w = &o.path;
    for (p, c) in [
        ("scratch/web/.next/BUILD_ID", "b1"),
        ("scratch/web/.next/server/app.js", "server"),
        ("scratch/web/.next/static/chunk.js", "static"),
        ("scratch/web/.next/routes-manifest.json", "{}"),
        ("scratch/web/.env.local", "secret"),
        ("scratch/lookalike/.next/server/notes.txt", "hand made"),
    ] {
        fs::create_dir_all(w.join(p).parent().unwrap()).unwrap();
        fs::write(w.join(p), c).unwrap();
    }
    let (_, declared, _) = crate::presets::resolve(&["next".into()], None, &[], &[]).unwrap();
    let got: Vec<String> = irreplaceable(w, &declared).unwrap().iter().map(|p| p.to_string_lossy().trim_end_matches('/').to_string()).collect();
    assert!(!got.iter().any(|p| p.contains("web/.next/server") || p.contains("web/.next/static")), "build output is regenerable: {got:?}");
    assert!(got.iter().any(|p| p == "scratch/web/.env.local"), "a secret beside the build is archived: {got:?}");
    assert!(got.iter().any(|p| p == "scratch/web/.next/BUILD_ID" || p == "scratch/web/.next/routes-manifest.json"), "{got:?}");
    assert!(got.iter().any(|p| p.starts_with("scratch/lookalike")), "a .next without BUILD_ID is not a build: {got:?}");
}

#[test]
fn archive_selection_excludes_declared_and_deps_includes_the_rest() {
    let f = fx("select");
    let o = new_wt(&f, "feat/s");
    let w = &o.path;
    for (p, c) in [
        (".env.local", "secret"),
        ("local.db", "db"),
        (".next/cache/c.bin", "cache"),
        ("node_modules/pkg/i.js", "dep"),
        ("scratch/keep.txt", "keep me"),
        ("scratch/.next/cache/z", "regen"),
        ("nested/node_modules/x/y", "dep2"),
    ] {
        fs::create_dir_all(w.join(p).parent().unwrap()).unwrap();
        fs::write(w.join(p), c).unwrap();
    }
    // nested/ is only partially ignored, so git lists node_modules itself, which we skip
    std::os::unix::fs::symlink(f.pdir.join("main/README.md"), w.join("link.db")).unwrap();
    let declared = f.cfg.disk_items.clone();
    let got: Vec<String> = irreplaceable(w, &declared).unwrap().iter().map(|p| p.to_string_lossy().into_owned()).collect();
    assert!(got.contains(&".env.local".to_string()), "{got:?}");
    assert!(got.contains(&"local.db".to_string()), "{got:?}");
    assert!(got.contains(&"scratch/keep.txt".to_string()), "directory containing a declared path is expanded: {got:?}");
    for bad in [".next", "node_modules", "scratch/.next", "scratch", "link.db", "nested", "nested/node_modules"] {
        assert!(!got.iter().any(|p| p.trim_end_matches('/') == bad), "{bad} must not be archived whole: {got:?}");
    }
    assert!(!got.iter().any(|p| p.contains("node_modules") || p.contains(".next")), "{got:?}");
    // the tar holds exactly the selection and keeps content
    let dest = f.archives.join("app/feat-s/t1.tar");
    let rels = irreplaceable(w, &declared).unwrap();
    write_archive(w, &rels, &dest).unwrap();
    assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
    let listing = String::from_utf8(Command::new("tar").arg("-tf").arg(&dest).output().unwrap().stdout).unwrap();
    assert!(listing.contains("local.db") && listing.contains(".env.local") && listing.contains("scratch/keep.txt"), "{listing}");
    assert!(!listing.contains("node_modules") && !listing.contains("c.bin") && !listing.contains("regen"), "{listing}");
    assert_eq!(latest_archive(&f.archives, "app", "feat-s"), Some(dest));
}

// ---- rm

#[test]
fn rm_happy_path_archives_removes_keeps_branch_and_is_idempotent() {
    let f = fx("rm");
    let o = new_wt(&f, "feat/rm");
    fs::write(o.path.join("local.db"), "precious").unwrap();
    fs::create_dir_all(o.path.join("node_modules/p")).unwrap();
    fs::write(o.path.join("node_modules/p/i.js"), "x").unwrap();
    let host = Host::default();
    let out = do_rm(&f, "feat-rm", &o.path, false, &host).unwrap();
    assert!(out.removed && !out.already);
    assert_eq!(out.archived_files, 1);
    let arch = out.archive.clone().unwrap();
    assert!(arch.exists() && arch.starts_with(&f.archives));
    assert!(!o.path.exists());
    assert!(!f.pdir.join("feat").exists(), "empty parent of a nested branch is tidied");
    assert!(!worktree_entries(&f.repo).unwrap().iter().any(|(p, _)| canon(p) == o.path));
    g(&f.repo, &["show-ref", "--verify", "refs/heads/feat/rm"]); // branch kept
    assert_eq!(*host.calls.lock().unwrap(), ["stop", "drop", "lease"]);
    let marker = load_op(&f.ops, "app/feat-rm").unwrap().unwrap();
    assert_eq!(marker.step, Step::Done);
    assert_eq!(marker.branch.as_deref(), Some("feat/rm"));
    let again = do_rm(&f, "feat-rm", &o.path, false, &host).unwrap();
    assert!(again.already);
    assert_eq!(host.calls.lock().unwrap().len(), 3, "a finished removal repeats nothing");
}

#[test]
fn rm_of_a_recreated_checkout_removes_it_instead_of_answering_already() {
    let f = fx("rmagain");
    let o = new_wt(&f, "feat/again");
    let host = Host::default();
    assert!(!do_rm(&f, "feat-again", &o.path, false, &host).unwrap().already);
    assert!(!o.path.exists());
    // The same branch is checked out again at the same path, under the same run name.
    g(&f.repo, &["worktree", "add", "-q", &o.path.to_string_lossy(), "feat/again"]);
    assert!(o.path.is_dir());
    let first = load_op(&f.ops, "app/feat-again").unwrap().unwrap();
    // With local work in it, the recreated checkout is refused, and the old record is untouched.
    fs::write(o.path.join("wip.txt"), "unsaved").unwrap();
    assert!(do_rm(&f, "feat-again", &o.path, false, &host).is_err());
    assert!(o.path.join("wip.txt").exists());
    let kept = load_op(&f.ops, "app/feat-again").unwrap().unwrap();
    assert_eq!((kept.id, kept.step), (first.id.clone(), Step::Done), "a refusal persists nothing");
    fs::remove_file(o.path.join("wip.txt")).unwrap();
    let out = do_rm(&f, "feat-again", &o.path, false, &host).unwrap();
    assert!(out.removed && !out.already, "{out:?}");
    assert!(!o.path.exists(), "the recreated checkout is removed");
    assert_eq!(load_op(&f.ops, "app/feat-again").unwrap().unwrap().step, Step::Done);
    // With the checkout gone, a repeat is the ordinary idempotent answer again.
    assert!(do_rm(&f, "feat-again", &o.path, false, &host).unwrap().already);
}

#[test]
fn rm_refusals_persist_nothing_and_force_is_narrow() {
    let f = fx("rmrefuse");
    let o = new_wt(&f, "feat/n");
    let host = Host::default();
    // dirty with an untracked file
    fs::write(o.path.join("u.txt"), "u").unwrap();
    let e = do_rm(&f, "feat-n", &o.path, false, &host).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "dirty"));
    assert!(load_op(&f.ops, "app/feat-n").unwrap().is_none(), "invariant 10: nothing persisted");
    assert!(host.calls.lock().unwrap().is_empty(), "nothing stopped before the preflight passes");
    assert!(o.path.exists());
    // a live claim refuses even with force
    let claimed = Host { claim: Some("agent-a".into()), ..Default::default() };
    let e = do_rm(&f, "feat-n", &o.path, true, &claimed).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "claim"));
    assert!(o.path.exists() && load_op(&f.ops, "app/feat-n").unwrap().is_none());
    // main is never removed, forced or not
    let main = f.pdir.join("main");
    for force in [false, true] {
        let e = do_rm(&f, "main", &main, force, &host).unwrap_err();
        assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "main"));
    }
    assert!(main.exists());
    // force removes a dirty tree and still archives ignored data
    fs::write(o.path.join("local.db"), "keep").unwrap();
    let out = do_rm(&f, "feat-n", &o.path, true, &host).unwrap();
    assert!(out.removed && out.archive.is_some());
    assert!(!o.path.exists());
}

#[test]
fn rm_blocked_while_the_run_is_up_after_stop() {
    let f = fx("rmrunning");
    let o = new_wt(&f, "feat/u");
    let host = Host { running: Some("running".into()), ..Default::default() };
    let e = do_rm(&f, "feat-u", &o.path, false, &host).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "running"));
    // the record sits at Guards, so a retry after the run is really stopped completes
    assert_eq!(load_op(&f.ops, "app/feat-u").unwrap().unwrap().step, Step::Guards);
    assert!(o.path.exists());
    let ok = Host::default();
    assert!(do_rm(&f, "feat-u", &o.path, false, &ok).unwrap().removed);
}

#[test]
fn rm_crash_after_archive_resumes_without_a_second_archive() {
    let f = fx("rmcrash");
    let o = new_wt(&f, "feat/c1");
    fs::write(o.path.join("local.db"), "precious").unwrap();
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Archive);
    let e = do_rm(&f, "feat-c1", &o.path, false, &crashy).unwrap_err();
    assert!(e.to_string().contains("simulated crash"));
    let rec = load_op(&f.ops, "app/feat-c1").unwrap().unwrap();
    assert_eq!(rec.step, Step::Remove, "the archive step was recorded as complete");
    assert!(o.path.exists(), "nothing removed yet");
    let archive = rec.archive.clone().unwrap();
    assert!(archive.exists());
    assert!(pending_removal(&f.ops, "app/feat-c1"));
    // retry with a healthy host: resumes at Remove, does not stop or archive again
    let ok = Host::default();
    let out = do_rm(&f, "feat-c1", &o.path, false, &ok).unwrap();
    assert!(out.removed);
    assert_eq!(out.archive, Some(archive.clone()));
    assert_eq!(*ok.calls.lock().unwrap(), ["drop", "lease"], "stop was already recorded");
    assert!(!o.path.exists());
    let tars: Vec<_> = fs::read_dir(archive.parent().unwrap()).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "tar")).collect();
    assert_eq!(tars.len(), 1, "exactly one archive");
    assert!(!pending_removal(&f.ops, "app/feat-c1"));
}

/// A crash after the archive step, then the record marked as if `git worktree remove` had
/// started (and timed out), with one tracked file already gone.
fn half_deleted(f: &Fx, name: &str, branch: &str, started: bool) -> PathBuf {
    let o = new_wt(f, branch);
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Archive);
    assert!(do_rm(f, name, &o.path, false, &crashy).is_err());
    let key = format!("app/{name}");
    let mut rec = load_op(&f.ops, &key).unwrap().unwrap();
    rec.delete_started = started;
    save_op(&f.ops, &rec).unwrap();
    let tracked = g(&o.path, &["ls-files"]);
    fs::remove_file(o.path.join(tracked.lines().next().unwrap())).unwrap();
    o.path
}

#[test]
fn a_removal_interrupted_mid_delete_resumes_without_force() {
    let f = fx("rmhalf");
    let p = half_deleted(&f, "feat-h", "feat/h", true);
    let out = do_rm(&f, "feat-h", &p, false, &Host::default()).unwrap();
    assert!(out.removed && !p.exists());
    assert!(!pending_removal(&f.ops, "app/feat-h"));
}

#[test]
fn a_half_deleted_checkout_with_real_changes_is_still_refused() {
    let f = fx("rmhalfdirty");
    let p = half_deleted(&f, "feat-d", "feat/d", true);
    fs::write(p.join("new-work.txt"), "keep me").unwrap();
    let e = do_rm(&f, "feat-d", &p, false, &Host::default()).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "dirty"), "{e}");
    assert!(p.join("new-work.txt").exists());
}

#[test]
fn deleted_tracked_files_block_removal_when_no_delete_was_started() {
    let f = fx("rmnodelete");
    let p = half_deleted(&f, "feat-n", "feat/n", false);
    let e = do_rm(&f, "feat-n", &p, false, &Host::default()).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "dirty"), "{e}");
    assert!(p.exists());
}

fn trash_entries(f: &Fx) -> Vec<PathBuf> {
    fs::read_dir(trash_root(&f.repo)).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

#[test]
fn rm_moves_the_checkout_to_the_trash_and_the_sweeper_deletes_it() {
    let f = fx("rmtrash");
    let o = new_wt(&f, "feat/t");
    fs::write(o.path.join("local.db"), "irreplaceable").unwrap();
    let out = do_rm(&f, "feat-t", &o.path, false, &Host::default()).unwrap();
    assert!(out.removed && out.freeing_in_background && !o.path.exists());
    assert!(!is_registered(&f.repo, &o.path).unwrap());
    // the branch is free again, and restore brings the worktree and its archived files back
    let r = restore(&f.cfg, "feat-t", &f.ops, &f.archives).unwrap();
    assert_eq!(fs::read_to_string(r.path.join("local.db")).unwrap(), "irreplaceable");
    // whatever the background sweeper has not deleted yet, a sweep finishes
    sweep_trash(&f.repo);
    assert!(trash_entries(&f).is_empty(), "{:?}", trash_entries(&f));
}

#[test]
fn a_locked_worktree_is_refused_and_left_in_place() {
    let f = fx("rmlocked");
    let o = new_wt(&f, "feat/l");
    g(&f.repo, &["worktree", "lock", o.path.to_str().unwrap()]);
    let e = do_rm(&f, "feat-l", &o.path, false, &Host::default()).unwrap_err();
    assert!(e.to_string().contains("locked"), "{e}");
    assert!(o.path.exists() && is_registered(&f.repo, &o.path).unwrap());
    assert!(trash_entries(&f).is_empty());
}

#[test]
fn a_crash_between_the_move_and_prune_completes_on_retry() {
    let f = fx("rmmoved");
    let o = new_wt(&f, "feat/m");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Archive);
    assert!(do_rm(&f, "feat-m", &o.path, false, &crashy).is_err());
    // the move happened, then the process died before `git worktree prune`
    let rec = load_op(&f.ops, "app/feat-m").unwrap().unwrap();
    assert!(move_to_trash(&f.repo, &o.path, &rec.id).is_some());
    let out = do_rm(&f, "feat-m", &o.path, false, &Host::default()).unwrap();
    assert!(out.removed && !is_registered(&f.repo, &o.path).unwrap());
    assert!(!pending_removal(&f.ops, "app/feat-m"));
}

#[test]
fn without_a_usable_trash_rm_falls_back_to_git_worktree_remove() {
    let f = fx("rmnotrash");
    let o = new_wt(&f, "feat/x");
    fs::write(trash_root(&f.repo), "not a directory").unwrap();
    let out = do_rm(&f, "feat-x", &o.path, false, &Host::default()).unwrap();
    assert!(out.removed && !out.freeing_in_background && !o.path.exists());
    assert!(trash_root(&f.repo).is_file(), "left alone");
}

#[test]
fn a_half_deleted_checkout_also_resumes_on_the_fallback_path() {
    let f = fx("rmhalffallback");
    let p = half_deleted(&f, "feat-hf", "feat/hf", true);
    fs::write(trash_root(&f.repo), "not a directory").unwrap();
    let out = do_rm(&f, "feat-hf", &p, false, &Host::default()).unwrap();
    assert!(out.removed && !out.freeing_in_background && !p.exists());
}

#[test]
fn a_sweep_deletes_every_tree_even_with_more_trees_than_deleters() {
    let f = fx("rmsweepmany");
    let n = crate::settings::trash_deleters() * 2 + 1;
    for i in 0..n {
        fs::create_dir_all(trash_root(&f.repo).join(format!("old-{i}/deep/er"))).unwrap();
        fs::write(trash_root(&f.repo).join(format!("old-{i}/deep/er/file")), "x").unwrap();
    }
    assert_eq!(sweep_trash(&f.repo), n);
    assert!(trash_entries(&f).is_empty());
}

#[test]
fn the_sweeper_never_follows_links() {
    use std::os::unix::fs::symlink;
    let f = fx("rmsweeplinks");
    let outside = f.root.join("outside");
    fs::create_dir_all(outside.join("keep")).unwrap();
    fs::write(outside.join("keep/file"), "k").unwrap();
    // a symlinked trash root is not swept at all
    symlink(&outside, trash_root(&f.repo)).unwrap();
    assert_eq!(sweep_trash(&f.repo), 0);
    fs::remove_file(trash_root(&f.repo)).unwrap();
    // inside a real trash, a symlinked entry is left alone; a real directory is deleted
    fs::create_dir_all(trash_root(&f.repo).join("old-checkout/sub")).unwrap();
    symlink(outside.join("keep"), trash_root(&f.repo).join("link")).unwrap();
    assert_eq!(sweep_trash(&f.repo), 1);
    assert!(outside.join("keep/file").exists());
    assert!(fs::symlink_metadata(trash_root(&f.repo).join("link")).is_ok());
}

#[test]
fn rm_crash_before_archive_and_vanished_checkout_still_complete() {
    let f = fx("rmvanish");
    let o = new_wt(&f, "feat/v");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Stop);
    assert!(do_rm(&f, "feat-v", &o.path, false, &crashy).is_err());
    assert_eq!(load_op(&f.ops, "app/feat-v").unwrap().unwrap().step, Step::Guards);
    // the checkout disappears behind our back
    fs::remove_dir_all(&o.path).unwrap();
    let ok = Host::default();
    let out = do_rm(&f, "feat-v", &o.path, false, &ok).unwrap();
    assert!(out.removed);
    assert_eq!(*ok.calls.lock().unwrap(), ["drop", "lease"]);
    assert!(!worktree_entries(&f.repo).unwrap().iter().any(|(p, _)| canon(p) == canon(&o.path) || p.ends_with("feat/v")));
}

fn seed_state(f: &Fx, key: &str, port: i64) {
    f.ops
        .tx(|tx| {
            tx.execute("INSERT INTO runs (key, project, run, spec_json, status, procs_json) VALUES (?1, 'app', ?2, '{}', 'stopped', '[]')", crate::db::params![key, key.trim_start_matches("app/")])?;
            tx.execute("INSERT INTO leases (run_key, name, port) VALUES (?1, 'web', ?2)", crate::db::params![key, port])?;
            tx.execute("INSERT INTO claims (run_key, holder, since, heartbeat) VALUES (?1, 'gone', 1, 1)", [key])?;
            Ok(())
        })
        .unwrap();
}

fn rows(f: &Fx, key: &str) -> (i64, i64, i64) {
    f.ops
        .with(|c| {
            let n = |t: &str, col: &str| c.scalar_i64(&format!("SELECT count(*) FROM {t} WHERE {col} = ?1"), [key]);
            Ok((n("runs", "key")?, n("leases", "run_key")?, n("claims", "run_key")?))
        })
        .unwrap()
}

#[test]
fn rm_steps_5_to_7_commit_together_and_a_crash_inside_rolls_back() {
    let f = fx("rmtx");
    let o = new_wt(&f, "feat/t");
    seed_state(&f, "app/feat-t", 4500);
    // a crash after the statements but before the commit: nothing changed, the record still says DropState
    let crashy = Host { fail_commit: true, ..Default::default() };
    let e = do_rm(&f, "feat-t", &o.path, false, &crashy).unwrap_err();
    assert!(e.to_string().contains("simulated crash before commit"), "{e:#}");
    assert_eq!(rows(&f, "app/feat-t"), (1, 1, 1), "run, lease and claim survive a rolled-back teardown");
    let rec = load_op(&f.ops, "app/feat-t").unwrap().unwrap();
    assert_eq!(rec.step, Step::DropState);
    assert!(pending_removal(&f.ops, "app/feat-t"));
    // retry with a healthy host completes all three steps at once
    let ok = Host::default();
    assert!(do_rm(&f, "feat-t", &o.path, false, &ok).unwrap().removed);
    assert_eq!(*ok.calls.lock().unwrap(), ["drop", "lease"], "stop was already recorded");
    assert_eq!(rows(&f, "app/feat-t"), (0, 0, 0));
    assert_eq!(load_op(&f.ops, "app/feat-t").unwrap().unwrap().step, Step::Done);
    assert!(!pending_removal(&f.ops, "app/feat-t"));
}

#[test]
fn rm_crash_after_the_teardown_commit_leaves_a_finished_record() {
    for hook in [Step::DropState, Step::ReleaseLease, Step::Marker] {
        let f = fx("rmtx2");
        let o = new_wt(&f, "feat/t2");
        seed_state(&f, "app/feat-t2", 4501);
        let crashy = Host::default();
        *crashy.fail_after.lock().unwrap() = Some(hook);
        assert!(do_rm(&f, "feat-t2", &o.path, false, &crashy).is_err());
        // committed as one unit regardless of where the process died afterwards
        assert_eq!(rows(&f, "app/feat-t2"), (0, 0, 0), "{hook:?}");
        assert_eq!(load_op(&f.ops, "app/feat-t2").unwrap().unwrap().step, Step::Done);
        let again = do_rm(&f, "feat-t2", &o.path, false, &Host::default()).unwrap();
        assert!(again.already);
    }
}

#[test]
fn a_claim_taken_while_guards_ran_blocks_the_transition() {
    let f = fx("rmclaim");
    let o = new_wt(&f, "feat/cl");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Stop);
    assert!(do_rm(&f, "feat-cl", &o.path, false, &crashy).is_err());
    // review #3: while the removal is pending the claim API refuses new claims
    let e = crate::claims::claim(&f.ops, "app/feat-cl", "agent-z", None, crate::claims::now()).unwrap_err();
    assert!(e.to_string().contains("being removed"), "{e:#}");
    assert!(crate::claims::get(&f.ops, "app/feat-cl").unwrap().is_none());
    // a claim row that got in some other way (older data) still blocks the Guards -> Archive transition
    f.ops.with(|c| c.execute("INSERT INTO claims (run_key, holder, since, heartbeat) VALUES ('app/feat-cl', 'agent-z', ?1, ?1)", [crate::claims::now() as i64])).unwrap();
    let e = do_rm(&f, "feat-cl", &o.path, false, &Host::default()).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "claim"), "{e:#}");
    assert_eq!(load_op(&f.ops, "app/feat-cl").unwrap().unwrap().step, Step::Guards, "the transition was not recorded");
    assert!(o.path.exists());
    crate::claims::release(&f.ops, "app/feat-cl", None, crate::claims::now()).unwrap();
    assert!(do_rm(&f, "feat-cl", &o.path, false, &Host::default()).unwrap().removed);
}

#[test]
fn rm_refuses_a_replacement_checkout_at_the_same_path() {
    let f = fx("rmswap");
    let o = new_wt(&f, "feat/w");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Archive);
    assert!(do_rm(&f, "feat-w", &o.path, false, &crashy).is_err());
    // someone replaces the worktree with a plain directory
    g(&f.repo, &["worktree", "remove", "--force", o.path.to_str().unwrap()]);
    fs::create_dir_all(&o.path).unwrap();
    fs::write(o.path.join("important.txt"), "not a worktree").unwrap();
    let e = do_rm(&f, "feat-w", &o.path, true, &Host::default()).unwrap_err();
    assert!(e.to_string().contains("not a worktree of this repo"), "{e:#}");
    assert!(o.path.join("important.txt").exists());
}

// ---- restore

#[test]
fn restore_round_trip_puts_back_ignored_data_and_links() {
    let mut f = fx("restore");
    fs::write(f.pdir.join("main/.env.local"), "TOKEN=fake\n").unwrap();
    f.cfg.worktree.link = vec![".env.local".into()];
    let o = new_wt(&f, "feat/rs");
    fs::write(o.path.join("local.db"), "irreplaceable").unwrap();
    fs::create_dir_all(o.path.join("scratch")).unwrap();
    fs::write(o.path.join("scratch/notes.txt"), "notes").unwrap();
    fs::create_dir_all(o.path.join(".next")).unwrap();
    fs::write(o.path.join(".next/x"), "regen").unwrap();
    let out = do_rm(&f, "feat-rs", &o.path, false, &Host::default()).unwrap();
    assert!(out.archive.is_some());
    assert!(!o.path.exists());
    let r = restore(&f.cfg, "feat-rs", &f.ops, &f.archives).unwrap();
    assert_eq!(r.path, o.path);
    assert_eq!(fs::read_to_string(r.path.join("local.db")).unwrap(), "irreplaceable");
    assert_eq!(fs::read_to_string(r.path.join("scratch/notes.txt")).unwrap(), "notes");
    assert!(!r.path.join(".next/x").exists(), "declared regenerable data is not archived");
    assert!(fs::symlink_metadata(r.path.join(".env.local")).unwrap().file_type().is_symlink(), "links are recreated");
    assert!(g(&r.path, &["rev-parse", "--abbrev-ref", "HEAD"]).contains("feat/rs"));
    assert_eq!(g(&r.path, &["status", "--porcelain"]), "");
    assert!(load_op(&f.ops, "app/feat-rs").unwrap().is_none(), "marker consumed");
    assert!(restore(&f.cfg, "feat-rs", &f.ops, &f.archives).is_err());
}

#[test]
fn removed_list_reports_finished_removals_only() {
    let f = fx("removed");
    assert!(removed_list(&f.ops).is_empty());
    let o = new_wt(&f, "feat/gone");
    fs::write(o.path.join("local.db"), "precious").unwrap();
    let out = do_rm(&f, "feat-gone", &o.path, false, &Host::default()).unwrap();
    let rows = removed_list(&f.ops);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["run"], "app/feat-gone");
    assert_eq!(rows[0]["project"], "app");
    assert_eq!(rows[0]["branch"], "feat/gone");
    assert!(rows[0]["removed_at"].as_u64().unwrap() > 0);
    assert_eq!(rows[0]["archive"], serde_json::json!(out.archive));
    assert!(rows[0]["archive_size"].as_u64().unwrap() > 0);
    // A pruned archive keeps the entry (branch restore still works) but drops the size.
    fs::remove_file(out.archive.unwrap()).unwrap();
    assert!(removed_list(&f.ops)[0]["archive_size"].is_null());
    // A pending (unfinished) removal is not listed; a restored one is gone.
    let o2 = new_wt(&f, "feat/pending");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Stop);
    let _ = do_rm(&f, "feat-pending", &o2.path, false, &crashy);
    assert_eq!(removed_list(&f.ops).len(), 1);
    restore(&f.cfg, "feat-gone", &f.ops, &f.archives).unwrap();
    assert!(removed_list(&f.ops).is_empty());
}

#[test]
fn restore_conflict_retains_the_archive_and_can_resume_after_the_link_is_resolved() {
    let mut f = fx("restore-resume");
    let o = new_wt(&f, "feat/resume");
    fs::create_dir_all(o.path.join("scratch")).unwrap();
    fs::write(o.path.join("scratch/records"), "historical records").unwrap();
    let removal = do_rm(&f, "feat-resume", &o.path, false, &Host::default()).unwrap();
    fs::create_dir_all(f.pdir.join("main/scratch")).unwrap();
    f.cfg.worktree.link.push("scratch".into());
    let error = restore(&f.cfg, "feat-resume", &f.ops, &f.archives).unwrap_err();
    assert!(error.to_string().contains("would be written through a link"), "{error:#}");
    assert!(load_op(&f.ops, "app/feat-resume").unwrap().is_some());
    assert!(removal.archive.unwrap().is_file());
    assert!(!f.pdir.join("main/scratch/records").exists());
    f.cfg.worktree.link.retain(|link| link != "scratch");
    fs::remove_file(o.path.join("scratch")).unwrap();
    fs::create_dir_all(o.path.join("scratch")).unwrap();
    fs::write(o.path.join("scratch/records"), "new local work").unwrap();
    let error = restore(&f.cfg, "feat-resume", &f.ops, &f.archives).unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");
    assert_eq!(fs::read_to_string(o.path.join("scratch/records")).unwrap(), "new local work");
    assert!(load_op(&f.ops, "app/feat-resume").unwrap().is_some());
    fs::remove_file(o.path.join("scratch/records")).unwrap();
    let restored = restore(&f.cfg, "feat-resume", &f.ops, &f.archives).unwrap();
    assert_eq!(fs::read_to_string(restored.path.join("scratch/records")).unwrap(), "historical records");
    assert!(load_op(&f.ops, "app/feat-resume").unwrap().is_none());
}

#[test]
fn restore_needs_a_finished_removal_and_ignores_unrelated_archives() {
    // review #17: an older archive of the same run name is another checkout's data
    let f = fx("restore2");
    assert!(restore(&f.cfg, "nope", &f.ops, &f.archives).unwrap_err().to_string().contains("no removal record"));
    let o = new_wt(&f, "feat/r2");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Stop);
    let _ = do_rm(&f, "feat-r2", &o.path, false, &crashy);
    assert!(restore(&f.cfg, "feat-r2", &f.ops, &f.archives).unwrap_err().to_string().contains("not finished"));
    let out = do_rm(&f, "feat-r2", &o.path, false, &Host::default()).unwrap();
    assert!(out.archive.is_none(), "nothing irreplaceable was left");
    let dir = f.archives.join("app/feat-r2");
    let src = f.root.join("src-old");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("local.db"), "stale database the user deleted").unwrap();
    write_archive(&src, &[PathBuf::from("local.db")], &dir.join("20200101T000000Z.tar")).unwrap();
    let r = restore(&f.cfg, "feat-r2", &f.ops, &f.archives).unwrap();
    assert!(!r.path.join("local.db").exists(), "the stray archive must not come back");
    assert!(r.restored_from.is_none() && r.warnings.iter().any(|w| w.contains("nothing was archived")), "{:?}", r.warnings);
}

fn do_rm_cap(f: &Fx, run: &str, wt: &Path, force: bool, host: &Host, cap: Option<u64>) -> Result<RmOutcome> {
    let declared = f.cfg.disk_items.clone();
    rm(&RmCtx { project: "app", run, worktree: wt, repo: &f.repo, declared: &declared, archive_root: &f.archives, db: &f.ops, force, host, archive_cap: cap, merge_proof: None })
}

#[test]
fn a_resumed_removal_rearchives_ignored_data_created_after_the_archive() {
    // review #2
    let f = fx("rmresume");
    let o = new_wt(&f, "feat/rr");
    fs::write(o.path.join("local.db"), "v1").unwrap();
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Archive);
    assert!(do_rm(&f, "feat-rr", &o.path, false, &crashy).is_err());
    assert_eq!(load_op(&f.ops, "app/feat-rr").unwrap().unwrap().step, Step::Remove);
    std::thread::sleep(Duration::from_millis(30));
    fs::write(o.path.join("local.db"), "v2 edited after the archive").unwrap();
    fs::write(o.path.join("new-local.db"), "created after the archive").unwrap();
    let out = do_rm(&f, "feat-rr", &o.path, false, &Host::default()).unwrap();
    assert!(!o.path.exists());
    let arch = out.archive.unwrap();
    let listing = Command::new("tar").arg("-tf").arg(&arch).output().unwrap();
    assert!(String::from_utf8_lossy(&listing.stdout).contains("new-local.db"));
    let r = restore(&f.cfg, "feat-rr", &f.ops, &f.archives).unwrap();
    assert_eq!(fs::read_to_string(r.path.join("local.db")).unwrap(), "v2 edited after the archive");
    assert_eq!(fs::read_to_string(r.path.join("new-local.db")).unwrap(), "created after the archive");
}

#[test]
fn a_resumed_removal_rechecks_the_live_guards() {
    // review #2/#3: the claim table is read again before the delete, not only when leaving Guards
    let f = fx("rmreguard");
    let o = new_wt(&f, "feat/rg");
    let crashy = Host::default();
    *crashy.fail_after.lock().unwrap() = Some(Step::Archive);
    assert!(do_rm(&f, "feat-rg", &o.path, false, &crashy).is_err());
    let claimed = Host { claim: Some("late-writer".into()), ..Default::default() };
    let e = do_rm(&f, "feat-rg", &o.path, false, &claimed).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "claim"), "{e:#}");
    assert!(o.path.exists());
}

#[test]
fn an_ignored_nested_repository_is_archived_with_its_history() {
    // review #5
    let f = fx("nested");
    let o = new_wt(&f, "feat/ns");
    let nested = o.path.join("scratch/nested");
    fs::create_dir_all(&nested).unwrap();
    g(&nested, &["init", "-q", "-b", "main"]);
    fs::write(nested.join("README"), "local only").unwrap();
    g(&nested, &["add", "."]);
    g(&nested, &["commit", "-q", "-m", "local-only commit"]);
    let nm = DiskItem { name: "deps".into(), kind: crate::model::DiskKind::Deps, paths: vec!["node_modules".into()], clean_after: None, install: None, next_to: vec![], contains: vec![] };
    let rels = irreplaceable(&o.path, &[nm]).unwrap();
    assert!(rels.iter().any(|r| r.starts_with("scratch")), "{rels:?}");
    let out = do_rm(&f, "feat-ns", &o.path, false, &Host::default()).unwrap();
    let r = restore(&f.cfg, "feat-ns", &f.ops, &f.archives).unwrap();
    assert!(out.archive.is_some());
    assert_eq!(g(&r.path.join("scratch/nested"), &["log", "--format=%s"]), "local-only commit");
}

#[test]
fn the_archive_size_cap_refuses_clearly_and_a_larger_cap_proceeds() {
    let f = fx("cap");
    let o = new_wt(&f, "feat/cap");
    fs::write(o.path.join("local.db"), vec![1u8; 4096]).unwrap();
    let e = do_rm_cap(&f, "feat-cap", &o.path, false, &Host::default(), Some(1024)).unwrap_err();
    let reasons = &e.downcast_ref::<Refused>().expect("a clear refusal").0;
    assert_eq!(reasons[0].code, "archive-size");
    assert!(reasons[0].message.contains("cap"), "{}", reasons[0].message);
    assert!(o.path.join("local.db").exists());
    assert!(do_rm_cap(&f, "feat-cap", &o.path, false, &Host::default(), Some(1 << 20)).unwrap().removed);
}

#[test]
fn a_locked_worktree_is_a_clear_refusal_with_a_hint_and_retry_works() {
    let f = fx("locked");
    let o = new_wt(&f, "feat/lk");
    g(&f.repo, &["worktree", "lock", "--reason", "test", o.path.to_str().unwrap()]);
    let e = do_rm(&f, "feat-lk", &o.path, false, &Host::default()).unwrap_err();
    let m = format!("{e:#}");
    assert!(m.contains("locked") && m.contains("git worktree unlock") && !m.contains("unknown"), "{m}");
    assert!(o.path.exists());
    g(&f.repo, &["worktree", "unlock", o.path.to_str().unwrap()]);
    assert!(do_rm(&f, "feat-lk", &o.path, false, &Host::default()).unwrap().removed);
}

#[test]
fn a_worktree_with_an_initialised_submodule_is_refused_before_anything_is_persisted() {
    let f = fx("submod");
    let sub = f.root.join("subsrc");
    fs::create_dir_all(&sub).unwrap();
    g(&sub, &["init", "-q", "-b", "main"]);
    fs::write(sub.join("s.txt"), "s").unwrap();
    g(&sub, &["add", "."]);
    g(&sub, &["commit", "-q", "-m", "sub"]);
    let o = new_wt(&f, "feat/sm");
    g(&o.path, &["submodule", "add", "-q", sub.to_str().unwrap(), "vendor/sub"]);
    g(&o.path, &["commit", "-q", "-m", "add submodule"]);
    g(&o.path, &["push", "-q", "origin", "HEAD:refs/heads/feat/sm"]);
    let e = do_rm(&f, "feat-sm", &o.path, false, &Host::default()).unwrap_err();
    assert!(e.downcast_ref::<Refused>().unwrap().0.iter().any(|r| r.code == "submodule"), "{e:#}");
    assert!(load_op(&f.ops, "app/feat-sm").unwrap().is_none());
    assert!(o.path.exists());
}

#[test]
fn a_forced_removal_saves_dirty_changes_under_refs_setu_backup() {
    let f = fx("backup");
    let o = new_wt(&f, "feat/bk");
    fs::write(o.path.join("README.md"), "edited\n").unwrap();
    fs::write(o.path.join("u.txt"), "untracked work\n").unwrap();
    assert!(do_rm(&f, "feat-bk", &o.path, true, &Host::default()).unwrap().removed);
    assert!(!o.path.exists());
    let rec = load_op(&f.ops, "app/feat-bk").unwrap().unwrap();
    assert_eq!(rec.backup_ref.as_deref(), Some("refs/setu-backup/feat/bk"));
    assert_eq!(g(&f.repo, &["show", "refs/setu-backup/feat/bk:u.txt"]), "untracked work");
    assert_eq!(g(&f.repo, &["show", "refs/setu-backup/feat/bk:README.md"]), "edited");
    let r = restore(&f.cfg, "feat-bk", &f.ops, &f.archives).unwrap();
    assert!(r.warnings.iter().any(|w| w.contains("refs/setu-backup/feat/bk")), "{:?}", r.warnings);
}

#[test]
fn restore_warns_when_the_branch_moved_and_refuses_unsafe_member_paths() {
    let f = fx("restoresafe");
    let o = new_wt(&f, "feat/mv");
    fs::write(o.path.join("local.db"), "x").unwrap();
    let out = do_rm(&f, "feat-mv", &o.path, false, &Host::default()).unwrap();
    // the branch moves while the worktree is gone
    let head = load_op(&f.ops, "app/feat-mv").unwrap().unwrap().head.unwrap();
    let tree = g(&f.repo, &["rev-parse", &format!("{head}^{{tree}}")]);
    let moved = g(&f.repo, &["commit-tree", &tree, "-p", &head, "-m", "moved"]);
    g(&f.repo, &["update-ref", "refs/heads/feat/mv", &moved]);
    // a tar whose member climbs out of the worktree replaces the real archive
    fs::write(f.root.join("outside.txt"), "evil").unwrap();
    let evil = out.archive.clone().unwrap();
    fs::remove_file(&evil).unwrap();
    let st = Command::new("tar").arg("-cPf").arg(&evil).arg("-C").arg(&f.archives).arg("../outside.txt").status().unwrap();
    assert!(st.success());
    let e = restore(&f.cfg, "feat-mv", &f.ops, &f.archives).unwrap_err();
    assert!(e.to_string().contains("unsafe member"), "{e:#}");
    assert!(!o.path.exists(), "refused before the worktree was created");
    // with a normal archive the move is reported
    fs::write(f.root.join("local.db"), "restored data").unwrap();
    write_archive(&f.root, &[PathBuf::from("local.db")], &evil).unwrap();
    let r = restore(&f.cfg, "feat-mv", &f.ops, &f.archives).unwrap();
    assert!(r.warnings.iter().any(|w| w.contains("branch moved")), "{:?}", r.warnings);
    assert_eq!(fs::read_to_string(r.path.join("local.db")).unwrap(), "restored data");
}

#[test]
fn exec_stops_waiting_for_output_a_background_child_holds_open() {
    // review #19
    let mut c = Command::new("sh");
    c.arg("-c").arg("sleep 8 & echo hi");
    let t = Instant::now();
    let out = exec(c, Duration::from_secs(30)).unwrap();
    assert!(t.elapsed() < Duration::from_secs(6), "waited {:?}", t.elapsed());
    assert_eq!(out.text().trim(), "hi");
}

#[test]
fn archive_extraction_preserves_existing_files_and_restores_missing_files() {
    let f = fx("extract-compat");
    let source = f.root.join("archive-source");
    let destination = f.root.join("archive-destination");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(source.join("existing"), "archived original").unwrap();
    fs::write(source.join("missing"), "restore me").unwrap();
    fs::write(destination.join("existing"), "newer checkout content").unwrap();
    let archive = f.root.join("compat.tar");
    write_archive(&source, &[PathBuf::from("existing"), PathBuf::from("missing")], &archive).unwrap();
    extract_archive(&archive, &destination).unwrap();
    assert_eq!(fs::read_to_string(destination.join("existing")).unwrap(), "newer checkout content");
    assert_eq!(fs::read_to_string(destination.join("missing")).unwrap(), "restore me");
}

use super::*;
use crate::env::tests::{sandbox, Sandbox};
use std::path::PathBuf;

fn pgrep(pattern: &str) -> bool {
    std::process::Command::new("pgrep").args(["-f", pattern]).output().map(|o| !o.stdout.is_empty()).unwrap_or(false)
}

/// Is a process matching `pattern` still alive after giving it up to 5 seconds to go away?
/// A fixed short sleep is a flake under load.
async fn still_running(pattern: &str) -> bool {
    for _ in 0..100 {
        if !pgrep(pattern) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

fn pkill(pattern: &str) {
    let _ = std::process::Command::new("pkill").args(["-f", pattern]).status();
}

struct Fx {
    _sb: Sandbox,
    d: Arc<Daemon>,
    rx: tokio::sync::mpsc::UnboundedReceiver<ExitEvent>,
    k: String,
    wt: PathBuf,
}

/// A daemon over a sandboxed SETU_HOME with one project `tp` whose procs are `procs` (name -> command)
/// and one registered run `tp/r`.
fn fixture(procs: &[(String, String)], extra: &str) -> Fx {
    let mut toml = String::from(extra);
    for (n, c) in procs {
        toml.push_str(&format!("[procs.{n}]\nrun = '{c}'\n"));
    }
    fixture_toml(&toml)
}

/// Like `fixture`, from the project config text after the three required keys.
fn fixture_toml(body: &str) -> Fx {
    let sb = sandbox();
    let toml = format!("project = \"tp\"\nrepo = \"/nonexistent/tp.git\"\ndomain = \"tp.local\"\n{body}");
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    std::fs::write(paths::projects_dir().join("tp.toml"), toml).unwrap();
    let wt = sb.dir.join("wt/r");
    std::fs::create_dir_all(&wt).unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    let cfg = config::load_all().unwrap().remove(0);
    let (k, _) = d.register(&cfg, &wt, "r").unwrap();
    Fx { _sb: sb, d, rx, k, wt }
}

fn status(f: &Fx) -> RunStatus {
    f.d.lock().state.runs[&f.k].status
}

#[tokio::test(flavor = "current_thread")]
async fn disk_prune_needs_a_declared_prune_method_and_a_real_store() {
    let sb = sandbox();
    let store = sb.dir.join("bun-store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    let watch_only = format!("project = \"a\"\nrepo = \"/nonexistent/a.git\"\ndomain = \"a.local\"\npreset = []\n[[disk.store]]\nname = \"watched\"\npath = '{}'\n", store.display());
    let prunable = format!("project = \"b\"\nrepo = \"/nonexistent/b.git\"\ndomain = \"b.local\"\npreset = []\n[[disk.store]]\nname = \"bun-cache\"\npath = '{}'\nprune = \"bun-lockfiles\"\n", sb.dir.join("missing").display());
    std::fs::write(paths::projects_dir().join("a.toml"), watch_only).unwrap();
    std::fs::write(paths::projects_dir().join("b.toml"), prunable).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    for (name, want) in [("nope", "no project declares a store named"), ("watched", "declares no prune method"), ("bun-cache", "is not a directory")] {
        let e = d.disk_prune("test".into(), name.into(), true).await.unwrap_err().to_string();
        assert!(e.contains(want), "{name}: {e}");
    }
    assert!(store.is_dir());
    drop(sb);
}

#[tokio::test(flavor = "current_thread")]
async fn disk_report_measures_a_shared_store_once_and_reuses_it() {
    let sb = sandbox();
    let store = sb.dir.join("bun-store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("a"), vec![0u8; 100]).unwrap();
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    for p in ["a", "b"] {
        let toml = format!("project = \"{p}\"\nrepo = \"/nonexistent/{p}.git\"\ndomain = \"{p}.local\"\npreset = []\n[[disk.store]]\nname = \"bun-cache\"\npath = '{}'\n", store.display());
        std::fs::write(paths::projects_dir().join(format!("{p}.toml")), toml).unwrap();
    }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    let r = d.disk_report(false, false).await.unwrap();
    let stores = r["stores"].as_array().unwrap();
    assert_eq!(stores.len(), 1, "one row per store, not per project: {stores:?}");
    assert_eq!((stores[0]["project"].as_str(), stores[0]["logical"].as_u64()), (Some("a, b"), Some(100)));
    // The private size (what deleting the store would free) is reported beside it.
    assert!(stores[0]["private"].as_u64().is_some_and(|p| p > 0), "{stores:?}");
    // Within STORE_TTL the size comes from the cache, not a new walk.
    std::fs::write(store.join("b"), vec![0u8; 50]).unwrap();
    assert_eq!(d.disk_report(false, false).await.unwrap()["stores"][0]["logical"].as_u64(), Some(100));
    drop(sb);
}

fn rec_for(run: &str, status: RunStatus, last: Option<u64>, procs: bool) -> RunRecord {
    let spec = RunSpec {
        id: RunId { project: "p".into(), run: run.into() },
        worktree: "/w".into(),
        host: "x".into(),
        url: "http://x".into(),
        ports: BTreeMap::new(),
        env: BTreeMap::new(),
        procs: vec![],
        web_port: None,
        idle: Duration::from_secs(60),
        aliases: vec![],
    };
    let procs = if procs { vec![crate::model::ProcRecord { name: "web".into(), pid: 1, start_time: 1, escaped: vec![], members: vec![] }] } else { vec![] };
    RunRecord { spec, status, pinned: false, procs, note: None, stopped_at: last, env_hash: None, last_started_at: None, last_request_at: None, custom_aliases: vec![] }
}

#[test]
fn a_full_port_range_reclaims_the_longest_idle_stopped_runs_only() {
    let mut runs = BTreeMap::new();
    let mut leases = BTreeMap::new();
    for (run, status, last, procs) in [
        ("old", RunStatus::Stopped, Some(10), false),
        ("never", RunStatus::Stopped, None, false),
        ("recent", RunStatus::Stopped, Some(99), false),
        ("crashed", RunStatus::Crashed, Some(20), false),
        ("up", RunStatus::Running, Some(1), true),
        ("stopped-but-procs", RunStatus::Stopped, Some(1), true),
        ("me", RunStatus::Stopped, Some(1), false),
    ] {
        runs.insert(format!("p/{run}"), rec_for(run, status, last, procs));
        leases.insert(format!("p/{run}"), BTreeMap::from([("web".to_string(), 4000u16)]));
    }
    let freed = reclaim_idle_leases(&runs, &mut leases, "p/me", 3);
    assert_eq!(freed, ["p/never", "p/old", "p/crashed"], "longest idle first; no event counts as oldest");
    for k in ["p/recent", "p/up", "p/stopped-but-procs", "p/me"] {
        assert!(leases.contains_key(k), "{k} keeps its ports");
    }
    // the next reclaim takes what is left, and then nothing more
    assert_eq!(reclaim_idle_leases(&runs, &mut leases, "p/me", 10), ["p/recent"]);
    let freed = reclaim_idle_leases(&runs, &mut leases, "p/me", 10);
    assert!(freed.is_empty(), "running, busy and kept runs are never reclaimed: {freed:?}");
}

#[test]
fn an_exhausted_range_is_recognisable_through_context() {
    let e = ports::lease(&BTreeMap::new(), "p/a", &["web".to_string()], |_| false).unwrap_err().context("starting p/a");
    assert!(e.downcast_ref::<ports::PortsExhausted>().is_some());
    assert!(format!("{e:#}").contains("no free port left"));
}

#[test]
fn a_registered_run_has_an_age_before_it_ever_starts() {
    let before = crate::disk::now_secs();
    let f = fixture(&[], "");
    let r = f.d.lock().state.runs[&f.k].clone();
    assert_eq!(r.last_started_at, None);
    assert!(r.stopped_at.is_some_and(|t| t >= before), "disk clean and auto-removal need an age: {r:?}");
}

fn recorded(f: &Fx) -> usize {
    f.d.lock().state.runs[&f.k].procs.len()
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_during_start_leaves_no_process_behind() {
    // review #7
    let procs: Vec<(String, String)> = (0..25).map(|i| (format!("p{i:02}"), "exec sleep 300701".to_string())).collect();
    let f = fixture(&procs, "");
    let (d, k) = (f.d.clone(), f.k.clone());
    let starter = {
        let (d, k) = (d.clone(), k.clone());
        tokio::spawn(async move { d.start(&k).await })
    };
    for _ in 0..2000 {
        if recorded(&f) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(recorded(&f) >= 1, "start never got going");
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    let _ = starter.await.unwrap();
    let leaked = still_running("sleep 300701").await;
    pkill("sleep 300701");
    assert!(!leaked, "processes spawned by a cancelled start are still running");
    assert_eq!(recorded(&f), 0);
    assert_eq!(status(&f), RunStatus::Stopped);
}

#[tokio::test(flavor = "current_thread")]
async fn a_sidecar_leader_exit_keeps_its_surviving_group_owned() {
    // review #8
    // The leader lives a second, so under load neither the start-time read nor the child's
    // fork/exec races its exit (the other flaky failure of the suite).
    let mut f = fixture(&[("w".to_string(), "sleep 300702 & sleep 1; exit 0".to_string())], "");
    f.d.start(&f.k).await.unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), f.rx.recv()).await.unwrap().unwrap();
    f.d.on_exit(ev).await;
    assert!(pgrep("sleep 300702"), "the backgrounded child should still run");
    assert_eq!(recorded(&f), 1, "the record stays while its group survives");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    let left = still_running("sleep 300702").await;
    pkill("sleep 300702");
    assert!(!left, "stop must reach the surviving group");
    assert_eq!(recorded(&f), 0);
}

#[test]
fn a_failed_stop_keeps_what_is_still_alive() {
    // review #9
    let rec = |pid| crate::model::ProcRecord { name: "w".into(), pid, start_time: 1, escaped: vec![], members: vec![] };
    let procs = [rec(10), rec(11)];
    assert!(retained_after_stop(&procs, false, &|_| true).is_empty(), "a successful stop leaves nothing");
    let left = retained_after_stop(&procs, true, &|p| p.pid == 11);
    assert_eq!(left.iter().map(|p| p.pid).collect::<Vec<_>>(), [11]);
    assert!(retained_after_stop(&procs, true, &|_| false).is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn start_refuses_while_an_unstopped_process_is_still_recorded() {
    // review #9: ownership is not cleared by a failed stop, and start must not clear it either
    let f = fixture(&[("w".to_string(), "exec sleep 300703".to_string())], "");
    use std::os::unix::process::CommandExt;
    // like a supervised proc: its own session, so it leads its own group
    let mut stranger = unsafe { std::process::Command::new("sleep").arg("300703").pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) }).spawn().unwrap() };
    let pid = stranger.id() as i32;
    // reap it as soon as it dies, so it does not linger as a zombie
    let reaper = std::thread::spawn(move || stranger.wait());
    let rec = crate::model::ProcRecord { name: "w".into(), pid, start_time: crate::procinfo::start_time(pid).unwrap(), escaped: vec![], members: vec![] };
    f.d.set(&f.k, |r| {
        r.status = RunStatus::Crashed;
        r.procs = vec![rec.clone()];
    });
    let e = f.d.start(&f.k).await.unwrap_err();
    assert!(e.to_string().contains("still has a process"), "{e:#}");
    assert_eq!(recorded(&f), 1, "the record survived the refused start");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    let _ = reaper.join();
    assert_eq!(recorded(&f), 0);
    pkill("sleep 300703");
}

#[tokio::test(flavor = "current_thread")]
async fn start_is_not_reported_done_when_the_process_record_cannot_be_saved() {
    // review #15
    let f = fixture(&[("w".to_string(), "exec sleep 300704".to_string())], "");
    f.d.fail_persist.store(true, std::sync::atomic::Ordering::SeqCst);
    let e = f.d.start(&f.k).await.unwrap_err();
    assert!(format!("{e:#}").contains("could not save"), "{e:#}");
    let leaked = still_running("sleep 300704").await;
    pkill("sleep 300704");
    assert!(!leaked, "a process whose ownership could not be saved must be stopped");
    assert_eq!(status(&f), RunStatus::Crashed);
    assert_eq!(recorded(&f), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn logs_redact_config_secrets_short_declared_secrets_and_previous_values_and_fail_closed() {
    // review #11
    let f = fixture(&[("w".to_string(), "exec sleep 300705".to_string())], "[env]\nAPI_TOKEN = \"cfg-token-abcdefgh\"\n");
    let id = RunId { project: "tp".into(), run: "r".into() };
    env::write_var(&env::Scope::Worktree(id.clone()), "PIN", "12345", Some(true)).unwrap();
    env::write_var(&env::Scope::Project("tp".into()), "DB_PASSWORD", "rotated-old-value", None).unwrap();
    env::write_var(&env::Scope::Project("tp".into()), "DB_PASSWORD", "rotated-new-value", None).unwrap();
    let log_dir = paths::logs_dir().join("tp/r");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(
        log_dir.join("w.log"),
        "token=cfg-token-abcdefgh\npin=12345\nold=rotated-old-value\nnew=rotated-new-value\nport 8080 is fine\n",
    )
    .unwrap();
    let out = f.d.logs(&f.k, None, 50).unwrap();
    let text = out["text"].as_str().unwrap();
    for leaked in ["cfg-token-abcdefgh", "12345", "rotated-old-value", "rotated-new-value"] {
        assert!(!text.contains(leaked), "{leaked} leaked: {text}");
    }
    assert!(text.contains("port 8080 is fine"), "{text}");
    // an unreadable secret layer must stop log delivery, not skip redaction
    let (_, secrets_path) = env::Scope::Project("tp".into()).paths();
    std::fs::write(&secrets_path, "DB_PASSWORD = oops-not-quoted\n").unwrap();
    let e = f.d.logs(&f.k, None, 50).unwrap_err();
    assert!(!format!("{e:#}").contains("oops-not-quoted"), "{e:#}");
}

#[tokio::test(flavor = "current_thread")]
async fn secrets_with_braces_are_literal_and_template_errors_never_echo_values() {
    // review #10
    let f = fixture(&[("w".to_string(), "exec sleep 300706".to_string())], "");
    let cfg = f.d.lock().config("tp").unwrap();
    env::write_var(&env::Scope::Project("tp".into()), "API_TOKEN", "CANARY-REVIEW-{SECRET}", None).unwrap();
    let mut leases = f.d.lock().state.leases.clone();
    let spec = build_spec(&cfg, &f.wt, "r", &mut leases).unwrap();
    assert_eq!(spec.env["API_TOKEN"], "CANARY-REVIEW-{SECRET}", "a secret is stored data, not a template");
    env::write_var(&env::Scope::Project("tp".into()), "NOTE", "CANARY-PLAIN-{broken", Some(false)).unwrap();
    let e = f.d.env_effective("r").unwrap_err();
    assert!(!format!("{e:#}").contains("CANARY"), "{e:#}");
    // a malformed secrets file does not echo its line either
    let (_, sp) = env::Scope::Project("tp".into()).paths();
    std::fs::write(&sp, "API_TOKEN = CANARY-LINE-{X}\n").unwrap();
    let e = f.d.env_effective("r").unwrap_err();
    assert!(!format!("{e:#}").contains("CANARY"), "{e:#}");
}

#[test]
fn logs_follow_preserves_repetitions_bursts_and_complete_secret_lines() {
    use std::io::Write;
    let f = fixture(&[], "");
    let dir = paths::logs_dir().join(&f.k);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("web.log");
    std::fs::write(&path, "same\n".repeat(100)).unwrap();
    let first = f.d.logs_follow(&f.k, Some("web"), None).unwrap();
    assert_eq!(first["text"].as_str().unwrap().lines().count(), 100);
    let mut cursor = first["cursor"].clone();
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"same\n").unwrap();
    for i in 0..50_000 { writeln!(file, "burst-{i:05}").unwrap(); }
    file.flush().unwrap();
    let mut delivered = Vec::new();
    let mut batches = 0;
    loop {
        let out = f.d.logs_follow(&f.k, Some("web"), Some(cursor)).unwrap();
        delivered.extend(out["text"].as_str().unwrap().lines().map(str::to_owned));
        cursor = out["cursor"].clone();
        batches += 1;
        assert!(batches < 10);
        if out["more"] != true { break; }
    }
    assert!(batches > 1, "large bursts must be bounded and immediately drainable");
    assert_eq!(delivered.len(), 50_001);
    assert_eq!(delivered[0], "same");
    assert_eq!(delivered[50_000], "burst-49999");
    env::write_var(&env::Scope::Project("tp".into()), "API_TOKEN", "SECRET-STREAM-CANARY", Some(true)).unwrap();
    file.write_all(b"SECRET-").unwrap(); file.flush().unwrap();
    let partial = f.d.logs_follow(&f.k, Some("web"), Some(cursor)).unwrap();
    assert_eq!(partial["text"], "");
    cursor = partial["cursor"].clone();
    file.write_all(b"STREAM-CANARY\n").unwrap(); file.flush().unwrap();
    let complete = f.d.logs_follow(&f.k, Some("web"), Some(cursor.clone())).unwrap();
    assert_eq!(complete["text"], "[redacted:API_TOKEN]\n");
    cursor["files"]["web"]["offset"] = json!(1);
    assert!(f.d.logs_follow(&f.k, Some("web"), Some(cursor)).unwrap_err().to_string().contains("line boundary"));
    // A multi-line secret is redacted line by line, even when a batch boundary splits it.
    env::write_var(&env::Scope::Project("tp".into()), "API_TOKEN", "-----BEGIN KEY-----\nMULTILINE-PART-ONE\nPART-TWO-CANARY\n-----END KEY-----", Some(true)).unwrap();
    let mut cursor = f.d.logs_follow(&f.k, Some("web"), None).unwrap()["cursor"].clone();
    file.write_all(b"before\n-----BEGIN KEY-----\nMULTILINE-PART-ONE\n").unwrap(); file.flush().unwrap();
    let head = f.d.logs_follow(&f.k, Some("web"), Some(cursor)).unwrap();
    cursor = head["cursor"].clone();
    file.write_all(b"PART-TWO-CANARY\n-----END KEY-----\n{\nafter\n").unwrap(); file.flush().unwrap();
    let tail = f.d.logs_follow(&f.k, Some("web"), Some(cursor)).unwrap();
    let text = format!("{}{}", head["text"].as_str().unwrap(), tail["text"].as_str().unwrap());
    assert!(!text.contains("MULTILINE-PART-ONE") && !text.contains("PART-TWO-CANARY") && !text.contains("BEGIN KEY"), "{text}");
    assert!(text.starts_with("before\n") && text.ends_with("{\nafter\n"), "unrelated lines pass through: {text}");
}

#[test]
fn logs_follow_reports_rotation_truncation_and_refuses_unsafe_redaction() {
    let f = fixture(&[], "");
    let dir = paths::logs_dir().join(&f.k);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("web.log");
    std::fs::write(&path, "before\n").unwrap();
    let first = f.d.logs_follow(&f.k, Some("web"), None).unwrap();
    std::fs::write(&path, "").unwrap();
    let truncated = f.d.logs_follow(&f.k, Some("web"), Some(first["cursor"].clone())).unwrap();
    assert!(truncated["events"][0].as_str().unwrap().contains("truncated"));
    std::fs::write(&path, "after\n").unwrap();
    let after = f.d.logs_follow(&f.k, Some("web"), Some(truncated["cursor"].clone())).unwrap();
    assert_eq!(after["text"], "after\n");
    supervisor::rotate_log(&path, 1).unwrap();
    let rotated = f.d.logs_follow(&f.k, Some("web"), Some(after["cursor"].clone())).unwrap();
    assert!(rotated["events"][0].as_str().unwrap().contains("rotated"));
    let (_, secret_path) = env::Scope::Project("tp".into()).paths();
    std::fs::create_dir_all(secret_path.parent().unwrap()).unwrap();
    std::fs::write(secret_path, "TOKEN = invalid-secret-TOML\n").unwrap();
    let error = f.d.logs_follow(&f.k, Some("web"), Some(rotated["cursor"].clone())).unwrap_err();
    assert!(!format!("{error:#}").contains("invalid-secret-TOML"));
    assert!(format!("{error:#}").contains("could not be read"));
}

#[test]
fn logs_follow_defers_a_line_that_only_exceeds_the_remaining_shared_budget() {
    use std::io::Write;
    let f = fixture(&[], "");
    let dir = paths::logs_dir().join(&f.k);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a", "b"] { std::fs::write(dir.join(format!("{name}.log")), "before\n").unwrap(); }
    let first = f.d.logs_follow(&f.k, None, None).unwrap();
    let mut a = std::fs::OpenOptions::new().append(true).open(dir.join("a.log")).unwrap();
    a.write_all("a".repeat(LOG_FOLLOW_BYTES - 9).as_bytes()).unwrap();
    a.write_all(b"\n").unwrap(); a.flush().unwrap();
    let mut b = std::fs::OpenOptions::new().append(true).open(dir.join("b.log")).unwrap();
    b.write_all(format!("{}\n", "b".repeat(128)).as_bytes()).unwrap(); b.flush().unwrap();
    let partial = f.d.logs_follow(&f.k, None, Some(first["cursor"].clone())).unwrap();
    assert_eq!(partial["more"], true);
    assert_eq!(partial["cursor"]["files"]["b"]["offset"], 7);
    let drained = f.d.logs_follow(&f.k, None, Some(partial["cursor"].clone())).unwrap();
    assert!(drained["text"].as_str().unwrap().contains(&format!("[b] {}\n", "b".repeat(128))));
    assert_eq!(drained["more"], false);
}

#[tokio::test(flavor = "current_thread")]
async fn disk_clean_rereads_status_and_claims_right_before_each_deletion() {
    // review #14
    use crate::model::{DiskItem, DiskKind, RunSpec};
    let sb = sandbox();
    let f = crate::worktree::tests::fx("daemon-clean");
    let o = crate::worktree::tests::new_wt(&f, "feat/dc");
    std::fs::create_dir_all(o.path.join(".next")).unwrap();
    std::fs::write(o.path.join(".next/blob"), vec![1u8; 2048]).unwrap();
    let mut cfg = f.cfg.clone();
    cfg.disk_items = vec![DiskItem { name: "next".into(), kind: DiskKind::Cache, paths: vec![".next".into()], clean_after: Some(Duration::from_secs(1)), install: None, next_to: vec![], contains: vec![] }];
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    let project_path = paths::projects_dir().join("app.toml");
    let base = format!("project = \"app\"\nrepo = '{}'\ndomain = \"app.local\"\npreset = []\n", cfg.repo.display());
    std::fs::write(&project_path, format!("{base}\n[[disk.item]]\nname = \"next\"\nkind = \"cache\"\npaths = [\".next\"]\nclean_after = \"1s\"\n")).unwrap();
    let spec = RunSpec {
        id: RunId { project: "app".into(), run: "feat-dc".into() },
        worktree: o.path.clone(),
        host: "x".into(),
        url: "http://x".into(),
        ports: BTreeMap::new(),
        env: BTreeMap::new(),
        procs: vec![],
        web_port: None,
        idle: Duration::from_secs(60),
        aliases: vec![],
    };
    let mut st = State::default();
    st.runs.insert(
        "app/feat-dc".into(),
        RunRecord { spec, status: RunStatus::Stopped, pinned: false, procs: vec![], note: None, stopped_at: Some(1), env_hash: None, last_started_at: None, last_request_at: None, custom_aliases: vec![] },
    );
    let db = Arc::new(Db::open(&sb.dir.join("clean.db")).unwrap());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::with_parts(vec![cfg], st, db.clone(), tx);
    {
        let mut inner = d.lock();
        let mut missing = inner.state.runs["app/feat-dc"].clone();
        missing.spec.id.run = "missing".into();
        missing.spec.worktree = sb.dir.join("missing");
        inner.state.runs.insert("app/missing".into(), missing);
    }
    let report = d.disk_report(false, false).await.unwrap();
    assert_eq!(report["coverage"]["missing"][0]["run"], "app/missing");
    assert!(report["coverage"]["unmanaged"].as_array().unwrap().iter().any(|wt| wt["run"] == "main"), "{report}");
    // a writer takes the claim after the sweep has already decided
    let db2 = db.clone();
    *d.clean_hook.lock().unwrap() = Some(Box::new(move || {
        claims::claim(&db2, "app/feat-dc", "late-writer", None, claims::now()).unwrap();
    }));
    let out = d.disk_clean(true, false, false, false).await.unwrap();
    assert!(o.path.join(".next/blob").exists(), "a claim taken mid-sweep must stop the deletion: {out}");
    assert!(out["items"].as_array().unwrap().iter().any(|i| i["error"].as_str().is_some_and(|e| e.contains("claim"))), "{out}");
    // without the claim the same sweep does clean it
    claims::release(&db, "app/feat-dc", None, claims::now()).unwrap();
    *d.clean_hook.lock().unwrap() = None;
    d.disk_clean(true, false, false, false).await.unwrap();
    assert!(!o.path.join(".next").exists());
    // Removing a cache declaration takes effect without a daemon restart or an intervening
    // command that refreshes the daemon's cached project configuration.
    std::fs::create_dir_all(o.path.join(".next")).unwrap();
    std::fs::write(o.path.join(".next/history.db"), b"saved history").unwrap();
    *d.clean_hook.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(&project_path, &base).unwrap();
    }));
    let out = d.disk_clean(true, false, true, false).await.unwrap();
    assert!(o.path.join(".next/history.db").is_file());
    assert!(out["items"].as_array().unwrap().iter().any(|i| i["error"].as_str().is_some_and(|e| e.contains("not a declared item"))), "{out}");
}

#[tokio::test(flavor = "current_thread")]
async fn b5_short_config_secret_is_redacted_like_the_effective_view_classifies_it() {
    let f = fixture(&[("w".to_string(), "exec sleep 300711".to_string())], "[env]\nAPI_TOKEN = \"12345\"\n");
    let log_dir = paths::logs_dir().join("tp/r");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join("w.log"), "token=12345\nport 8080 is fine\n").unwrap();
    let eff = f.d.env_effective("r").unwrap();
    let tok = eff["vars"].as_array().unwrap().iter().find(|v| v["name"] == "API_TOKEN").unwrap();
    assert_eq!(tok["secret"], true);
    let out = f.d.logs(&f.k, None, 50).unwrap();
    let text = out["text"].as_str().unwrap();
    assert!(!text.contains("12345") || text.contains("port 8080"), "{text}");
    assert!(text.contains("token=[redacted:API_TOKEN]"), "{text}");
    assert!(text.contains("port 8080 is fine"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn b5_history_is_not_capped_by_count_while_a_log_can_still_hold_the_value() {
    let f = fixture(&[("w".to_string(), "exec sleep 300712".to_string())], "");
    let log_dir = paths::logs_dir().join("tp/r");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join("w.log"), "old=OLDEST-ROTATED-SECRET\n").unwrap();
    let sc = env::Scope::Project("tp".into());
    for i in 0..502 {
        env::write_var(&sc, "DB_PASSWORD", &format!("rotated-{i:04}-value"), None).unwrap();
    }
    env::write_var(&sc, "OTHER_SECRET", "OLDEST-ROTATED-SECRET", None).unwrap();
    env::write_var(&sc, "OTHER_SECRET", "something-else-now", None).unwrap();
    assert!(env::redaction_history().unwrap().len() >= 502);
    let text = f.d.logs(&f.k, None, 50).unwrap()["text"].as_str().unwrap().to_string();
    assert!(!text.contains("OLDEST-ROTATED-SECRET"), "{text}");
    // once no log or process can hold them, rotation retires them
    std::fs::remove_dir_all(&log_dir).unwrap();
    let h = f.d.history_horizon();
    assert!(h > 0);
    env::prune_history(h + 1).unwrap();
    assert!(env::redaction_history().unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn b5_damaged_history_fails_log_delivery() {
    let f = fixture(&[("w".to_string(), "exec sleep 300713".to_string())], "");
    let log_dir = paths::logs_dir().join("tp/r");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join("w.log"), "hello\n").unwrap();
    env::write_var(&env::Scope::Project("tp".into()), "DB_PASSWORD", "rotated-one-value", None).unwrap();
    env::write_var(&env::Scope::Project("tp".into()), "DB_PASSWORD", "rotated-two-value", None).unwrap();
    let hp = paths::env_dir().join(".redact-history.jsonl");
    let mut text = std::fs::read_to_string(&hp).unwrap();
    text.push_str("{this line is damaged CANARY-HISTORY\n");
    std::fs::write(&hp, text).unwrap();
    let e = format!("{:#}", f.d.logs(&f.k, None, 50).unwrap_err());
    assert!(e.contains("damaged") && !e.contains("CANARY"), "{e}");
}

#[tokio::test(flavor = "current_thread")]
async fn b5_an_edited_config_secret_is_journaled_for_redaction() {
    let f = fixture(&[("w".to_string(), "exec sleep 300714".to_string())], "[env]\nAPI_TOKEN = \"first-config-token\"\n");
    let p = paths::projects_dir().join("tp.toml");
    let t = std::fs::read_to_string(&p).unwrap().replace("first-config-token", "second-config-token");
    std::fs::write(&p, t).unwrap();
    f.d.env_effective("r").unwrap();
    assert!(env::redaction_history().unwrap().iter().any(|(n, v)| n == "API_TOKEN" && v == "first-config-token"));
}

#[tokio::test(flavor = "current_thread")]
async fn env_summary_counts_each_layer_and_never_names_a_variable() {
    let f = fixture(&[], "");
    assert_eq!(f.d.env_summary(), json!({ "global": 0, "projects": {}, "worktrees": {} }));
    let id = f.d.lock().state.runs[&f.k].spec.id.clone();
    env::write_var(&env::Scope::Project("tp".into()), "API_URL", "http://local", Some(false)).unwrap();
    env::write_var(&env::Scope::Project("tp".into()), "TOKEN_SECRET", "sk-0123456789abcdef", Some(true)).unwrap();
    env::write_var(&env::Scope::Worktree(id), "PORT_HINT", "1", Some(false)).unwrap();
    let s = f.d.env_summary();
    assert_eq!(s, json!({ "global": 0, "projects": { "tp": 2 }, "worktrees": { "tp/r": 1 } }));
    let text = s.to_string();
    assert!(!text.contains("API_URL") && !text.contains("sk-") && !text.contains("local"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_worktree_runs_with_its_selected_profile() {
    let f = fixture(&[], "");
    let id = f.d.lock().state.runs[&f.k].spec.id.clone();
    let wt = env::Scope::Worktree(id);
    let project = env::Scope::Project("tp".into());
    let staging = env::Scope::Profile("tp".into(), "staging".into());
    env::write_var(&project, "API_URL", "http://local", Some(false)).unwrap();
    env::write_var(&project, "MODE", "dev", Some(false)).unwrap();
    env::write_var(&staging, "API_URL", "https://staging", Some(false)).unwrap();
    env::write_var(&staging, "STAGING_API_KEY", "sk-staging-0123456789abcdef", Some(true)).unwrap();
    let get = |f: &Fx, n: &str| -> Option<(String, String)> {
        let eff = f.d.env_effective("r").unwrap();
        eff["vars"].as_array().unwrap().iter().find(|v| v["name"] == n).map(|v| (v["source"].as_str().unwrap().to_string(), v["preview"].as_str().unwrap_or("").to_string()))
    };
    // no profile selected: the project's values, nothing from the profile
    assert_eq!(get(&f, "API_URL").unwrap().1, "http://local");
    assert!(get(&f, "STAGING_API_KEY").is_none());
    assert!(f.d.list()[0]["profile"].is_null());
    // selected: the profile beats the project, and what it does not set stays
    env::write_var(&wt, env::PROFILE_VAR, "staging", Some(false)).unwrap();
    assert_eq!(get(&f, "API_URL").unwrap(), ("profile".to_string(), "https://staging".to_string()));
    assert_eq!(get(&f, "MODE").unwrap().1, "dev");
    assert_eq!(get(&f, "STAGING_API_KEY").unwrap().0, "profile");
    assert_eq!(f.d.list()[0]["profile"], "staging");
    // the worktree's own value beats the profile
    env::write_var(&wt, "API_URL", "http://mine", Some(false)).unwrap();
    assert_eq!(get(&f, "API_URL").unwrap(), ("worktree".to_string(), "http://mine".to_string()));
    // a profile secret is redacted in logs
    assert!(f.d.redaction_set(&f.k).unwrap().iter().any(|(n, v)| n == "STAGING_API_KEY" && v == "sk-staging-0123456789abcdef"));
    // selecting a profile that does not exist is refused up front
    assert!(f.d.env_set("cli", None, &wt, env::PROFILE_VAR, "prod", None).is_err());
    assert!(f.d.env_set("cli", None, &wt, env::PROFILE_VAR, "staging", Some(true)).is_err(), "never a secret");
    assert!(f.d.env_set("cli", None, &wt, env::PROFILE_VAR, "staging", None).is_ok());
    // and if its files go away later, the run fails loudly instead of starting with the wrong env
    env::write_var(&wt, env::PROFILE_VAR, "prod", Some(false)).unwrap();
    assert!(f.d.env_effective("r").unwrap_err().to_string().contains("\"prod\""));
    assert!(f.d.env_scope("profile", Some("tp/../x")).is_err());
    assert!(f.d.env_scope("profile", Some("nope/staging")).is_err(), "unknown project");
}

#[tokio::test(flavor = "current_thread")]
async fn b9_restart_effective_and_stale_env_use_the_config_on_disk() {
    let f = fixture(&[("w".to_string(), "exec sleep 300715".to_string())], "[env]\nA = \"old\"\n");
    let p = paths::projects_dir().join("tp.toml");
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&p).unwrap().replace(from, to);
        std::fs::write(&p, t).unwrap();
    };
    let val = |f: &Fx| -> String {
        let eff = f.d.env_effective("r").unwrap();
        eff["vars"].as_array().unwrap().iter().find(|v| v["name"] == "A").unwrap()["preview"].as_str().unwrap().to_string()
    };
    assert_eq!(val(&f), "old");
    edit("\"old\"", "\"newer\"");
    assert_eq!(val(&f), "newer", "effective must read the edited config");
    f.d.start(&f.k).await.unwrap();
    assert_eq!(f.d.lock().state.runs[&f.k].spec.env["A"], "newer");
    let stale = |f: &Fx| f.d.list()[0].clone();
    assert_eq!(stale(&f)["stale_env"], false);
    edit("\"newer\"", "\"newest\"");
    assert_eq!(stale(&f)["stale_env"], true, "a config edit needs a restart");
    // restart picks it up
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    f.d.start(&f.k).await.unwrap();
    assert_eq!(f.d.lock().state.runs[&f.k].spec.env["A"], "newest");
    // an invalid edit is an error everywhere, never a silent fallback
    edit("domain = \"tp.local\"", "domain = \"tp local\"");
    assert!(f.d.env_effective("r").is_err());
    let row = stale(&f);
    assert_eq!(row["stale_env"], true);
    assert!(row["config_error"].as_str().is_some_and(|e| e.contains("domain")), "{row}");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    assert!(f.d.start(&f.k).await.is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn b11_adoption_turns_an_empty_transitional_record_into_a_persisted_stopped_state() {
    for status in [RunStatus::Starting, RunStatus::Stopping, RunStatus::Running] {
        let f = fixture(&[("w".to_string(), "exec sleep 300716".to_string())], "");
        f.d.set(&f.k, |r| {
            r.status = status;
            r.procs.clear();
        });
        f.d.adopt().await;
        assert_eq!(super::tests::status(&f), RunStatus::Stopped, "{status:?}");
        assert!(f.d.lock().state.runs[&f.k].note.as_deref().is_some_and(|n| n.contains("daemon restarted")));
        let disk = crate::state::load(&f.d.db).unwrap();
        assert_eq!(disk.runs[&f.k].status, RunStatus::Stopped, "reconciliation must be on disk when adopt returns");
        // and a start now works instead of reporting the stale Starting
        f.d.start(&f.k).await.unwrap();
        f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn forget_unregisters_a_stopped_run_keeps_its_files_and_is_refused_while_running_or_claimed() {
    let f = fixture(&[("w".to_string(), "exec sleep 300790".to_string())], "");
    std::fs::write(f.wt.join("keep.txt"), "mine").unwrap();
    // running: refused
    f.d.start(&f.k).await.unwrap();
    let e = f.d.worktree_forget("cli", None, &f.k).await.unwrap_err();
    assert!(format!("{e:#}").contains("stop it first"), "{e:#}");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    // claimed: refused
    f.d.claim("cli", None, &f.k, "alice", None).unwrap();
    let e = f.d.worktree_forget("cli", None, &f.k).await.unwrap_err();
    assert!(format!("{e:#}").contains("live writer claim"), "{e:#}");
    assert!(f.d.lock().state.runs.contains_key(&f.k), "a refused forget changes nothing");
    f.d.release("cli", None, &f.k, None).unwrap();
    // stopped and unclaimed: forgotten, files untouched, lease released, event written
    let host = f.d.lock().state.runs[&f.k].spec.host.clone();
    f.d.worktree_forget("cli", None, &f.k).await.unwrap();
    assert!(!f.d.lock().state.runs.contains_key(&f.k));
    assert!(!f.d.lock().state.leases.contains_key(&f.k));
    assert!(matches!(f.d.lookup(&host), Lookup::Unknown));
    assert_eq!(std::fs::read_to_string(f.wt.join("keep.txt")).unwrap(), "mine");
    let disk = crate::state::load(&f.d.db).unwrap();
    assert!(!disk.runs.contains_key(&f.k) && !disk.leases.contains_key(&f.k));
    // Audit events are written on a blocking thread; wait for it instead of racing it.
    let mut ev = serde_json::Value::Null;
    for _ in 0..50 {
        ev = f.d.events(Some("worktree"), Some(&f.k), None, 50).unwrap();
        if ev.to_string().contains("forget") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(ev.to_string().contains("forget"), "{ev}");
    assert!(f.d.worktree_forget("cli", None, &f.k).await.is_err(), "unknown after forgetting");
}

// ---- auto-install of missing dependencies ----

/// Puts a fake `bun` first on PATH for the test and restores PATH afterwards.
struct FakeBun {
    old: Option<std::ffi::OsString>,
    log: PathBuf,
}
impl Drop for FakeBun {
    fn drop(&mut self) {
        match &self.old {
            Some(o) => std::env::set_var("PATH", o),
            None => std::env::remove_var("PATH"),
        }
    }
}
/// `body` is the shell body of the shim; `$LOG` is its argv log. Every call appends its argv to the log.
fn fake_bun(dir: &Path, body: &str) -> FakeBun {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("shim-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.join("bun-argv.log");
    let script = format!("#!/bin/sh\nLOG='{}'\necho \"$@\" >> \"$LOG\"\n{body}\n", log.display());
    std::fs::write(bin.join("bun"), script).unwrap();
    std::fs::set_permissions(bin.join("bun"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var_os("PATH");
    let mut p = std::ffi::OsString::from(bin.as_os_str());
    p.push(":");
    p.push(old.clone().unwrap_or_default());
    std::env::set_var("PATH", p);
    FakeBun { old, log }
}

/// The daemon behind the real proxy, with on-demand start wired like `request_start` (which needs the global daemon).
struct Demand(Arc<Daemon>);
impl Routes for Demand {
    fn lookup(&self, host: &str) -> Lookup {
        Routes::lookup(&*self.0, host)
    }
    fn request_start(&self, run: &RunId) -> std::result::Result<(), String> {
        let (d, k) = (self.0.clone(), key(run));
        tokio::spawn(async move {
            let _ = d.start(&k).await;
        });
        Ok(())
    }
}

async fn demand_proxy(d: &Arc<Daemon>) -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(crate::proxy::serve(l, Arc::new(Demand(d.clone())), d.activity.clone()));
    port
}

async fn html_get(port: u16, host: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("GET / HTTP/1.1\r\nHost: {host}\r\nAccept: text/html\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

fn bun_worktree(wt: &Path, lock: bool) {
    std::fs::create_dir_all(wt).unwrap();
    std::fs::write(wt.join("package.json"), "{}").unwrap();
    if lock {
        std::fs::write(wt.join("bun.lock"), "").unwrap();
    }
}

const BUN_EXTRA: &str = "preset = \"node-bun\"\nmax_running = 10\n";

#[tokio::test(flavor = "current_thread")]
async fn a_start_with_missing_node_modules_installs_once_serves_the_preparing_page_then_runs() {
    let f = fixture(&[("w".to_string(), "exec sleep 300801".to_string())], BUN_EXTRA);
    bun_worktree(&f.wt, true);
    let bun = fake_bun(&f._sb.dir, "sleep 1\nmkdir -p node_modules/dep");
    let host = f.d.lock().state.runs[&f.k].spec.host.clone();
    let port = demand_proxy(&f.d).await;
    // the first hit starts the run on demand; keep hitting while it installs
    let mut pages = Vec::new();
    for _ in 0..400 {
        pages.push(html_get(port, &host).await);
        if status(&f) == RunStatus::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(status(&f), RunStatus::Running, "note: {:?}", f.d.lock().state.runs[&f.k].note);
    assert!(pages.iter().any(|p| p.starts_with("HTTP/1.1 503") && p.contains("Installing dependencies for tp/r")), "the installing page was served in between");
    assert!(f.wt.join("node_modules/dep").is_dir());
    assert_eq!(std::fs::read_to_string(&bun.log).unwrap().trim(), "install --frozen-lockfile", "one install, frozen");
    // deps are there now: a restart does not install again
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    f.d.start(&f.k).await.unwrap();
    assert_eq!(std::fs::read_to_string(&bun.log).unwrap().lines().count(), 1);
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn six_concurrent_on_demand_hits_run_at_most_two_installs_at_once() {
    let f = fixture(&[("w".to_string(), "exec sleep 300802".to_string())], BUN_EXTRA);
    let cfg = config::load_all().unwrap().remove(0);
    let mut keys = vec![f.k.clone()];
    bun_worktree(&f.wt, true);
    for i in 1..6 {
        let wt = f._sb.dir.join(format!("wt/r{i}"));
        bun_worktree(&wt, true);
        keys.push(f.d.register(&cfg, &wt, &format!("r{i}")).unwrap().0);
    }
    let active = f._sb.dir.join("active");
    std::fs::create_dir_all(&active).unwrap();
    let seen = f._sb.dir.join("seen");
    let body = format!("A='{}'\ntouch \"$A/$$\"\nls \"$A\" | wc -l >> '{}'\nsleep 0.5\nmkdir -p node_modules/dep\nrm -f \"$A/$$\"", active.display(), seen.display());
    let bun = fake_bun(&f._sb.dir, &body);
    let port = demand_proxy(&f.d).await;
    let hosts: Vec<String> = keys.iter().map(|k| f.d.lock().state.runs[k].spec.host.clone()).collect();
    let hits: Vec<_> = hosts.iter().cloned().map(|h| tokio::spawn(async move { html_get(port, &h).await })).collect();
    for h in hits {
        h.await.unwrap();
    }
    for _ in 0..600 {
        if keys.iter().all(|k| f.d.lock().state.runs[k].status == RunStatus::Running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let statuses: Vec<_> = keys.iter().map(|k| f.d.lock().state.runs[k].status).collect();
    assert!(statuses.iter().all(|s| *s == RunStatus::Running), "{statuses:?}");
    assert_eq!(std::fs::read_to_string(&bun.log).unwrap().lines().count(), 6, "each worktree installed once");
    let max = std::fs::read_to_string(&seen).unwrap().lines().filter_map(|l| l.trim().parse::<usize>().ok()).max().unwrap();
    assert_eq!(max, 2, "never more than 2 at once, and the cap was actually used");
    for k in &keys {
        f.d.stop(k, RunStatus::Stopped).await.unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_install_is_setup_failed_with_the_log_tail_and_retry_setup_finishes_it() {
    let f = fixture(&[("w".to_string(), "exec sleep 300803".to_string())], BUN_EXTRA);
    bun_worktree(&f.wt, true);
    let flag = f._sb.dir.join("fail-flag");
    std::fs::write(&flag, "x").unwrap();
    let bun = fake_bun(&f._sb.dir, &format!("if [ -f '{}' ]; then mkdir -p node_modules/partial; echo 'error: registry unreachable (boom)'; exit 1; fi\nmkdir -p node_modules/dep", flag.display()));
    let e = f.d.start(&f.k).await.unwrap_err();
    assert!(format!("{e:#}").contains("retry-setup"), "{e:#}");
    let rec = f.d.lock().state.runs[&f.k].clone();
    assert_eq!(rec.status, RunStatus::SetupFailed);
    assert!(rec.note.as_deref().is_some_and(|n| n.contains("registry unreachable (boom)")), "log tail in the note: {:?}", rec.note);
    assert!(rec.procs.is_empty(), "nothing started");
    let host = rec.spec.host.clone();
    assert!(matches!(f.d.lookup(&host), Lookup::SetupFailed { .. }));
    assert!(f.d.worktree_retry_setup("cli", None, &f.k).await.is_err(), "still failing");
    std::fs::remove_file(&flag).unwrap();
    f.d.worktree_retry_setup("cli", None, &f.k).await.unwrap();
    assert_eq!(status(&f), RunStatus::Stopped);
    assert!(f.wt.join("node_modules/dep").is_dir());
    f.d.start(&f.k).await.unwrap();
    assert_eq!(std::fs::read_to_string(&bun.log).unwrap().lines().count(), 3, "fail, fail, then one good install; the start after retry installs nothing");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn down_during_dependency_install_prevents_the_run_from_starting() {
    let f = fixture(&[("w".to_string(), "exec sleep 300850".to_string())], BUN_EXTRA);
    bun_worktree(&f.wt, true);
    let release = f._sb.dir.join("release-install");
    let install_started = f._sb.dir.join("install-started");
    let _bun = fake_bun(&f._sb.dir, &format!(
        "touch '{}'; while [ ! -e '{}' ]; do sleep 0.02; done; mkdir -p node_modules/dep",
        install_started.display(), release.display(),
    ));
    let (d, k) = (f.d.clone(), f.k.clone());
    let start = tokio::spawn(async move { d.start(&k).await });
    let began = tokio::time::timeout(Duration::from_secs(5), async {
        while !install_started.exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
    }).await;
    let stopped = tokio::time::timeout(Duration::from_secs(2), f.d.stop(&f.k, RunStatus::Stopped)).await;
    std::fs::write(release, "").unwrap();
    began.expect("the fixture installer started");
    stopped.unwrap().unwrap();
    assert!(start.await.unwrap().is_err());
    assert_eq!(status(&f), RunStatus::Stopped);
    assert!(f.d.lock().state.runs[&f.k].procs.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn missing_deps_without_a_lockfile_fail_clearly_and_never_install_unfrozen() {
    let f = fixture(&[("w".to_string(), "exec sleep 300804".to_string())], BUN_EXTRA);
    bun_worktree(&f.wt, false);
    let bun = fake_bun(&f._sb.dir, "mkdir -p node_modules/dep");
    assert!(f.d.start(&f.k).await.is_err());
    let rec = f.d.lock().state.runs[&f.k].clone();
    assert_eq!(rec.status, RunStatus::SetupFailed);
    assert!(rec.note.as_deref().is_some_and(|n| n.contains("no lockfile") && n.contains("bun.lock")), "{:?}", rec.note);
    assert!(!bun.log.exists(), "no unfrozen install was attempted");
}

#[tokio::test(flavor = "current_thread")]
async fn a_start_adds_a_missing_declared_link_and_never_replaces_a_worktrees_own_file() {
    // The old Setu linked apps/<app>/.env.local from main into every worktree; adopted worktrees
    // that never got it would start without their env. Starting repairs only what is missing.
    let sb = sandbox();
    let repo = sb.dir.join("lk.git");
    assert!(std::process::Command::new("git").args(["init", "-q", "--bare"]).arg(&repo).status().unwrap().success());
    let main_env = sb.dir.join("lk/main/app/.env.local");
    std::fs::create_dir_all(main_env.parent().unwrap()).unwrap();
    std::fs::write(&main_env, "SHARED=1\n").unwrap();
    let toml = format!(
        "project = \"lk\"\nrepo = '{}'\ndomain = \"lk.local\"\nauto_install = false\n[worktree]\nlink = [\"app/.env.local\"]\n[procs.w]\nrun = 'exec sleep 300811'\n",
        repo.display()
    );
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    std::fs::write(paths::projects_dir().join("lk.toml"), toml).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    let cfg = config::load_all().unwrap().into_iter().find(|c| c.project == "lk").unwrap();
    let (a, b) = (sb.dir.join("lk/feat-a"), sb.dir.join("lk/feat-b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(b.join("app")).unwrap();
    std::fs::write(b.join("app/.env.local"), "OWN=1\n").unwrap();
    let (ka, _) = d.register(&cfg, &a, "feat-a").unwrap();
    let (kb, _) = d.register(&cfg, &b, "feat-b").unwrap();
    d.start(&ka).await.unwrap();
    d.start(&kb).await.unwrap();
    let la = a.join("app/.env.local");
    assert!(std::fs::symlink_metadata(&la).unwrap().file_type().is_symlink(), "missing link is created on start");
    assert_eq!(std::fs::read_link(&la).unwrap(), main_env);
    assert_eq!(std::fs::read_to_string(b.join("app/.env.local")).unwrap(), "OWN=1\n", "a worktree's own file is never replaced");
    let exclude = std::fs::read_to_string(repo.join("info/exclude")).unwrap();
    assert!(exclude.lines().any(|l| l == "/app/.env.local"), "the link never shows as a change in git");
    d.stop(&ka, RunStatus::Stopped).await.unwrap();
    d.stop(&kb, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn auto_install_false_opts_out_and_starts_without_installing() {
    let f = fixture(&[("w".to_string(), "exec sleep 300805".to_string())], &format!("{BUN_EXTRA}auto_install = false\n"));
    bun_worktree(&f.wt, true);
    let bun = fake_bun(&f._sb.dir, "mkdir -p node_modules/dep");
    f.d.start(&f.k).await.unwrap();
    assert!(!bun.log.exists() && !f.wt.join("node_modules").exists());
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn b10_a_new_run_cannot_start_until_setup_succeeds_and_setup_can_be_retried() {
    let sb = sandbox();
    let wf = crate::worktree::tests::fx("b10");
    let (go, fail) = (sb.dir.join("go"), sb.dir.join("fail"));
    let toml = format!(
        "project = \"app\"\nrepo = '{}'\ndomain = \"app.local\"\n[worktree]\nmin_free = \"0\"\n[[setup.step]]\nname = \"slow\"\nrun = 'i=0; while [ ! -f {} ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done; [ ! -f {} ]'\n[procs.w]\nrun = 'exec sleep 300719'\n",
        wf.repo.display(),
        go.display(),
        fail.display()
    );
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    std::fs::write(paths::projects_dir().join("app.toml"), toml).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    let creator = {
        let d = d.clone();
        tokio::spawn(async move { d.worktree_new("cli", None, "app", "feat/b10", None, false).await })
    };
    let k = "app/feat-b10".to_string();
    for _ in 0..400 {
        if d.lock().state.runs.contains_key(&k) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::Preparing, "registered as preparing, not stopped");
    // manual start, on-demand start and the proxy lookup all see the preparing state
    let e = d.start(&k).await.unwrap_err();
    assert!(e.to_string().contains("being prepared"), "{e:#}");
    let host = d.lock().state.runs[&k].spec.host.clone();
    assert!(matches!(d.lookup(&host), Lookup::Preparing { .. }));
    assert!(d.request_start(&RunId { project: "app".into(), run: "feat-b10".into() }).is_err());
    // Initial worktree setup can't be cancelled by down. Report that without unlocking it.
    let e = d.stop(&k, RunStatus::Stopped).await.unwrap_err();
    assert!(e.to_string().contains("cannot be stopped yet"), "{e:#}");
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::Preparing);
    // setup fails: the run stays registered, setup-failed, and cannot start
    std::fs::write(&fail, "x").unwrap();
    std::fs::write(&go, "x").unwrap();
    assert!(creator.await.unwrap().is_err());
    let rec = d.lock().state.runs[&k].clone();
    assert_eq!(rec.status, RunStatus::SetupFailed);
    assert!(rec.note.as_deref().is_some_and(|n| n.contains("setup")), "{:?}", rec.note);
    assert!(matches!(d.lookup(&host), Lookup::SetupFailed { .. }));
    let e = d.start(&k).await.unwrap_err();
    assert!(format!("{e:#}").contains("retry-setup"), "{e:#}");
    assert!(d.worktree_retry_setup("cli", None, &k).await.is_err(), "still failing");
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::SetupFailed);
    // fixed: retry succeeds, the run becomes startable
    std::fs::remove_file(&fail).unwrap();
    d.worktree_retry_setup("cli", None, &k).await.unwrap();
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::Stopped);
    d.start(&k).await.unwrap();
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    // an interrupted setup (daemon died) is reconciled to setup-failed on adoption
    d.set(&k, |r| r.status = RunStatus::Preparing);
    d.adopt().await;
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::SetupFailed);
    assert_eq!(crate::state::load(&d.db).unwrap().runs[&k].status, RunStatus::SetupFailed);
}

#[tokio::test(flavor = "current_thread")]
async fn aliases_route_to_the_main_run_and_are_collision_checked() {
    let f = fixture(&[("w".to_string(), "exec sleep 300717".to_string())], "aliases = [\"Old.Name.tp.local\"]\n");
    // the fixture's run is `r`, not `main`: aliases belong to main only
    assert!(f.d.lock().state.runs[&f.k].spec.aliases.is_empty());
    assert!(matches!(f.d.lookup("old.name.tp.local"), Lookup::Unknown));
    let cfg = config::load_all().unwrap().remove(0);
    assert_eq!(cfg.aliases, vec!["old.name.tp.local".to_string()], "lowercased");
    let (km, spec) = f.d.register(&cfg, &f._sb.dir.join("wt/main"), "main").unwrap();
    assert_eq!(spec.aliases, vec!["old.name.tp.local".to_string()]);
    assert!(matches!(f.d.lookup("old.name.tp.local"), Lookup::Down { run } if run.run == "main"));
    assert!(matches!(f.d.lookup("tp.tp.local"), Lookup::Down { .. }), "the primary host still works");
    // another run may not claim the same alias
    let mut other = cfg.clone();
    other.project = "tq".into();
    other.aliases = vec!["old.name.tp.local".into()];
    let e = f.d.register(&other, &f._sb.dir.join("wt/main2"), "main").unwrap_err();
    assert!(e.to_string().contains("already belongs to run"), "{e:#}");
    let _ = km;
}

fn lk(d: &Arc<Daemon>, host: &str) -> String {
    format!("{:?}", d.lookup(host))
}

async fn events_text(d: &Arc<Daemon>, k: &str, want: &str) -> String {
    let mut ev = String::new();
    for _ in 0..50 {
        ev = d.events(Some("worktree"), Some(k), None, 50).unwrap().to_string();
        if ev.contains(want) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ev
}

#[tokio::test(flavor = "current_thread")]
async fn custom_alias_routes_like_the_main_host_through_the_proxy_and_can_be_removed() {
    let (_sb, d, k, port, wt) = web_fixture();
    let main = d.lock().state.runs[&k].spec.host.clone();
    assert!(matches!(d.lookup("demo.tp.local"), Lookup::Unknown));
    let out = d.alias_add("cli", None, &k, " Demo.TP.local ").await.unwrap();
    assert_eq!(out["host"], "demo.tp.local", "lowercased");
    assert_eq!(out["added"], true);
    assert_eq!(out["warnings"], json!([]), "under the project domain: nothing to warn about");
    assert!(out["url"].as_str().unwrap().starts_with("http://demo.tp.local:"), "{out}");
    // same lookup as the main host in every state the proxy distinguishes
    for st in [RunStatus::Stopped, RunStatus::Crashed, RunStatus::Starting, RunStatus::Stopping, RunStatus::Preparing, RunStatus::SetupFailed, RunStatus::Running] {
        d.set(&k, |r| r.status = st);
        let (a, m) = (lk(&d, "demo.tp.local"), lk(&d, &main));
        assert_eq!(a, m, "{st:?}");
        assert!(!a.contains("Unknown"), "{st:?}");
    }
    // the real proxy: pages and a forwarded request (a server in the worktree on the run's port)
    std::fs::write(wt.join("index.html"), "alias-says-hello").unwrap();
    let mut child = serve_in(&wt, port);
    let proxy = demand_proxy(&d).await;
    d.set(&k, |r| r.status = RunStatus::Preparing);
    let page = html_get(proxy, "demo.tp.local").await;
    assert!(page.contains("503") && page.contains("Setting up"), "{page}");
    d.set(&k, |r| r.status = RunStatus::Running);
    let body = html_get(proxy, "demo.tp.local").await;
    assert!(body.contains("alias-says-hello"), "{body}");
    assert!(html_get(proxy, &main).await.contains("alias-says-hello"));
    // ls shows it with its source; the main URL stays the run's URL
    let ls = d.list();
    assert_eq!(ls[0]["aliases"], json!(["demo.tp.local"]));
    assert_eq!(ls[0]["alias_sources"], json!([{ "host": "demo.tp.local", "source": "custom" }]));
    assert!(ls[0]["url"].as_str().unwrap().contains(&main));
    // removal
    let rm = d.alias_remove("cli", None, &k, "demo.tp.local").await.unwrap();
    assert_eq!(rm["removed"], true);
    assert!(matches!(d.lookup("demo.tp.local"), Lookup::Unknown));
    assert!(!html_get(proxy, "demo.tp.local").await.contains("alias-says-hello"));
    assert!(html_get(proxy, &main).await.contains("alias-says-hello"), "the main host still works");
    assert!(d.alias_remove("cli", None, &k, "demo.tp.local").await.unwrap_err().to_string().contains("not a custom alias"));
    assert_eq!(d.alias_list(None).unwrap(), json!([]));
    let _ = child.kill();
    let _ = child.wait();
    // add and remove each wrote an event
    let ev = events_text(&d, &k, "alias-remove").await;
    assert!(ev.contains("alias-add") && ev.contains("alias-remove") && ev.contains("demo.tp.local"), "{ev}");
}

#[tokio::test(flavor = "current_thread")]
async fn custom_aliases_are_collision_checked_against_every_run_and_every_kind_of_host() {
    let f = fixture(&[("w".to_string(), "exec sleep 300731".to_string())], "aliases = [\"Old.Name.tp.local\"]\n");
    let cfg = config::load_all().unwrap().remove(0);
    let (km, mspec) = f.d.register(&cfg, &f._sb.dir.join("wt/main"), "main").unwrap();
    let d = &f.d;
    let r_host = d.lock().state.runs[&f.k].spec.host.clone();
    // another run's config alias, its main host, and the run's own main host
    let e = d.alias_add("cli", None, &f.k, "old.name.tp.local").await.unwrap_err().to_string();
    assert!(e.contains("config alias") && e.contains(&km), "{e}");
    let e = d.alias_add("cli", None, &f.k, &mspec.host).await.unwrap_err().to_string();
    assert!(e.contains("the main URL") && e.contains(&km), "{e}");
    let e = d.alias_add("cli", None, &km, &r_host).await.unwrap_err().to_string();
    assert!(e.contains("the main URL") && e.contains(&f.k), "{e}");
    // a custom alias of one run blocks the same name on another
    d.alias_add("cli", None, &f.k, "shared.example.test").await.unwrap();
    let e = d.alias_add("cli", None, &km, "SHARED.example.test").await.unwrap_err().to_string();
    assert!(e.contains("custom alias") && e.contains(&f.k), "{e}");
    assert!(matches!(d.lookup("shared.example.test"), Lookup::Down { run } if format!("{run}") == f.k), "the first owner keeps it");
    // adding the same one again is a no-op
    assert_eq!(d.alias_add("cli", None, &f.k, "shared.example.test").await.unwrap()["added"], false);
    assert_eq!(d.lock().state.runs[&f.k].custom_aliases, ["shared.example.test"]);
    // a run that would register with that name as its main host is refused too
    let mut cfg2 = cfg.clone();
    cfg2.domain = "example.test".into();
    let e = d.register(&cfg2, &f._sb.dir.join("wt/shared"), "shared").unwrap_err().to_string();
    assert!(e.contains("already belongs to run"), "{e}");
    // and so is a config alias of a newly registered run
    let mut cfg3 = cfg.clone();
    cfg3.project = "tq".into();
    cfg3.aliases = vec!["shared.example.test".into()];
    assert!(d.register(&cfg3, &f._sb.dir.join("wt/main3"), "main").unwrap_err().to_string().contains("already belongs to run"));
}

#[tokio::test(flavor = "current_thread")]
async fn custom_alias_rejects_invalid_hosts_and_warns_when_nothing_resolves_the_name() {
    let (_sb, d, k, _port, _wt) = web_fixture();
    let long = format!("{}.tp.local", vec!["a".repeat(63); 4].join("."));
    for bad in ["127.0.0.1", "::1", "*.tp.local", "a b.tp.local", "under_score.tp.local", "", "tp.local:8080", long.as_str()] {
        assert!(d.alias_add("cli", None, &k, bad).await.is_err(), "{bad:?}");
    }
    assert!(d.lock().state.runs[&k].custom_aliases.is_empty(), "refusals change nothing");
    // anything else is accepted; unresolvable names come with the fix
    let w = d.alias_add("cli", None, &k, "demo.example.test").await.unwrap();
    let text = w["warnings"][0].as_str().unwrap();
    assert!(text.contains("nothing resolves") && text.contains("`domain`") && text.contains("setu setup") && text.contains(".test"), "{text}");
    for ok in ["demo.localhost", "localhost", "deep.er.tp.local", "tp.local"] {
        let o = d.alias_add("cli", None, &k, ok).await.unwrap();
        assert_eq!(o["warnings"], json!([]), "{ok}: Setu already answers for it");
    }
    assert_eq!(d.lock().state.runs[&k].custom_aliases.len(), 5);
    // a name that merely ends like a domain is not under it
    let o = d.alias_add("cli", None, &k, "notp.local").await.unwrap();
    assert_eq!(o["warnings"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn custom_aliases_survive_a_daemon_restart_and_are_dropped_with_forget_and_rm() {
    let (_sb, d, k, _port, _wt) = web_fixture();
    d.alias_add("cli", None, &k, "keep.tp.local").await.unwrap();
    d.alias_add("cli", None, &k, "demo.example.test").await.unwrap();
    assert_eq!(crate::state::load(&d.db).unwrap().runs[&k].custom_aliases, ["keep.tp.local", "demo.example.test"]);
    // a fresh daemon over the same database, as after a restart
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d2 = Daemon::new(tx).unwrap();
    d2.adopt().await;
    assert!(matches!(d2.lookup("keep.tp.local"), Lookup::Down { .. }));
    assert!(matches!(d2.lookup("demo.example.test"), Lookup::Down { .. }));
    assert_eq!(d2.list()[0]["alias_sources"].as_array().unwrap().len(), 2);
    // a config re-registration (what `up` does) keeps them
    let cfg = config::load_all().unwrap().remove(0);
    let wt = d2.lock().state.runs[&k].spec.worktree.clone();
    d2.register(&cfg, &wt, "r").unwrap();
    assert_eq!(d2.lock().state.runs[&k].custom_aliases.len(), 2);
    // forget drops them, in memory and on disk, and frees the names
    d2.worktree_forget("cli", None, &k).await.unwrap();
    assert!(matches!(d2.lookup("keep.tp.local"), Lookup::Unknown));
    assert!(!crate::state::load(&d2.db).unwrap().runs.contains_key(&k));
    let ev = events_text(&d2, &k, "forget").await;
    assert!(ev.contains("keep.tp.local"), "the forget event names what was dropped: {ev}");
    // rm's teardown step (DaemonHost::drop_state) drops them too
    let (k2, _) = d2.register(&cfg, &wt, "r").unwrap();
    assert!(d2.lock().state.runs[&k2].custom_aliases.is_empty(), "a re-registered run starts with none");
    d2.alias_add("cli", None, &k2, "keep.tp.local").await.unwrap();
    let host = DaemonHost { d: Arc::clone(&d2), key: k2.clone(), rt: tokio::runtime::Handle::current() };
    crate::worktree::RmHost::drop_state(&host).unwrap();
    assert!(matches!(d2.lookup("keep.tp.local"), Lookup::Unknown));
    d2.persist_durable().await.unwrap();
    assert!(!crate::state::load(&d2.db).unwrap().runs.contains_key(&k2));
}

#[tokio::test(flavor = "current_thread")]
async fn alias_socket_commands_add_list_and_remove() {
    let (_sb, d, k, _port, _wt) = web_fixture();
    let add = crate::api::handle(&d, &json!({ "cmd": "alias.add", "run": "r", "host": "api.tp.local", "actor": "mcp", "client": "t" })).await.unwrap();
    assert_eq!(add["run"], k);
    let all = crate::api::handle(&d, &json!({ "cmd": "alias.ls" })).await.unwrap();
    assert_eq!(all[0]["host"], "api.tp.local");
    assert_eq!(all[0]["source"], "custom");
    let one = crate::api::handle(&d, &json!({ "cmd": "alias.ls", "run": k })).await.unwrap();
    assert_eq!(one.as_array().unwrap().len(), 1);
    assert!(crate::api::handle(&d, &json!({ "cmd": "alias.add", "run": "r" })).await.is_err(), "host is required");
    assert!(crate::api::handle(&d, &json!({ "cmd": "alias.add", "run": "nope", "host": "x.tp.local" })).await.is_err());
    crate::api::handle(&d, &json!({ "cmd": "alias.rm", "run": k, "host": "api.tp.local" })).await.unwrap();
    assert_eq!(crate::api::handle(&d, &json!({ "cmd": "alias.ls" })).await.unwrap(), json!([]));
    let ev = events_text(&d, &k, "alias-remove").await;
    assert!(ev.contains("\"mcp\"") && ev.contains("alias-add"), "{ev}");
}

/// A daemon with one run `tp/r` whose web proc is declared (not started) and a leased web port.
fn web_fixture() -> (Sandbox, Arc<Daemon>, String, u16, std::path::PathBuf) {
    let sb = sandbox();
    let toml = "project = \"tp\"\nrepo = \"/nonexistent/tp.git\"\ndomain = \"tp.local\"\n[ports.web]\n[procs.w]\nrun = 'exec sleep 300722'\nport = \"web\"\n";
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    std::fs::write(paths::projects_dir().join("tp.toml"), toml).unwrap();
    let wt = std::fs::canonicalize(&sb.dir).unwrap().join("wt/r");
    std::fs::create_dir_all(&wt).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    let cfg = config::load_all().unwrap().remove(0);
    let (k, spec) = d.register(&cfg, &wt, "r").unwrap();
    let port = spec.ports["web"];
    (sb, d, k, port, wt)
}

fn serve_in(dir: &Path, port: u16) -> std::process::Child {
    std::fs::create_dir_all(dir).unwrap();
    let child = std::process::Command::new("python3")
        .args(["-m", "http.server", &port.to_string(), "--bind", "127.0.0.1"])
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child
}

#[tokio::test(flavor = "current_thread")]
async fn external_a_server_from_the_runs_own_worktree_on_its_port_is_adopted_routed_and_stoppable() {
    let (_sb, d, k, port, wt) = web_fixture();
    let mut child = serve_in(&wt, port);
    let pid = child.id() as i32;
    // the sweep notices it (no request needed)
    let me = d.clone();
    assert_eq!(tokio::task::spawn_blocking(move || me.detect_external_all()).await.unwrap(), vec![k.clone()]);
    let rec = d.lock().state.runs[&k].clone();
    assert_eq!(rec.status, RunStatus::Running);
    assert!(supervisor::is_external(&rec.procs[0]) && rec.procs[0].pid == pid);
    let host = rec.spec.host.clone();
    assert!(matches!(d.lookup(&host), Lookup::Up { port: p, .. } if p == port), "the proxy routes to the external server");
    assert_eq!(d.list()[0]["external"], true);
    assert_eq!(d.list()[0]["status"], "running");
    // a start does not launch a second server
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    let mut gone = false;
    for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !gone {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(gone, "Down must stop the external server after re-proving it");
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::Stopped);
}

#[tokio::test(flavor = "current_thread")]
async fn external_start_adopts_instead_of_starting_a_second_server_and_restart_makes_setu_the_owner() {
    let (_sb, d, k, port, wt) = web_fixture();
    let mut child = serve_in(&wt, port);
    d.start(&k).await.unwrap();
    let rec = d.lock().state.runs[&k].clone();
    assert_eq!(rec.status, RunStatus::Running);
    assert!(rec.procs.len() == 1 && supervisor::is_external(&rec.procs[0]), "no second server was spawned");
    // restart: the external server is stopped, then Setu starts (and owns) its own
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = child.kill();
    let _ = child.wait();
    d.start(&k).await.unwrap();
    let rec = d.lock().state.runs[&k].clone();
    assert!(rec.procs.iter().all(|p| !supervisor::is_external(p)) && !rec.procs.is_empty(), "Setu owns the new process");
    d.stop(&k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn external_a_listener_outside_the_worktree_is_busy_and_never_signalled() {
    let (sb, d, k, port, _wt) = web_fixture();
    let mut stranger = serve_in(&std::fs::canonicalize(&sb.dir).unwrap().join("elsewhere"), port);
    let me = d.clone();
    assert!(tokio::task::spawn_blocking(move || me.detect_external_all()).await.unwrap().is_empty());
    let e = d.start(&k).await.unwrap_err();
    assert!(e.to_string().contains("in use by another process"), "{e:#}");
    assert!(d.lock().state.runs[&k].procs.is_empty());
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(stranger.try_wait().unwrap().is_none(), "an unrelated listener must never be signalled");
    let _ = stranger.kill();
    let _ = stranger.wait();
}

#[tokio::test(flavor = "current_thread")]
async fn external_down_re_proves_the_claim_and_leaves_a_process_that_no_longer_matches_alone() {
    let (_sb, d, k, port, _wt) = web_fixture();
    // a process that does not listen on the port (the original server is gone, the pid was reused)
    let mut other = std::process::Command::new("sleep").arg("300723").spawn().unwrap();
    let st = procinfo::start_time(other.id() as i32).unwrap();
    assert!(d.mark_external(&k, other.id() as i32, st, port));
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(other.try_wait().unwrap().is_none(), "not signalled: it does not listen on the port from this worktree");
    let rec = d.lock().state.runs[&k].clone();
    assert!(rec.procs.is_empty() && rec.note.as_deref().is_some_and(|n| n.contains("not signalled")), "{:?}", rec.note);
    let _ = other.kill();
    let _ = other.wait();
}

// ---- v1 process groups: the listener's whole group and its sidecar groups ----

const GROUP_FIXTURE: &str = r#"
import os, sys, subprocess, time
d, port, pf, role, other = sys.argv[1:6]
if os.fork() != 0:
    sys.exit(0)
os.setsid()
os.chdir(d)
dn = os.open(os.devnull, os.O_RDWR)
for fd in (0, 1, 2):
    os.dup2(dn, fd)
def publish():
    open(pf + ".tmp", "w").write(str(os.getpid()))
    os.rename(pf + ".tmp", pf)
if role == "shell":
    publish()
    os.execvp("sh", ["sh", "-c", "sleep 300; true"])
if port != "0":
    subprocess.Popen(["sh", "-c", "python3 -m http.server %s --bind 127.0.0.1; true" % port])
else:
    subprocess.Popen(["sleep", "300"])
publish()
while True:
    time.sleep(0.1)
    if os.path.exists(pf + ".move"):
        os.chdir(other)
"#;

/// A recorded v1 group leader. Dropping it kills that group (the test's own process, by recorded pid).
struct V1Grp {
    leader: i32,
    start: u64,
    flag: std::path::PathBuf,
}
impl Drop for V1Grp {
    fn drop(&mut self) {
        if procinfo::start_time(self.leader) == Some(self.start) {
            // SAFETY: killpg of the group whose leader this test spawned and just re-proved.
            unsafe { libc::killpg(self.leader, libc::SIGKILL) };
        }
    }
}

/// An orphaned (ppid 1) session leader with cwd `cwd`: the leader double-forks and its parent exits.
/// `port` Some: its child chain ends in an HTTP listener on that port.
fn v1_group(sandbox_dir: &Path, cwd: &Path, port: Option<u16>, role: &str, tag: &str, orphan: bool) -> V1Grp {
    let pf = sandbox_dir.join(format!("{tag}.pid"));
    let other = sandbox_dir.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let mut cmd = std::process::Command::new("python3");
    cmd.args(["-c", GROUP_FIXTURE]).arg(cwd).arg(port.unwrap_or(0).to_string()).arg(&pf).arg(role).arg(&other);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if orphan {
        assert!(cmd.status().unwrap().success());
    } else {
        // not orphaned: this test process stays the parent of a plain session leader
        use std::os::unix::process::CommandExt;
        let script = "import os,sys,time\nos.chdir(sys.argv[1])\nopen(sys.argv[2],'w').write(str(os.getpid()))\ntime.sleep(300)";
        let mut c = std::process::Command::new("python3");
        c.args(["-c", script]).arg(cwd).arg(&pf).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        // SAFETY: setsid in the forked child before exec.
        unsafe { c.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) }) };
        std::mem::forget(c.spawn().unwrap());
    }
    let mut leader = 0;
    for _ in 0..200 {
        if let Ok(t) = std::fs::read_to_string(&pf) {
            if let Ok(n) = t.trim().parse::<i32>() {
                leader = n;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(leader > 1, "fixture {tag} did not start");
    if let Some(p) = port {
        for _ in 0..200 {
            if std::net::TcpStream::connect(("127.0.0.1", p)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let start = procinfo::start_time(leader).unwrap();
    V1Grp { leader, start, flag: pf.with_extension("pid.move") }
}

async fn all_gone(g: &V1Grp, members: &[i32]) -> bool {
    for _ in 0..150 {
        if procinfo::group_pids(g.leader).is_empty() && members.iter().all(|p| !procinfo::alive(*p)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn detect(d: &Arc<Daemon>) -> Vec<String> {
    let me = d.clone();
    tokio::task::spawn_blocking(move || me.detect_external_all()).await.unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_detection_records_the_listener_group_and_the_sidecar_group_and_down_stops_every_process() {
    let (sb, d, k, port, wt) = web_fixture();
    let app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let side = v1_group(&sb.dir, &wt, None, "sidecar", "side", true);
    let app_members = procinfo::group_pids(app.leader);
    let side_members = procinfo::group_pids(side.leader);
    assert!(app_members.len() >= 3 && side_members.len() >= 2, "fixture trees: {app_members:?} {side_members:?}");
    assert_eq!(procinfo::ident(app.leader).unwrap().ppid, 1, "orphaned to launchd");
    assert_eq!(detect(&d).await, vec![k.clone()]);
    let rec = d.lock().state.runs[&k].clone();
    assert_eq!(rec.status, RunStatus::Running);
    assert_eq!(rec.procs.len(), 2, "{:?}", rec.procs);
    assert!(rec.procs[0].name == supervisor::EXTERNAL_PROC && rec.procs[0].pid == app.leader && rec.procs[0].start_time == app.start);
    assert!(rec.procs[0].members.len() == 1 && procinfo::listening_ports(rec.procs[0].members[0].0).contains(&port), "listener is the evidence");
    assert!(rec.procs[1].name == supervisor::EXTERNAL_SIDECAR && rec.procs[1].pid == side.leader);
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(all_gone(&app, &app_members).await, "listener group must be gone");
    assert!(all_gone(&side, &side_members).await, "sidecar group must be gone");
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::Stopped);
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_runs_are_readopted_routed_and_never_signalled_after_a_daemon_restart() {
    let (sb, d, k, port, wt) = web_fixture();
    let app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let side = v1_group(&sb.dir, &wt, None, "sidecar", "side", true);
    let (am, sm) = (procinfo::group_pids(app.leader), procinfo::group_pids(side.leader));
    assert_eq!(detect(&d).await, vec![k.clone()]);
    d.persist_durable().await.unwrap();
    let before = d.lock().state.runs[&k].procs.clone();
    let host = d.lock().state.runs[&k].spec.host.clone();
    // a fresh daemon over the same state database, as after a restart
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d2 = Daemon::new(tx).unwrap();
    d2.adopt().await;
    let rec = d2.lock().state.runs[&k].clone();
    assert_eq!(rec.status, RunStatus::Running, "not crashed or stopped: {:?}", rec.note);
    assert_eq!(rec.procs, before, "the external records are kept as they were");
    assert!(rec.procs.iter().all(supervisor::is_external));
    assert!(matches!(d2.lookup(&host), Lookup::Up { port: p, .. } if p == port), "still routed");
    assert_eq!(d2.list()[0]["external"], true);
    assert!(!am.iter().chain(sm.iter()).any(|p| !procinfo::alive(*p)), "nothing was signalled");
    assert_eq!(crate::state::load(&d2.db).unwrap().runs[&k].status, RunStatus::Running);
    // and Setu still stops it on request, after re-proving the claim
    d2.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(all_gone(&app, &am).await && all_gone(&side, &sm).await);
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_run_whose_group_leader_exited_is_still_readopted_after_a_daemon_restart() {
    let (sb, d, k, port, wt) = web_fixture();
    let app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let am = procinfo::group_pids(app.leader);
    assert_eq!(detect(&d).await, vec![k.clone()]);
    d.persist_durable().await.unwrap();
    let listener = d.lock().state.runs[&k].procs[0].members[0].0;
    // the leader (the v1 launcher) is gone; the listener it started lives on
    // SAFETY: SIGKILL to the leader this test spawned and re-proved by its start time.
    unsafe { libc::kill(app.leader, libc::SIGKILL) };
    for _ in 0..100 {
        if !procinfo::alive(app.leader) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d2 = Daemon::new(tx).unwrap();
    d2.adopt().await;
    let rec = d2.lock().state.runs[&k].clone();
    assert_eq!(rec.status, RunStatus::Running, "{:?}", rec.note);
    assert!(rec.procs.iter().all(supervisor::is_external));
    assert!(procinfo::alive(listener), "the listener was not signalled");
    // SAFETY: cleanup of the listener this test spawned.
    unsafe { libc::killpg(app.leader, libc::SIGKILL) };
    for p in am {
        unsafe { libc::kill(p, libc::SIGKILL) };
    }
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_restart_stops_both_groups_and_setu_then_owns_its_own() {
    let (sb, d, k, port, wt) = web_fixture();
    let app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let side = v1_group(&sb.dir, &wt, None, "sidecar", "side", true);
    let (am, sm) = (procinfo::group_pids(app.leader), procinfo::group_pids(side.leader));
    d.start(&k).await.unwrap();
    let rec = d.lock().state.runs[&k].clone();
    assert!(rec.procs.len() == 2 && rec.procs.iter().all(supervisor::is_external), "adopted, no second server");
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(all_gone(&app, &am).await && all_gone(&side, &sm).await);
    d.start(&k).await.unwrap();
    let rec = d.lock().state.runs[&k].clone();
    assert!(!rec.procs.is_empty() && rec.procs.iter().all(|p| !supervisor::is_external(p)), "Setu owns the new process");
    d.stop(&k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_a_group_leader_whose_parent_is_not_1_is_never_recorded_or_signalled() {
    let (sb, d, k, port, wt) = web_fixture();
    let app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let mine = v1_group(&sb.dir, &wt, None, "sidecar", "mine", false);
    assert_eq!(procinfo::ident(mine.leader).unwrap().ppid, std::process::id() as i32);
    assert_eq!(detect(&d).await, vec![k.clone()]);
    let rec = d.lock().state.runs[&k].clone();
    assert!(rec.procs.iter().all(|p| p.pid != mine.leader), "{:?}", rec.procs);
    // the record is simply absent, so Down leaves that group alone
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(procinfo::alive(mine.leader) && procinfo::start_time(mine.leader) == Some(mine.start));
    drop(app);
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_a_shell_is_never_signalled() {
    let (sb, d, k, port, wt) = web_fixture();
    let _app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let sh = v1_group(&sb.dir, &wt, None, "shell", "sh", true);
    // The fixture publishes its pid just before it execs into `sh`, so under a loaded test run
    // the name can briefly still be the interpreter's. Wait for the exec, then check.
    let is_shell = || procinfo::exe_name(sh.leader).is_some_and(|n| procinfo::is_shell_name(&n));
    let execed = (0..100).any(|_| is_shell() || { std::thread::sleep(std::time::Duration::from_millis(20)); false });
    assert!(execed, "{:?}", procinfo::exe_name(sh.leader));
    assert_eq!(detect(&d).await, vec![k.clone()]);
    assert!(d.lock().state.runs[&k].procs.iter().all(|p| p.pid != sh.leader), "a shell is not a sidecar");
    // a forged record for the shell is refused at stop time too
    let forged = crate::model::ProcRecord { name: supervisor::EXTERNAL_SIDECAR.into(), pid: sh.leader, start_time: sh.start, escaped: vec![], members: vec![] };
    assert!(!supervisor::stop_external(&forged, &wt, port, Duration::from_millis(200)).await.unwrap());
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(procinfo::alive(sh.leader));
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_a_leader_whose_cwd_moved_out_of_the_worktree_is_never_signalled() {
    let (sb, d, k, port, wt) = web_fixture();
    let _app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let side = v1_group(&sb.dir, &wt, None, "sidecar", "side", true);
    assert_eq!(detect(&d).await, vec![k.clone()]);
    assert!(d.lock().state.runs[&k].procs.iter().any(|p| p.pid == side.leader));
    std::fs::write(&side.flag, "").unwrap();
    let mut moved = false;
    for _ in 0..100 {
        if procinfo::cwd(side.leader).is_some_and(|c| !c.starts_with(&wt)) {
            moved = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(moved, "fixture leader changed directory");
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(procinfo::alive(side.leader) && !procinfo::group_pids(side.leader).is_empty(), "moved leader's group untouched");
    let note = d.lock().state.runs[&k].note.clone().unwrap_or_default();
    assert!(note.contains("not signalled"), "{note}");
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_a_recycled_leader_with_a_different_start_time_is_never_signalled() {
    let (sb, d, k, port, wt) = web_fixture();
    let _app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let side = v1_group(&sb.dir, &wt, None, "sidecar", "side", true);
    assert_eq!(detect(&d).await, vec![k.clone()]);
    d.set(&k, |r| {
        for p in r.procs.iter_mut().filter(|p| p.pid == side.leader) {
            p.start_time += 1;
        }
    });
    d.stop(&k, RunStatus::Stopped).await.unwrap();
    assert!(procinfo::alive(side.leader) && procinfo::start_time(side.leader) == Some(side.start));
    assert!(!procinfo::group_pids(side.leader).is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn external_v1_sweep_stops_leftover_sidecars_once_the_listener_group_is_gone() {
    let (sb, d, k, port, wt) = web_fixture();
    let app = v1_group(&sb.dir, &wt, Some(port), "listener", "app", true);
    let side = v1_group(&sb.dir, &wt, None, "sidecar", "side", true);
    let (am, sm) = (procinfo::group_pids(app.leader), procinfo::group_pids(side.leader));
    assert_eq!(detect(&d).await, vec![k.clone()]);
    d.sweep().await;
    assert_eq!(d.lock().state.runs[&k].status, RunStatus::Running, "the listener group lives, so the run stays running");
    // SAFETY: the test's own fixture group, leader proved by start time.
    unsafe { libc::killpg(app.leader, libc::SIGKILL) };
    assert!(all_gone(&app, &am).await);
    d.sweep().await;
    assert!(all_gone(&side, &sm).await, "leftover sidecar group stopped");
    let rec = d.lock().state.runs[&k].clone();
    assert!(rec.status == RunStatus::Stopped && rec.procs.is_empty(), "{:?} {:?}", rec.status, rec.procs);
}

const NO_SERVER_MSG: &str = "tp/r has no dev server configured. Add a [procs.web] to ~/.config/setu/projects/tp.toml";

#[tokio::test(flavor = "current_thread")]
async fn a_project_with_no_procs_is_never_started_and_reports_no_server() {
    let f = fixture(&[], "");
    let (d, k) = (f.d.clone(), f.k.clone());
    // start and restart refuse with the clear message and change nothing.
    let e = d.start(&k).await.unwrap_err();
    assert_eq!(format!("{e:#}"), NO_SERVER_MSG);
    let e = d.require_server(&k).await.unwrap_err();
    assert_eq!(format!("{e:#}"), NO_SERVER_MSG);
    assert_eq!(status(&f), RunStatus::Stopped);
    assert_eq!(recorded(&f), 0);
    // ls and describe: status no-server, no URL, the note says what to add.
    let ls = d.list();
    let v = &ls.as_array().unwrap()[0];
    assert_eq!((v["status"].as_str(), v["url"].is_null(), v["note"].as_str()), (Some("no-server"), true, Some(NO_SERVER_MSG)));
    assert_eq!(d.describe(&k).unwrap()["status"], "no-server");
    // The proxy hears NoServer and an on-demand start is refused too.
    assert!(matches!(d.lookup("r.tp.local"), Lookup::NoServer { .. }));
    assert_eq!(d.request_start(&RunId { project: "tp".into(), run: "r".into() }).unwrap_err(), NO_SERVER_MSG);
    // The worktree stays adopted: it can be claimed and released, and is still a run.
    d.claim("t", None, &k, "agent", None).unwrap();
    assert_eq!(d.claims_list().as_array().unwrap().len(), 1);
    d.release("t", None, &k, Some("agent")).unwrap();
    assert!(d.lock().state.runs.contains_key(&k));
}

#[tokio::test(flavor = "current_thread")]
async fn a_no_server_run_left_crashed_by_an_older_daemon_is_no_server_not_a_crash() {
    let f = fixture(&[], "");
    f.d.set(&f.k, |r| {
        r.status = RunStatus::Crashed;
        r.note = Some("the web process is gone".into());
    });
    let v = f.d.describe(&f.k).unwrap();
    assert_eq!((v["status"].as_str(), v["note"].as_str()), (Some("no-server"), Some(NO_SERVER_MSG)));
    f.d.set(&f.k, |r| r.status = RunStatus::Running);
    f.d.sweep().await;
    assert_eq!(status(&f), RunStatus::Stopped, "a no-proc run is never crash-stopped");
    assert!(f.d.lock().state.runs[&f.k].note.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn procs_without_a_port_start_normally_and_the_url_says_no_http() {
    let f = fixture(&[("w".to_string(), "exec sleep 300703".to_string())], "");
    let host = "r.tp.local";
    f.d.start(&f.k).await.unwrap();
    for _ in 0..100 {
        if status(&f) == RunStatus::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status(&f), RunStatus::Running);
    assert!(matches!(f.d.lookup(host), Lookup::NoHttp { .. }));
    assert_eq!(f.d.describe(&f.k).unwrap()["status"], "running");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    pkill("sleep 300703");
}

/// A web proc serving `port.web` with python's static server, plus the given extra procs.
fn web_and(extra_procs: &str) -> Fx {
    web_and_after(0, extra_procs)
}

fn web_and_after(delay_secs: u32, extra_procs: &str) -> Fx {
    fixture_toml(&format!("[ports.web]\n[procs.web]\nrun = 'sleep {delay_secs}; exec python3 -m http.server {{port.web}} --bind 127.0.0.1'\nport = \"web\"\n{extra_procs}"))
}

async fn wait_status(f: &Fx, want: RunStatus) {
    for _ in 0..300 {
        if status(f) == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("run never reached {want:?}; is {:?} ({:?})", status(f), f.d.lock().state.runs[&f.k].note);
}

fn proc_state(f: &Fx, name: &str) -> String {
    let v = f.d.describe(&f.k).unwrap();
    v["proc_states"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()["state"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "current_thread")]
async fn a_worker_that_crashes_at_startup_does_not_block_the_web_proc() {
    // The worker exits (code 1) while the run is still waiting for the web port. on_exit drops it
    // from the run's procs; the readiness waiter used to read that as "a newer incarnation" and give
    // up, leaving the run `starting` (and the proxy answering 503) for good.
    // The web proc opens its port only after a second, so the worker is gone before readiness.
    let mut f = web_and_after(1, "[procs.worker]\nrun = 'sleep 0.3; exit 1'\n");
    f.d.start(&f.k).await.unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), f.rx.recv()).await.unwrap().unwrap();
    assert_eq!(ev.proc, "worker");
    f.d.on_exit(ev).await;
    wait_status(&f, RunStatus::Running).await;
    let host = "r.tp.local";
    assert!(matches!(f.d.lookup(host), Lookup::Up { .. }), "the domain is served");
    let v = f.d.describe(&f.k).unwrap();
    assert!(v["note"].as_str().unwrap().contains("worker exited (code 1)"), "{v}");
    assert_eq!(proc_state(&f, "worker"), "exited");
    assert_eq!(proc_state(&f, "web"), "running");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_start_skips_on_demand_procs_and_start_proc_and_stop_proc_run_them() {
    let f = web_and("[procs.worker]\nrun = 'exec sleep 300811'\nautostart = false\n");
    // not up yet: refused with a clear message
    let e = f.d.start_proc(&f.k, "worker").await.unwrap_err();
    assert!(e.to_string().contains("start the run first"), "{e:#}");
    assert_eq!(proc_state(&f, "worker"), "off");
    f.d.start(&f.k).await.unwrap();
    wait_status(&f, RunStatus::Running).await;
    assert!(!pgrep("sleep 300811"), "an on-demand proc does not start with the run");
    assert_eq!(recorded(&f), 1);
    assert_eq!(proc_state(&f, "worker"), "off");
    // its env and port are still part of the run
    assert!(f.d.lock().state.runs[&f.k].spec.procs.iter().any(|p| p.name == "worker" && !p.autostart));
    // a sweep does not treat the missing worker as a crash
    f.d.sweep().await;
    assert_eq!(status(&f), RunStatus::Running);
    f.d.start_proc(&f.k, "worker").await.unwrap();
    assert!(pgrep("sleep 300811"));
    assert_eq!(proc_state(&f, "worker"), "running");
    let e = f.d.start_proc(&f.k, "worker").await.unwrap_err();
    assert!(e.to_string().contains("already running"), "{e:#}");
    let e = f.d.start_proc(&f.k, "nope").await.unwrap_err();
    assert!(e.to_string().contains("no proc"), "{e:#}");
    f.d.stop_proc(&f.k, "worker").await.unwrap();
    assert!(!still_running("sleep 300811").await);
    assert_eq!(proc_state(&f, "worker"), "off");
    assert_eq!(status(&f), RunStatus::Running, "stopping a worker leaves the run up");
    assert_eq!(f.d.lock().state.runs[&f.k].note, None, "a deliberate stop is not a crash");
    let e = f.d.stop_proc(&f.k, "web").await.unwrap_err();
    assert!(e.to_string().contains("setu down"), "{e:#}");
    // a started on-demand proc goes down with the run, and a restart does not bring it back
    f.d.start_proc(&f.k, "worker").await.unwrap();
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    assert!(!still_running("sleep 300811").await);
    f.d.start(&f.k).await.unwrap();
    assert!(!pgrep("sleep 300811"));
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
    pkill("sleep 300811");
}

#[tokio::test(flavor = "current_thread")]
async fn a_run_whose_procs_are_all_on_demand_stays_up_and_logs_say_off() {
    let f = fixture_toml("[procs.a]\nrun = 'exec sleep 300812'\nautostart = false\n");
    f.d.start(&f.k).await.unwrap();
    wait_status(&f, RunStatus::Running).await;
    f.d.sweep().await;
    assert_eq!(status(&f), RunStatus::Running, "nothing must stay alive, so nothing is dead");
    let l = f.d.logs(&f.k, Some("a"), 10).unwrap();
    assert_eq!(l["off"], true);
    assert!(l["text"].as_str().unwrap().contains("is off"), "{l}");
    f.d.stop(&f.k, RunStatus::Stopped).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn declared_raw_worktrees_are_adopted_once_and_others_are_left_alone() {
    let sb = sandbox();
    let root = sb.dir.canonicalize().unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let o = std::process::Command::new("git").current_dir(dir).args(["-c", "user.email=e@e", "-c", "user.name=e", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    git(&root, &["init", "-q", "--bare", "-b", "main", "tp.git"]);
    git(&root, &["init", "-q", "-b", "main", "seed"]);
    std::fs::write(root.join("seed/a"), "a").unwrap();
    std::fs::write(root.join("seed/.gitignore"), "out/\n").unwrap();
    git(&root.join("seed"), &["add", "a", ".gitignore"]);
    git(&root.join("seed"), &["commit", "-q", "-m", "a"]);
    git(&root.join("seed"), &["push", "-q", &root.join("tp.git").display().to_string(), "main"]);
    let repo = root.join("tp.git");
    let (check, other) = (root.join("checks/check-1"), root.join("elsewhere/y"));
    git(&repo, &["worktree", "add", "-q", "-b", "c1", &check.display().to_string(), "main"]);
    git(&repo, &["worktree", "add", "-q", "-b", "y", &other.display().to_string(), "main"]);
    std::fs::create_dir_all(paths::projects_dir()).unwrap();
    let toml = format!("project = \"tp\"\nrepo = '{}'\ndomain = \"tp.local\"\n[worktree]\nscratch = ['{}/checks/check-*']\n[[disk.item]]\nname = 'out'\nkind = 'output'\npaths = ['out']\nclean_after = '1h'\n", repo.display(), root.display());
    std::fs::create_dir_all(check.join("out")).unwrap();
    std::fs::write(check.join("out/x"), "x").unwrap();
    std::fs::write(paths::projects_dir().join("tp.toml"), toml).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let d = Daemon::new(tx).unwrap();
    let cfgs = config::load_all().unwrap();
    let adopted = d.adopt_declared(&cfgs);
    assert_eq!(adopted.len(), 1, "{adopted:?}");
    let rec = d.lock().state.runs[&adopted[0]].clone();
    assert_eq!(rec.spec.worktree, check);
    // Counted as idle from now, never from file times.
    assert!(rec.stopped_at.is_some_and(|t| crate::disk::now_secs() - t < 60));
    // Nothing changed inside it, and the undeclared worktree stays unmanaged.
    assert!(std::fs::read_dir(&check).unwrap().filter_map(|e| e.ok()).all(|e| ["a", ".git", ".gitignore", "out"].contains(&e.file_name().to_str().unwrap_or(""))));
    // The disk clean that follows in the same tick leaves its items alone: idle time starts now.
    let cleaned = d.disk_clean(true, false, false, false).await.unwrap();
    assert!(cleaned["items"].as_array().unwrap().is_empty(), "{cleaned}");
    assert!(check.join("out/x").exists());
    // Control: once it has been idle past the policy, the same clean removes the item.
    d.lock().state.runs.get_mut(&adopted[0]).unwrap().stopped_at = Some(crate::disk::now_secs() - 7200);
    d.disk_clean(true, false, false, false).await.unwrap();
    assert!(!check.join("out").exists());
    assert!(!d.lock().state.runs.values().any(|r| r.spec.worktree == other));
    // Idempotent.
    assert!(d.adopt_declared(&cfgs).is_empty());
    drop(sb);
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_user_applies_a_plan_and_only_the_current_fresh_one() {
    let f = fixture(&[], "");
    let now = crate::disk::now_secs();
    let plan = autoremove::Plan { id: "a1b2c3".into(), created: now, entries: vec![] };
    autoremove::save_plan(&f.d.db, Some(&plan)).unwrap();
    // An agent (MCP) can never apply, and the refusal leaves the plan in place.
    let e = crate::api::handle(&f.d, &json!({ "cmd": "autoremove.apply", "id": "a1b2c3", "actor": "mcp" })).await.unwrap_err();
    assert!(format!("{e:#}").contains("agents can only make a plan"), "{e:#}");
    assert!(autoremove::load_plan(&f.d.db).unwrap().is_some());
    // A wrong id is refused without consuming the plan.
    let e = f.d.autoremove_apply("ffffff").await.unwrap_err();
    assert!(format!("{e:#}").contains("is not the current plan"), "{e:#}");
    assert!(autoremove::load_plan(&f.d.db).unwrap().is_some());
    // The right id consumes it, and the completed result remains available.
    let out = f.d.autoremove_apply("a1b2c3").await.unwrap();
    assert_eq!(out["removed"], 0);
    assert_eq!(f.d.autoremove_status(None).unwrap()["state"], "completed");
    assert_eq!(f.d.autoremove_status(Some("a1b2c3")).unwrap()["total"], 0);
    assert!(autoremove::load_plan(&f.d.db).unwrap().is_none());
    assert!(format!("{:#}", f.d.autoremove_apply("a1b2c3").await.unwrap_err()).contains("already accepted"));
    // A plan older than a day is refused and dropped.
    let old = autoremove::Plan { id: "0ld000".into(), created: now - crate::settings::removal_plan_keep_secs() - 60, entries: vec![] };
    autoremove::save_plan(&f.d.db, Some(&old)).unwrap();
    assert!(format!("{:#}", f.d.autoremove_apply("0ld000").await.unwrap_err()).contains("expired"));
    assert!(autoremove::load_plan(&f.d.db).unwrap().is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn app_update_commands_refuse_agents_and_explain_what_is_missing() {
    let (_sb, d, _k, _port, _wt) = web_fixture();
    let st = crate::api::handle(&d, &json!({ "cmd": "app.status", "actor": "app" })).await.unwrap();
    for key in ["bundled", "installed", "ready", "auto_restart", "failed"] {
        assert!(st.get(key).is_some(), "app.status has {key}: {st}");
    }
    assert_eq!(st["auto_restart"], true, "on by default");
    for cmd in ["app.restart", "update.check"] {
        let e = crate::api::handle(&d, &json!({ "cmd": cmd, "actor": "mcp" })).await.unwrap_err().to_string();
        assert!(e.contains("agents cannot"), "{cmd}: {e}");
    }
    // The test binary has no bundled app and is not a Homebrew install.
    let e = crate::api::handle(&d, &json!({ "cmd": "app.restart", "actor": "app" })).await.unwrap_err().to_string();
    assert!(e.contains("no newer Setu.app"), "{e}");
    let e = crate::api::handle(&d, &json!({ "cmd": "update.check", "actor": "app" })).await.unwrap_err().to_string();
    assert!(e.contains("not installed with Homebrew"), "{e}");
}

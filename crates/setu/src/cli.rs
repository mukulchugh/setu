//! `setu <command>`. Everything except `daemon` and `logs` talks to the daemon socket.

use crate::api;
use crate::paths;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;

const USAGE: &str = "\
setu: run every worktree's app and workers at its own local URL

  setu                            first run: set everything up; afterwards: setu ls
  setu setup [--dry-run] [--yes] [--undo]
                                     one-time setup: login PATH, start at login, custom domains, Setu.app
  setu doctor [--json]            check every layer and print the exact fix
  setu daemon                     run the daemon in the foreground
  setu project inspect <checkout>  preview versioned setu.project.toml; executes nothing
  setu project import <checkout> --trust [--overrides <local.toml>] [--replace]
                                     import a reviewed snapshot into local project config
  setu url [run] [--direct]       print the routed URL or direct loopback web port
  setu up [path]                  start the run for a worktree (default: current dir)
  setu down [run]                 stop a run (default: the current worktree's)
  setu ls [--json]                list runs with URL, status and RAM
  setu logs [run] [proc] [-f]     show or follow logs
  setu pin|unpin [run]            keep a run up, or let idle stop it again
  setu disk [--deps] [--worktrees] [--outside <dir>] [--json]
                                     what each worktree's declared items really cost; --worktrees adds each worktree's own files
  setu heavy -- <command...>      run a memory-heavy job (type check, test gate, install, build) in a
                                  machine-wide slot: at most [heavy] slots at once; a second job waits
                                  for normal memory pressure. `setu heavy` alone shows the slots in use
  setu mem [--all] [--json]       memory per agent session (with what it started), worktree and app
  setu top [--json]               CPU, memory, disk and energy per worktree over the last few seconds
  setu maintain [--json]          run git maintenance on every managed repo now, one at a time
  setu usage [--since 24h] [--json]
                                     CPU time, disk written and energy per worktree, from the ledger
  setu disk clean [--apply] [--include-unmanaged] [--now [--deps]]
                                     delete regenerable items of stopped runs past policy
  setu disk prune <store> [--apply]
                                     remove a shared store's versions no worktree's lockfile uses
                                     and nothing wrote in 7 days (preview without --apply)
  setu env ls <scope> [target]    scope: global | project <name> | profile <project>/<name> | worktree <run>
  setu env use <run> <profile>    run a worktree with a project's named profile (`none` to stop)
  setu env effective [run]        every var a run gets, and which layer it comes from
  setu env set <scope> [target] NAME=value [--secret|--plain]
  setu env set <scope> [target] NAME --secret      type the value hidden
  setu env unset <scope> [target] NAME
  setu env import <scope> [target] <file> [--preview] [--overwrite]
  setu env reveal <scope> [target] NAME          prints one value (audited)
  setu new <project> <branch> [--from <base>] [--start]
                                     create a worktree (fetch, link/copy files, setup steps)
  setu adopt <path>               register an existing worktree (changes nothing in it)
  setu path <project> [run|branch]   print a worktree's path (for the shell's `setu cd`)
  setu import-v1 [--apply]           adopt the old Setu's projects, worktrees and ports (dry run by default)
  setu rm <run> [--force]         stop, check guards, archive ignored data, remove (branch kept)
  setu retry-setup <run>          re-run the setup steps of a new worktree whose setup failed
  setu forget <run>               unregister a stopped run and release its lease; its files are not touched
  setu restore <run>              bring a removed worktree back, with its archived files
                                  (custom URLs from `setu alias` are not restored)
  setu alias <run> <host>         add a custom URL to any run, e.g. `setu alias my-feature demo.example.test`
  setu alias rm <run> <host>      remove a custom URL
  setu alias ls [run] [--json]    list a run's extra URLs (config and custom), or all runs'
                                  <run> is project/run, a run name, or `.` for this worktree. {url} in
                                  env stays the main URL: an app that checks allowed origins may need
                                  the alias added there. Names outside a project domain, localhost or a
                                  resolver are accepted with a warning that nothing resolves them yet.
  setu claim <run> [--as name] [--pid N]
                                     mark a worktree as being edited by you (default pid: the parent shell)
  setu release <run> [--as name]  drop a claim (without --as: whatever claim is there)
  setu claims                     who holds which worktree
  setu autoremove [--dry-run]     evaluate a bounded auto-removal batch (needs [auto_remove] enabled)
  setu autoremove --plan          list every worktree that is safe to remove now and save it as a plan (removes nothing)
  setu autoremove --apply <id>    remove exactly that plan's worktrees, re-checking each first (works with auto-removal off)
  setu autoremove --show          print the stored plan
  setu autoremove --status [id]   show live progress or the saved result of an apply
  setu autoremove --cancel <id>   stop an apply at the next safe boundary
  setu history [run] [--kind env|worktree|disk|autoremove] [--limit N] [--json]
                                     recent audit events, newest first (names only, never values)
  setu start [run] <proc> [--as name]
                                     start one proc of a run that is up (for `autostart = false` procs)
  setu stop [run] <proc> [--as name]
                                     stop one proc and leave the run up (the web proc: use `setu down`)
  setu restart [run]              stop a run and start it again (also takes over a running external one)
  setu migrate [plan|run --yes|rollback]
                                     move from the old JS Setu (v1): plan is read-only, run needs --yes
  setu recipes [ls|show <name>]   the recipes a project config names (`recipes = [...]`) for its sidecars and env
                                  (shipped ones, and yours in the config dir's recipes/)
  setu app [install|path|uninstall]   put the Setu.app that came with setu into ~/Applications
                                  (never opens it; refuses while it is running)
  setu mcp                        MCP server over stdio for AI agents (no secrets, no reveal)
";

pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("setu: {e}");
            return 1;
        }
    };
    match rt.block_on(dispatch(args)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("setu: {e:#}");
            1
        }
    }
}

fn cwd() -> Result<String> {
    Ok(std::env::current_dir()?.canonicalize()?.display().to_string())
}

/// A run argument, or the worktree we are standing in.
fn target(arg: Option<&String>) -> Result<Value> {
    Ok(match arg {
        Some(run) => json!({ "run": run }),
        None => json!({ "path": cwd()? }),
    })
}

/// A run argument where `.` means the worktree we are standing in.
fn run_arg(arg: &str) -> Result<Value> {
    Ok(if arg == "." { json!({ "path": cwd()? }) } else { json!({ "run": arg }) })
}

/// Remove `--as <name>` from the args.
fn extract_as(args: &[String]) -> Result<(Vec<String>, Option<String>)> {
    extract_opt(args, "--as")
}

/// Remove `<flag> <value>` from the args and return the value.
fn extract_opt(args: &[String], flag: &str) -> Result<(Vec<String>, Option<String>)> {
    let mut rest = Vec::new();
    let mut val = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == flag {
            val = Some(it.next().ok_or_else(|| anyhow!("{flag} needs a value"))?.clone());
        } else {
            rest.push(a.clone());
        }
    }
    Ok((rest, val))
}

/// Holder name when `--as` is absent: `$SETU_HOLDER`, else "cli".
fn default_holder() -> String {
    std::env::var("SETU_HOLDER").map(|h| crate::claims::sanitize_holder(&h)).unwrap_or_else(|_| "cli".into())
}

fn with_cmd(cmd: &str, mut v: Value) -> Value {
    v["cmd"] = json!(cmd);
    v
}

/// "will be removed in 5h (merged, idle 2d)" from the candidate's `removes_after`.
fn removal_note(removes_after: u64, now: u64, reason: &str) -> String {
    let left = removes_after.saturating_sub(now);
    let when = match left {
        0 => "at the next hourly check".to_string(),
        s if s >= 3600 => format!("in {}h", s.div_ceil(3600)),
        s => format!("in {}m", s.div_ceil(60)),
    };
    format!("will be removed {when} ({reason})")
}

async fn dispatch(args: Vec<String>) -> Result<()> {
    let first = args.first().map(String::as_str);
    if needs_daemon(&args) {
        // Output of the command itself stays on stdout (`ls --json` must stay parseable); setup chatter goes to stderr.
        ensure_ready(&mut |l| eprintln!("{l}")).await?;
    }
    match first {
        None => bare().await,
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some("daemon") => match crate::daemon::run().await? {
            0 => Ok(()),
            // Not an error: the binary on disk changed, so exit non-zero and let launchd start the new one.
            code => std::process::exit(code),
        },
        Some("mcp") => crate::mcp::run().await,
        Some("app") if !cfg!(target_os = "macos") => bail!("Setu Desktop is currently macOS-only; use `setu ls`, `setu up`, `setu down`, `setu logs` and `setu url --direct` for the supported cloud CLI workflow"),
        Some("app") => crate::app::main(&args[1..]),
        Some("recipes") => crate::recipes::main(&args[1..]),
        Some("project") => crate::project::main(&args[1..]),
        Some("url") => crate::cloud::url(&args[1..]).await,
        Some("heavy") => crate::heavy::main(&args[1..]),
        Some("mem") => crate::heavy::mem_main(&args[1..]),
        Some("x") => bail!("`setu x` helpers are gone: a proc's run command now comes from a recipe; see `setu recipes ls`, and `setu doctor` for what to put in your config"),
        Some("migrate") if !cfg!(target_os = "macos") => bail!("legacy launchd migration is macOS-only; on this platform inspect and import versioned repos with `setu project`; no migration was performed"),
        Some("migrate") => crate::migrate::main(&args[1..]),
        Some("up") => {
            let path = match args.get(1) {
                Some(p) => std::path::Path::new(p).canonicalize()?.display().to_string(),
                None => cwd()?,
            };
            let run = api::call(json!({ "cmd": "up", "path": path })).await?;
            println!("{} starting at {}", run["run"].as_str().unwrap_or("?"), run["url"].as_str().unwrap_or("?"));
            println!("  `setu ls` shows when it is up; `setu logs -f` follows its output");
            Ok(())
        }
        Some("down") => {
            let (rest, holder) = extract_as(&args[1..])?;
            let mut req = target(rest.first())?;
            if let Some(h) = holder {
                req["holder"] = json!(h);
            }
            let run = api::call(with_cmd("down", req)).await?;
            println!("{} stopped", run["run"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some(c @ ("start" | "stop")) => {
            let (rest, holder) = extract_as(&args[1..])?;
            // One name is the proc (the run is the worktree we stand in); two are run then proc.
            let (run, proc) = match rest.as_slice() {
                [p] => (None, p),
                [r, p] => (Some(r), p),
                _ => bail!("usage: setu {c} [run] <proc>"),
            };
            let mut req = target(run)?;
            req["proc"] = json!(proc);
            if let Some(h) = holder {
                req["holder"] = json!(h);
            }
            let out = api::call(with_cmd(if c == "start" { "proc.start" } else { "proc.stop" }, req)).await?;
            println!("{proc} {} in {}", if c == "start" { "started" } else { "stopped" }, out["run"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some("restart") => {
            let (rest, holder) = extract_as(&args[1..])?;
            let mut req = target(rest.first())?;
            if let Some(h) = holder {
                req["holder"] = json!(h);
            }
            let run = api::call(with_cmd("restart", req)).await?;
            println!("{} restarted ({}) at {}", run["run"].as_str().unwrap_or("?"), run["status"].as_str().unwrap_or("?"), run["url"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some(c @ ("pin" | "unpin")) => {
            let run = api::call(with_cmd(c, target(args.get(1))?)).await?;
            println!("{} {}", run["run"].as_str().unwrap_or("?"), if c == "pin" { "pinned: idle stop is off" } else { "unpinned" });
            Ok(())
        }
        Some("ls") => ls_cmd(&args).await,
        Some("alias") => alias_cmd(&args[1..]).await,
        Some("new") => {
            let (rest, from) = extract_opt(&args[1..], "--from")?;
            let start = rest.iter().any(|a| a == "--start");
            let pos: Vec<&String> = rest.iter().filter(|a| *a != "--start").collect();
            let (project, branch) = match pos.as_slice() {
                [p, b] => (p.to_string(), b.to_string()),
                _ => bail!("usage: setu new <project> <branch> [--from <base>] [--start]"),
            };
            let mut req = json!({ "project": project, "branch": branch, "start": start });
            if let Some(f) = from {
                req["base"] = json!(f);
            }
            let out = api::call(with_cmd("worktree.new", req)).await?;
            let n = &out["worktree_new"];
            println!("{} created at {} (branch {} from {})", out["run"].as_str().unwrap_or("?"), n["path"].as_str().unwrap_or("?"), n["branch"].as_str().unwrap_or("?"), n["base"].as_str().unwrap_or("?"));
            for w in n["warnings"].as_array().cloned().unwrap_or_default() {
                println!("  note: {}", w.as_str().unwrap_or(""));
            }
            for st in n["setup"].as_array().cloned().unwrap_or_default() {
                println!("  setup {}: {}", st["name"].as_str().unwrap_or("?"), if st["ok"].as_bool() == Some(true) { "ok" } else { "failed" });
            }
            println!("  {}", if start { "starting; `setu ls` shows when it is up" } else { "start it with `setu up` in that directory" });
            Ok(())
        }
        Some("history") => {
            let (mut run, mut kind, mut limit, mut json_out) = (None, None, None, false);
            let mut it = args.iter().skip(1);
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--kind" => kind = Some(it.next().ok_or_else(|| anyhow!("--kind needs a value"))?.clone()),
                    "--limit" => limit = Some(it.next().and_then(|n| n.parse::<u64>().ok()).ok_or_else(|| anyhow!("--limit needs a number"))?),
                    "--json" => json_out = true,
                    f if f.starts_with("--") => bail!("unknown flag {f}; usage: setu history [run] [--kind K] [--limit N] [--json]"),
                    r => run = Some(r.to_string()),
                }
            }
            let out = api::call(json!({ "cmd": "events.list", "run": run, "kind": kind, "limit": limit })).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            }
            let list = out.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no events");
            }
            for e in &list {
                let detail = e["detail"].as_object().filter(|o| !o.is_empty()).map(|_| e["detail"].to_string()).unwrap_or_default();
                println!(
                    "{} {:<10} {:<8} {:<20} {:<34} {} {}",
                    crate::env::rfc3339(e["ts"].as_i64().unwrap_or(0)),
                    e["kind"].as_str().unwrap_or("?"),
                    e["actor"].as_str().unwrap_or("-"),
                    e["op"].as_str().unwrap_or("?"),
                    e["run"].as_str().unwrap_or("-"),
                    e["name"].as_str().unwrap_or(""),
                    detail
                );
            }
            Ok(())
        }
        Some("autoremove") if args.iter().any(|a| a == "--show") => {
            let plan = api::call(json!({ "cmd": "autoremove.plan.show" })).await?;
            if plan.is_null() {
                println!("no stored plan; make one with `setu autoremove --plan`");
                return Ok(());
            }
            let expires = plan["expires"].as_u64().unwrap_or_else(|| plan["created"].as_u64().unwrap_or(0) + 86_400);
            let left = expires.saturating_sub(crate::disk::now_secs());
            for e in plan["entries"].as_array().cloned().unwrap_or_default() {
                println!("  {:<44} {}", e["run"].as_str().unwrap_or("?"), e["reason"].as_str().unwrap_or(""));
            }
            println!("plan {}: {} worktree(s); apply within {} with `setu autoremove --apply {}`", plan["id"].as_str().unwrap_or("?"), plan["entries"].as_array().map_or(0, Vec::len), crate::disk::human_secs(left), plan["id"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some("autoremove") if args.iter().any(|a| a == "--plan") => {
            use crate::disk::human_secs;
            let out = api::call(json!({ "cmd": "autoremove.plan" })).await?;
            let entries = out["entries"].as_array().cloned().unwrap_or_default();
            let kept = out["decisions"].as_array().cloned().unwrap_or_default();
            let kept: Vec<&Value> = kept.iter().filter(|d| d["action"] == "kept").collect();
            if !kept.is_empty() {
                println!("kept ({}):", kept.len());
                for d in &kept {
                    println!("  {:<44} {}", d["run"].as_str().unwrap_or("?"), d["reason"].as_str().unwrap_or(""));
                }
            }
            let unmanaged = out["unmanaged"].as_array().cloned().unwrap_or_default();
            if !unmanaged.is_empty() {
                println!("not managed by Setu, never removed by it ({}); `setu adopt <path>` to manage one:", unmanaged.len());
                for u in &unmanaged {
                    println!("  {}", u["path"].as_str().unwrap_or("?"));
                }
            }
            if entries.is_empty() {
                println!("nothing is safe to remove now; no plan saved");
                return Ok(());
            }
            println!("would remove ({}):", entries.len());
            for e in &entries {
                println!("  {:<44} {}", e["run"].as_str().unwrap_or("?"), e["reason"].as_str().unwrap_or(""));
            }
            let merged = entries.iter().filter(|e| e["reason"].as_str().is_some_and(|r| r.starts_with("merged"))).count();
            if merged < entries.len() {
                println!(
                    "{merged} proven merged; {} only idle past idle_after and not proven merged (clean and fully pushed, but one may still have an open pull request)",
                    entries.len() - merged
                );
            }
            println!("To keep one, `setu pin <run>` and make the plan again.");
            let id = out["id"].as_str().unwrap_or("?");
            let left = out["expires"].as_u64().unwrap_or(0).saturating_sub(crate::disk::now_secs());
            let what = if entries.len() == 1 { "this worktree".to_string() } else { format!("these {} worktrees", entries.len()) };
            println!("plan {id}: to remove {what}, run `setu autoremove --apply {id}` within {}.", human_secs(left));
            println!("Each is re-checked first; one that changed or was used since is kept. Branches are kept and ignored files archived (`setu restore <run>`).");
            Ok(())
        }
        Some("autoremove") if args.iter().any(|a| a == "--status") => {
            let pos = args.iter().position(|a| a == "--status").ok_or_else(|| anyhow!("missing --status"))?;
            let id = args.get(pos + 1).filter(|a| !a.starts_with('-'));
            let out = api::call(json!({ "cmd": "autoremove.status", "id": id })).await?;
            if args.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if out.is_null() {
                println!("no recorded apply for {}", id.map_or("the latest plan", String::as_str));
            } else {
                print_apply_result(&out);
            }
            Ok(())
        }
        Some("autoremove") if args.iter().any(|a| a == "--cancel") => {
            let pos = args.iter().position(|a| a == "--cancel").ok_or_else(|| anyhow!("missing --cancel"))?;
            let id = args.get(pos + 1).filter(|a| !a.starts_with('-')).ok_or_else(|| anyhow!("usage: setu autoremove --cancel <id>"))?;
            api::call(json!({ "cmd": "autoremove.cancel", "id": id })).await?;
            println!("plan {id}: cancellation requested; a removal already in progress can finish");
            Ok(())
        }
        Some("autoremove") if args.iter().any(|a| a == "--apply") => {
            let pos = args.iter().position(|a| a == "--apply").unwrap_or(0);
            let id = args.get(pos + 1).filter(|a| !a.starts_with('-')).ok_or_else(|| anyhow!("usage: setu autoremove --apply <id>  (the id `setu autoremove --plan` printed)"))?;
            eprintln!("requesting apply for plan {id}; Ctrl-C detaches. Check `setu autoremove --status {id}` or cancel with `--cancel {id}`.");
            let apply = api::call(json!({ "cmd": "autoremove.apply", "id": id }));
            tokio::pin!(apply);
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            let mut shown = None;
            let out = loop {
                tokio::select! {
                    result = &mut apply => break result?,
                    _ = tick.tick() => {
                        let poll = api::call(json!({ "cmd": "autoremove.status", "id": id }));
                        if let Ok(Ok(status)) = tokio::time::timeout(std::time::Duration::from_secs(1), poll).await {
                            if let Some(entries) = status["decisions"].as_array() {
                                if shown != Some(entries.len()) && status["state"] == "running" {
                                    let start = shown.unwrap_or(0);
                                    if shown.is_none() { eprintln!("plan {id}: {} worktrees to re-check", status["total"]); }
                                    for (i, entry) in entries.iter().enumerate().skip(start) {
                                        eprintln!("plan {id}: {}/{} {} {}", i + 1, status["total"],
                                            entry["run"].as_str().unwrap_or("?"), entry["action"].as_str().unwrap_or("?"));
                                    }
                                    shown = Some(entries.len());
                                }
                            }
                        }
                    }
                }
            };
            print_apply_result(&out);
            Ok(())
        }
        Some("autoremove") => {
            let dry = args.iter().any(|a| a == "--dry-run");
            let out = api::call(json!({ "cmd": "autoremove", "dry_run": dry })).await?;
            let list = out["decisions"].as_array().cloned().unwrap_or_default();
            if dry {
                println!("dry run: nothing was removed or recorded");
            }
            if list.is_empty() {
                println!("no new decisions in this batch");
            }
            for d in &list {
                println!("{:<44} {:<16} {}", d["run"].as_str().unwrap_or("?"), d["action"].as_str().unwrap_or("?"), d["reason"].as_str().unwrap_or(""));
            }
            println!("removed today: {} of {}; archives pruned: {}", out["removed_today"], out["daily_cap"], out["pruned_archives"]);
            if let Some(scan) = out.get("scan") {
                println!("scan: {} visited; {} left in this pass", scan["scanned"], scan["remaining"]);
                if scan["capped"].as_bool() == Some(true) {
                    println!("daily cap reached; eligibility checks resume on the next local day");
                } else if scan["interrupted"].as_bool() == Some(true) {
                    println!("evaluation budget exhausted; unfinished work was kept for a later pass");
                }
            }
            Ok(())
        }
        Some("adopt") => {
            let p = args.get(1).ok_or_else(|| anyhow!("usage: setu adopt <path>"))?;
            let path = std::path::Path::new(p).canonicalize()?.display().to_string();
            let out = api::call(json!({ "cmd": "worktree.adopt", "path": path })).await?;
            println!("{} registered ({}); nothing in the worktree was changed", out["run"].as_str().unwrap_or("?"), out["worktree"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some("path") => {
            let project = args.get(1).ok_or_else(|| anyhow!("usage: setu path <project> [run|branch]"))?;
            println!("{}", crate::cutover::path_for(project, args.get(2).map(String::as_str))?.display());
            Ok(())
        }
        Some("import-v1") => import_v1(&args[1..]).await,
        Some("rm") => {
            let force = args.iter().any(|a| a == "--force");
            let run = args.iter().skip(1).find(|a| !a.starts_with("--")).ok_or_else(|| anyhow!("usage: setu rm <run> [--force]"))?;
            let out = api::call(json!({ "cmd": "worktree.rm", "run": run, "force": force })).await?;
            if out["already"].as_bool() == Some(true) {
                println!("{} was already removed", out["run"].as_str().unwrap_or("?"));
            } else {
                println!("{} removed; branch {} kept", out["run"].as_str().unwrap_or("?"), out["branch"].as_str().unwrap_or("(detached)"));
            }
            print_dropped_aliases(&out);
            if out["freeing_in_background"].as_bool() == Some(true) {
                println!("  its files are being deleted in the background; the space frees up over the next minute or two");
            }
            if let Some(a) = out["archive"].as_str() {
                println!("  {} ignored file(s) archived to {a}; `setu restore {}` brings them back", out["archived_files"].as_u64().unwrap_or(0), out["run"].as_str().unwrap_or(""));
            }
            Ok(())
        }
        Some("retry-setup") => {
            let run = args.get(1).ok_or_else(|| anyhow!("usage: setu retry-setup <run>"))?;
            let out = api::call(json!({ "cmd": "worktree.retry-setup", "run": run })).await?;
            println!("setup finished for {}; it can start now (`setu start {}`)", out["run"].as_str().unwrap_or("?"), out["run"].as_str().unwrap_or("?"));
            Ok(())
        }
        Some("forget") => {
            let run = args.get(1).ok_or_else(|| anyhow!("usage: setu forget <run>"))?;
            let out = api::call(json!({ "cmd": "worktree.forget", "run": run })).await?;
            println!("{} forgotten; its files at {} were not touched", out["run"].as_str().unwrap_or("?"), out["worktree"].as_str().unwrap_or("?"));
            print_dropped_aliases(&out);
            Ok(())
        }
        Some("restore") => {
            let run = args.get(1).ok_or_else(|| anyhow!("usage: setu restore <run>"))?;
            let out = api::call(json!({ "cmd": "worktree.restore", "run": run })).await?;
            let r = &out["restore"];
            println!("{} restored at {}", out["run"].as_str().unwrap_or("?"), r["path"].as_str().unwrap_or("?"));
            if let Some(a) = r["restored_from"].as_str() {
                println!("  archived files put back from {a}");
            }
            for w in r["warnings"].as_array().cloned().unwrap_or_default() {
                println!("  note: {}", w.as_str().unwrap_or(""));
            }
            println!("  custom URLs added with `setu alias` are not restored; add them again if you still need them");
            println!("  dependencies are not reinstalled; run the project's install, then `setu up`");
            Ok(())
        }
        Some("claim") => {
            let (rest, holder) = extract_as(&args[1..])?;
            let (rest, pid) = extract_opt(&rest, "--pid")?;
            let run = rest.first().ok_or_else(|| anyhow!("usage: setu claim <run> [--as name] [--pid N]"))?;
            let holder = holder.unwrap_or_else(default_holder);
            // The CLI exits at once, so default to the shell that ran it.
            let pid: i64 = match pid {
                Some(p) => p.parse().map_err(|_| anyhow!("--pid needs a number"))?,
                // SAFETY: getppid has no preconditions.
                None => unsafe { libc::getppid() as i64 },
            };
            let out = api::call(json!({ "cmd": "claim", "run": run, "holder": holder, "pid": pid })).await?;
            println!("{} {} by {holder} (pid {pid}); claims go stale after 2h without a refresh or when the pid exits", out["run"].as_str().unwrap_or("?"), out["result"].as_str().unwrap_or("claimed"));
            Ok(())
        }
        Some("release") => {
            let (rest, holder) = extract_as(&args[1..])?;
            let run = rest.first().ok_or_else(|| anyhow!("usage: setu release <run> [--as name]"))?;
            let mut req = json!({ "run": run });
            if let Some(h) = holder {
                req["holder"] = json!(h);
            }
            let out = api::call(with_cmd("release", req)).await?;
            match out["holder"].as_str() {
                Some(h) => println!("{} released (was held by {h})", out["run"].as_str().unwrap_or("?")),
                None => println!("{} had no claim", out["run"].as_str().unwrap_or("?")),
            }
            Ok(())
        }
        Some("claims") => {
            let out = api::call(json!({ "cmd": "claims" })).await?;
            let list = out.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no claims");
            }
            let now = crate::claims::now();
            for c in list {
                println!(
                    "{:<44} {:<24} pid {:<8} heartbeat {}s ago{}",
                    c["run"].as_str().unwrap_or("?"),
                    c["holder"].as_str().unwrap_or("?"),
                    c["pid"].as_i64().map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
                    now.saturating_sub(c["heartbeat"].as_u64().unwrap_or(now)),
                    if c["stale"].as_bool() == Some(true) { "  STALE (can be taken over)" } else { "" }
                );
            }
            Ok(())
        }
        Some("logs") => logs(&args[1..]).await,
        Some("disk") => disk(&args[1..]).await,
        Some("top") => top(&args[1..]).await,
        Some("maintain") => maintain(&args[1..]).await,
        Some("usage") => usage(&args[1..]).await,
        Some("setup") => setup_cmd(&args[1..]).await,
        Some("doctor") => doctor_cmd(&args[1..]).await,
        Some("--version" | "version") => {
            println!("setu {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("env") => env(&args[1..]).await,
        Some(other) => bail!("unknown command {other}\n\n{USAGE}"),
    }
}

async fn ls_cmd(args: &[String]) -> Result<()> {
    let runs = api::call(json!({ "cmd": "ls" })).await?;
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&runs)?);
        return Ok(());
    }
    let list = runs.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("no runs yet. In a worktree, run `setu up`.");
    }
    for r in list {
        let mb = r["ram_bytes"].as_u64().unwrap_or(0) / (1024 * 1024);
        let tags = format!("{}{}", if r["pinned"].as_bool() == Some(true) { " pinned" } else { "" }, r["profile"].as_str().map(|p| format!(" [{p}]")).unwrap_or_default());
        let url = format!("{}{}", r["url"].as_str().unwrap_or(""), match r["aliases"].as_array().map_or(0, Vec::len) {
            0 => String::new(),
            n => format!(" +{n}"),
        });
        println!(
            "{:<44} {:<9} {:>6} MB{}  {}{}",
            r["run"].as_str().unwrap_or("?"),
            r["status"].as_str().unwrap_or("?"),
            mb,
            tags,
            url,
            r["note"].as_str().map(|n| format!("  ({n})")).unwrap_or_default(),
        );
        for p in r["proc_states"].as_array().into_iter().flatten().filter(|p| p["state"] == "off") {
            println!("    {}: off (on-demand; `setu start {} {}`)", p["name"].as_str().unwrap_or("?"), r["run"].as_str().unwrap_or("<run>"), p["name"].as_str().unwrap_or("<proc>"));
        }
        for p in r["proc_states"].as_array().into_iter().flatten().filter(|p| p["state"] == "exited") {
            println!("    {}: exited; `setu logs {} {}`", p["name"].as_str().unwrap_or("?"), r["run"].as_str().unwrap_or("<run>"), p["name"].as_str().unwrap_or("<proc>"));
        }
        if let Some(h) = r["claim"]["holder"].as_str() {
            println!("    claimed by {h}{}", if r["claim"]["stale"].as_bool() == Some(true) { " (stale)" } else { "" });
        }
        if let (Some(after), Some(why)) = (r["removal"]["removes_after"].as_u64(), r["removal"]["reason"].as_str()) {
            println!("    {}; `setu pin {}` to keep", removal_note(after, crate::disk::now_secs(), why), r["run"].as_str().unwrap_or("<run>"));
        }
        if r["stale_env"].as_bool() == Some(true) {
            println!("    env changed since this run started; `setu down` then `setu up` to apply");
        }
    }
    Ok(())
}

async fn logs(args: &[String]) -> Result<()> {
    let follow = args.iter().any(|a| a == "-f");
    let rest: Vec<&String> = args.iter().filter(|a| *a != "-f").collect();
    if rest.len() > 2 { bail!("usage: setu logs [run] [proc] [-f]"); }
    let key = api::call(with_cmd("resolve", target(rest.first().copied())?)).await?;
    if !follow {
        let out = api::call(json!({ "cmd": "logs", "run": key, "proc": rest.get(1), "lines": 100 })).await?;
        println!("{}", out["text"].as_str().unwrap_or(""));
        return Ok(());
    }
    let mut cursor = Value::Null;
    // The daemon re-executes itself on upgrade and launchd restarts it; a follow rides that out
    // (keeping its cursor, so nothing is lost or repeated) instead of exiting the way `tail -F`
    // never did. Errors the daemon itself returns still end the follow.
    let mut down_since: Option<std::time::Instant> = None;
    loop {
        // Byte cursors preserve repeated lines and drain bursts without raw-file fallback.
        // Every response re-proves current and historical redaction in the daemon.
        let request = json!({ "cmd": "logs.follow", "run": key, "proc": rest.get(1), "cursor": cursor });
        let reply = tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            out = api::call(request) => out,
        };
        let out = match reply {
            Ok(out) => {
                down_since = None;
                out
            }
            Err(e) if daemon_unreachable(&e) && down_since.is_none_or(|t| t.elapsed() < FOLLOW_RECONNECT) => {
                if down_since.is_none() {
                    eprintln!("setu logs: the daemon is not answering ({e}); reconnecting");
                    down_since = Some(std::time::Instant::now());
                }
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => return Ok(()),
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        for event in out["events"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            eprintln!("setu logs: {event}");
        }
        print!("{}", out["text"].as_str().unwrap_or(""));
        if out["off"] == true { return Ok(()); }
        cursor = out["cursor"].clone();
        if out["more"] == true { continue; }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
        }
    }
}

/// How long `logs -f` keeps reconnecting to a daemon that stopped answering.
const FOLLOW_RECONNECT: std::time::Duration = std::time::Duration::from_secs(60);

/// The daemon is down or dropped the connection, as opposed to an error it returned.
fn daemon_unreachable(e: &anyhow::Error) -> bool {
    e.is::<api::DaemonDown>() || e.is::<std::io::Error>() || e.to_string() == "daemon closed the connection"
}

async fn env(args: &[String]) -> Result<()> {
    let action = args.first().map(String::as_str).ok_or_else(|| anyhow!("env needs ls, effective, use, set, unset, import or reveal"))?;
    let flag = |f: &str| args.iter().any(|a| a == f);
    let pos: Vec<&String> = args.iter().skip(1).filter(|a| !a.starts_with("--")).collect();
    if action == "use" {
        // `setu env use <run> <profile|none>`: the worktree layer's SETU_PROFILE selects the profile.
        let (run, profile) = match pos.as_slice() {
            [run, profile] => (run.to_string(), profile.to_string()),
            _ => bail!("usage: setu env use <run> <profile|none>"),
        };
        let mut req = json!({ "scope": "worktree", "target": run, "name": crate::env::PROFILE_VAR });
        if profile == "none" {
            api::call(with_cmd("env.unset", req)).await?;
            println!("{run} uses no env profile; applies the next time it starts");
            return Ok(());
        }
        // The daemon refuses a profile that has no values yet.
        req["value"] = json!(profile);
        req["secret"] = json!(false);
        api::call(with_cmd("env.set", req)).await?;
        println!("{run} now uses env profile {profile}; applies the next time it starts (`setu restart {run}`)");
        return Ok(());
    }
    if action == "effective" {
        let run = match pos.first() {
            Some(r) => r.to_string(),
            None => api::call(json!({ "cmd": "resolve", "path": cwd()? })).await?.as_str().unwrap_or_default().to_string(),
        };
        let out = api::call(json!({ "cmd": "env.effective", "run": run })).await?;
        println!("# env for {}", out["run"].as_str().unwrap_or(""));
        for v in out["vars"].as_array().cloned().unwrap_or_default() {
            let over = v["overrides"].as_array().filter(|a| !a.is_empty()).map(|a| {
                format!("  (overrides {})", a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
            });
            println!(
                "{:<36} {:<15} {}{}",
                v["name"].as_str().unwrap_or(""),
                v["source"].as_str().unwrap_or(""),
                preview(&v),
                over.unwrap_or_default()
            );
        }
        return Ok(());
    }
    // <scope> [target] ...: global takes no target.
    let scope = pos.first().map(|s| s.as_str()).ok_or_else(|| anyhow!("env {action} needs a scope: global, project <name> or worktree <run>"))?;
    let (target, rest): (Option<String>, Vec<&String>) = if scope == "global" {
        (None, pos[1..].to_vec())
    } else {
        (pos.get(1).map(|s| s.to_string()), pos.get(2..).map(|r| r.to_vec()).unwrap_or_default())
    };
    let mut req = json!({ "scope": scope });
    if let Some(t) = &target {
        req["target"] = json!(t);
    }
    match action {
        "ls" => {
            let out = api::call(with_cmd("env.list", req)).await?;
            for v in out["vars"].as_array().cloned().unwrap_or_default() {
                println!("{:<36} {}{}", v["name"].as_str().unwrap_or(""), preview(&v), if v["secret"].as_bool() == Some(true) { "  [secret]" } else { "" });
            }
            Ok(())
        }
        "set" => {
            let arg = rest.first().ok_or_else(|| anyhow!("env set needs NAME=value, or NAME --secret to type it hidden"))?;
            let (name, value) = match arg.split_once('=') {
                Some((n, v)) => (n.to_string(), v.to_string()),
                None => (arg.to_string(), read_hidden(&format!("value for {arg}: "))?),
            };
            req["name"] = json!(name);
            req["value"] = json!(value);
            if flag("--secret") {
                req["secret"] = json!(true);
            } else if flag("--plain") {
                req["secret"] = json!(false);
            }
            let out = api::call(with_cmd("env.set", req)).await?;
            println!(
                "set {name} in {scope}{} ({}); applies the next time each affected run starts",
                target.map(|t| format!(" {t}")).unwrap_or_default(),
                if out["secret"].as_bool() == Some(true) { "secret" } else { "plain" }
            );
            Ok(())
        }
        "unset" => {
            req["name"] = json!(rest.first().ok_or_else(|| anyhow!("env unset needs NAME"))?);
            let out = api::call(with_cmd("env.unset", req)).await?;
            println!("{}", if out["existed"].as_bool() == Some(true) { "unset" } else { "was not set" });
            Ok(())
        }
        "import" => {
            let file = rest.first().ok_or_else(|| anyhow!("env import <scope> [target] <file> [--preview] [--overwrite]"))?;
            req["path"] = json!(std::path::Path::new(file.as_str()).canonicalize()?.display().to_string());
            req["preview"] = json!(flag("--preview"));
            req["overwrite"] = json!(flag("--overwrite"));
            let out = api::call(with_cmd("env.import", req)).await?;
            let names = |k: &str| out[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            let verb = if flag("--preview") { "would import" } else { "imported" };
            println!("{verb}: {}", names("imported"));
            if !names("skipped").is_empty() {
                println!("skipped (already set; use --overwrite): {}", names("skipped"));
            }
            if !names("secrets").is_empty() {
                println!("stored as secrets: {}", names("secrets"));
            }
            if !names("problems").is_empty() {
                println!("problems: {}", names("problems"));
            }
            Ok(())
        }
        "reveal" => {
            req["name"] = json!(rest.first().ok_or_else(|| anyhow!("env reveal needs NAME"))?);
            let out = api::call(with_cmd("env.reveal", req)).await?;
            println!("{}", out["value"].as_str().unwrap_or(""));
            Ok(())
        }
        _ => bail!("env needs ls, effective, use, set, unset, import or reveal"),
    }
}

fn preview(v: &Value) -> String {
    match (v["secret"].as_bool(), v["preview"].as_str()) {
        (Some(true), Some(p)) => p.to_string(),
        (Some(true), None) => "••••••".into(),
        (_, Some(p)) => p.to_string(),
        _ => String::new(),
    }
}

/// Read a value from the terminal without echo (falls back to a plain stdin line).
fn read_hidden(prompt: &str) -> Result<String> {
    use std::io::{BufRead, Write};
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let tty = std::process::Command::new("stty").arg("-echo").stdin(std::fs::File::open("/dev/tty")?).status();
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty.is_ok() {
        let _ = std::process::Command::new("stty").arg("echo").stdin(std::fs::File::open("/dev/tty")?).status();
        eprintln!();
    }
    read?;
    let value = line.trim_end_matches(['\n', '\r']).to_string();
    if value.is_empty() {
        bail!("no value entered");
    }
    Ok(value)
}

fn print_apply_result(out: &Value) {
    let decisions = out["decisions"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for d in decisions {
        println!("{:<44} {:<14} {}", d["run"].as_str().unwrap_or("?"), d["action"].as_str().unwrap_or("?"), d["reason"].as_str().unwrap_or(""));
    }
    let removed = decisions.iter().filter(|d| d["action"] == "removed").count();
    println!("plan {}: {}, {}/{} checked, {removed} removed", out["plan"].as_str().unwrap_or("?"),
        out["state"].as_str().unwrap_or("finished"), decisions.len(), out["total"].as_u64().unwrap_or(decisions.len() as u64));
    for (key, label) in [("state_volume_free", "observed free-space change on the Setu state volume"), ("archive_bytes", "restore archive change")] {
        if let (Some(before), Some(after)) = (out["before"][key].as_u64(), out["after"][key].as_u64()) {
            let sign = if after < before { "-" } else { "+" };
            println!("{label}: {sign}{}", crate::disk::human_bytes(after.abs_diff(before)));
        }
    }
}

async fn disk(args: &[String]) -> Result<()> {
    use crate::disk::{human_bytes, human_secs};
    let flag = |f: &str| args.iter().any(|a| a == f);
    if args.first().map(String::as_str) == Some("prune") {
        let Some(store) = args.get(1).filter(|a| !a.starts_with("--")) else {
            bail!("usage: setu disk prune <store> [--apply]   (stores are listed by `setu disk`)");
        };
        let apply = flag("--apply");
        let out = api::call(json!({ "cmd": "disk.prune", "store": store, "apply": apply })).await?;
        let p = &out["plan"];
        let n = p["remove"].as_u64().unwrap_or(0);
        println!(
            "store {store} at {}: {} worktrees, {} bun.lock files read; {} versions in use, {} written in the last {} days (both kept)",
            p["path"].as_str().unwrap_or(""), p["worktrees"], p["lockfiles"], p["kept_in_use"], p["kept_recent"], p["min_age_days"]
        );
        if n == 0 {
            println!("nothing to prune");
            return Ok(());
        }
        let sample: Vec<&str> = p["sample"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        println!("{n} unused versions, {} ({} not shared with any worktree), e.g. {}", human_bytes(p["logical"].as_u64().unwrap_or(0)), human_bytes(p["private"].as_u64().unwrap_or(0)), sample.join(", "));
        if !apply {
            println!("Run `setu disk prune {store} --apply` to remove them. A later install downloads any of them again if needed.");
            return Ok(());
        }
        for k in out["kept"].as_array().cloned().unwrap_or_default() {
            println!("  kept  {}  ({})", k["path"].as_str().unwrap_or(""), k["reason"].as_str().unwrap_or(""));
        }
        if let Some(why) = out["stopped"].as_str() {
            println!("stopped early: {why}");
        }
        println!("removed {} of {n}; volume free space changed by {}", out["removed"], human_bytes(out["freed_bytes"].as_i64().unwrap_or(0).max(0) as u64));
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("clean") {
        let apply = flag("--apply");
        let out = api::call(json!({ "cmd": "disk.clean", "apply": apply, "include_unmanaged": flag("--include-unmanaged"), "purge": flag("--now"), "deps": flag("--deps") })).await?;
        for error in out["inventory_errors"].as_array().into_iter().flatten() {
            eprintln!("{}: Git inventory unavailable: {}", error["project"], error["error"]);
        }
        let items = out["items"].as_array().cloned().unwrap_or_default();
        let blocked = out["blocked"].as_array().cloned().unwrap_or_default();
        for item in &blocked {
            println!("  kept  {}  ({})", item["path"].as_str().unwrap_or(""), item["reason"].as_str().unwrap_or("active-use evidence is unavailable"));
        }
        if items.is_empty() {
            println!("{}", if blocked.is_empty() { "nothing to clean: no stopped run has items past their policy" } else { "nothing removed: the listed safety or policy checks kept these files" });
            return Ok(());
        }
        let mut est: u64 = 0;
        for i in &items {
            let size = i["size"]["private"].as_u64().unwrap_or(0);
            est += size;
            match (apply, i["error"].as_str()) {
                (true, Some(e)) => println!("  kept  {}  ({e})", i["path"].as_str().unwrap_or("")),
                (true, None) => println!("  freed {:>10}  {}", human_bytes(i["freed_bytes"].as_i64().unwrap_or(0).max(0) as u64), i["path"].as_str().unwrap_or("")),
                (false, _) => println!("  would free {:>10}  {}  ({})", human_bytes(size), i["path"].as_str().unwrap_or(""), i["reason"].as_str().unwrap_or("")),
            }
        }
        if apply {
            println!("volume free space changed by {}", human_bytes(out["freed_bytes"].as_i64().unwrap_or(0).max(0) as u64));
        } else {
            let flags: String = ["--include-unmanaged", "--now", "--deps"].into_iter()
                .filter(|option| flag(option)).map(|option| format!(" {option}")).collect();
            println!("about {} would be freed. Run `setu disk clean{flags} --apply` to do it.", human_bytes(est));
        }
        return Ok(());
    }
    let outside: Vec<PathBuf> = args.iter().enumerate().filter(|(_, arg)| *arg == "--outside")
        .map(|(i, _)| args.get(i + 1).filter(|p| !p.starts_with("--")).map(PathBuf::from)
            .ok_or_else(|| anyhow!("--outside needs a directory")))
        .collect::<Result<_>>()?;
    let mut out = api::call(json!({ "cmd": "disk.report", "deps": flag("--deps"), "worktrees": flag("--worktrees") })).await?;
    if !outside.is_empty() {
        out["outside"] = tokio::task::spawn_blocking(move || -> Result<Value> {
            let mut measured = Vec::new();
            for root in outside {
                let path = root.canonicalize().with_context(|| format!("resolving {}", root.display()))?;
                if !path.is_dir() { bail!("{} is not a directory", path.display()); }
                let size = crate::disk_measure::measure(&path);
                measured.push(json!({ "path": path, "size": size }));
            }
            Ok(json!(measured))
        }).await??;
    }
    if flag("--json") {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let now = crate::disk::now_secs();
    let mut total: u64 = 0;
    let mut reclaim: u64 = 0;
    let mut own: Option<(u64, usize)> = None;
    for w in out["worktrees"].as_array().cloned().unwrap_or_default() {
        let status = w["status"].as_str().unwrap_or("not run by setu");
        let stopped = w["stopped_at"].as_u64().map(|s| format!(", stopped {} ago", human_secs(now.saturating_sub(s)))).unwrap_or_default();
        println!("{}  [{status}{stopped}]", w["run"].as_str().unwrap_or("?"));
        if let Some(p) = w["rest"]["private"].as_u64() {
            println!("   {:<16} {:>22}  freed only by removing the worktree", "own files", human_bytes(p));
            let (sum, n) = own.unwrap_or((0, 0));
            own = Some((sum + p, n + 1));
        }
        let items = w["items"].as_array().cloned().unwrap_or_default();
        let all_paths: Vec<String> = items.iter().map(|i| i["path"].as_str().unwrap_or("").to_string()).collect();
        for i in items {
            let private = i["size"]["private"].as_u64();
            let logical = i["size"]["logical"].as_u64();
            let path = i["path"].as_str().unwrap_or("");
            // Count each byte once: an item inside another listed item is already in its parent's size.
            let nested = all_paths.iter().any(|p| p != path && path.starts_with(&format!("{p}/")));
            if !nested {
                total += private.unwrap_or(0);
                if i["eligible"].as_bool() == Some(true) {
                    reclaim += private.unwrap_or(0);
                }
            }
            let size = match (private, logical) {
                (Some(p), Some(l)) if l > p * 2 && l > 64 << 20 => format!("{} ({} shared)", human_bytes(p), human_bytes(l - p)),
                (Some(p), _) => human_bytes(p),
                _ => "not measured".into(),
            };
            println!(
                "   {:<16} {:>22}  {}  {}",
                i["item"].as_str().unwrap_or(""),
                size,
                if i["eligible"].as_bool() == Some(true) { "cleanable" } else { "kept" },
                i["path"].as_str().unwrap_or("")
            );
        }
    }
    for s in out["stores"].as_array().cloned().unwrap_or_default() {
        let warn = if s["low"].as_bool() == Some(true) { "  LOW: the next install will re-download everything" } else { "" };
        let own = s["private"].as_u64().map(|p| format!(" ({} not shared with worktrees)", human_bytes(p))).unwrap_or_default();
        println!("store {:<12} {:>10}{own}  {}{warn}", s["name"].as_str().unwrap_or(""), human_bytes(s["logical"].as_u64().unwrap_or(0)), s["path"].as_str().unwrap_or(""));
    }
    println!(
        "\nmeasured items: {} of their own data; cleanable now: {}; volume free: {}",
        human_bytes(total),
        human_bytes(reclaim),
        human_bytes(out["free_bytes"].as_u64().unwrap_or(0))
    );
    if let Some((sum, n)) = own {
        println!("worktrees' own files (outside declared items): {} across {n} worktrees", human_bytes(sum));
    }
    let coverage = &out["coverage"];
    if let Some(git) = coverage["git_worktrees"].as_u64() {
        println!("inventory: {git} Git worktrees, {} Setu registrations", coverage["registered"]);
        for (key, label) in [("unmanaged", "unregistered Git worktree"), ("missing", "missing registered path"), ("unlisted", "registered path absent from Git inventory")] {
            for entry in coverage[key].as_array().into_iter().flatten() {
                println!("  {label}: {}  {}", entry["run"].as_str().unwrap_or("?"), entry["path"].as_str().unwrap_or("?"));
            }
        }
        for error in coverage["errors"].as_array().into_iter().flatten() {
            eprintln!("  {}: Git inventory unavailable: {}", error["project"], error["error"]);
        }
    }
    if let Some(archive) = out["archives"]["path"].as_str() {
        println!("restore archives: {} of their own data at {archive}", human_bytes(out["archives"]["size"]["private"].as_u64().unwrap_or(0)));
    }
    for dir in out["outside"].as_array().into_iter().flatten() {
        println!("additional directory {}: {} of its own data, {} read errors",
            dir["path"].as_str().unwrap_or("?"), human_bytes(dir["size"]["private"].as_u64().unwrap_or(0)), dir["size"]["errors"]);
    }
    Ok(())
}

async fn setup_cmd(args: &[String]) -> Result<()> {
    if crate::cloud::enabled() { return crate::cloud::setup(args); }
    use crate::setup::{self, Layout, RealSys};
    let flag = |f: &str| args.iter().any(|a| a == f);
    if flag("--undo") {
        agent_guard()?;
        for line in setup::undo(&Layout::real(), &RealSys)? {
            println!("{line}");
        }
        println!("Setu.app is left in place; `setu app uninstall` removes it.");
        return Ok(());
    }
    let mut domains: Vec<String> = crate::config::load_all()?.into_iter().map(|c| c.domain).collect();
    domains.sort();
    domains.dedup();
    with_real_ctx(|ctx| -> Result<()> {
        ctx.domains = domains;
        let mut gcfg = (ctx.load_gcfg)()?;
        let steps = crate::onboard::plan(ctx, &gcfg);
        if steps.is_empty() {
            println!("everything is already set up. `setu doctor` checks it.");
            return Ok(());
        }
        println!("setu setup will:");
        for s in &steps {
            println!("  {} {}", if s.sudo { "[sudo]" } else { "      " }, s.description);
        }
        if flag("--dry-run") {
            return Ok(());
        }
        if !flag("--yes") {
            use std::io::{BufRead, Write};
            print!("continue? [y/N] ");
            std::io::stdout().flush()?;
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            if !matches!(line.trim(), "y" | "Y" | "yes") {
                println!("nothing changed");
                return Ok(());
            }
        }
        let system: Vec<_> = steps.iter().filter(|s| s.id != "app").cloned().collect();
        agent_guard()?;
        let record = setup::apply(&system, &mut gcfg, &ctx.binary, &ctx.layout, ctx.sys)?;
        println!("done. Recorded in {}. Undo with `setu setup --undo`.", setup::record_path().display());
        if let Some(p) = record.plist {
            println!("daemon starts at login from {p}");
        }
        if steps.iter().any(|s| s.id == "app") {
            match crate::onboard::install_app(ctx) {
                Ok(m) => println!("{m}"),
                Err(e) => println!("Setu.app not installed: {e:#}"),
            }
        }
        Ok(())
    })?
}

/// Build the real onboarding context (real HOME, config, `launchctl` and `sudo` from PATH).
fn with_real_ctx<R>(f: impl FnOnce(&mut crate::onboard::Ctx) -> R) -> Result<R> {
    use crate::setup::{Layout, RealSys};
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).ok_or_else(|| anyhow!("HOME is not set"))?;
    let sys = RealSys;
    let running = |p: &std::path::Path| crate::app::is_running(p);
    let up = api::daemon_up;
    let load = crate::globalcfg::GlobalConfig::load;
    let mut ctx = crate::onboard::Ctx {
        sys: &sys,
        layout: Layout::real(),
        home,
        bundled: crate::app::find_bundled(),
        running: &running,
        tty: unsafe { libc::isatty(0) } == 1,
        daemon_up: &up,
        wait_secs: 10,
        load_gcfg: &load,
        domains: crate::config::load_all().map(|c| c.into_iter().map(|c| c.domain).collect()).unwrap_or_default(),
        binary: crate::setup::stable_binary_path(),
    };
    Ok(f(&mut ctx))
}

/// Commands that talk to the daemon, so they start (or set up) one when none answers. Everything else
/// (`setup`, `doctor`, `daemon`, `mcp`, `migrate`, `recipes`, `path`, `app`, `logs`, `help`, an unknown
/// word, `import-v1` without `--apply`) never installs or starts anything.
fn needs_daemon(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("up" | "down" | "start" | "stop" | "restart" | "pin" | "unpin" | "ls" | "alias" | "new" | "history" | "autoremove" | "adopt" | "rm" | "retry-setup" | "forget" | "restore" | "claim" | "release" | "claims" | "disk" | "env" | "top" | "usage" | "maintain") => true,
        Some("import-v1") => args.iter().any(|a| a == "--apply"),
        _ => false,
    }
}

/// The LaunchAgent label is machine-wide, so a Setu with a custom root (`SETU_HOME`: tests,
/// sandboxes, a second install) must never install, reload or kickstart it: that would replace
/// the user's real service. `SETU_ALLOW_AGENT=1` opts in, for tests that shim `launchctl`.
fn agent_guard() -> Result<()> {
    if std::env::var_os("SETU_HOME").is_some() && std::env::var_os("SETU_ALLOW_AGENT").is_none() {
        bail!(
            "{}
SETU_HOME is set, so Setu will not install or start the login service (it is shared by the whole machine). Start this root's daemon with `setu daemon`.",
            api::DaemonDown
        );
    }
    Ok(())
}

/// Make sure a daemon answers before a command that needs one: first-run setup, or a kickstart.
async fn ensure_ready(say: &mut dyn FnMut(&str)) -> Result<()> {
    if api::daemon_up() {
        return Ok(());
    }
    if crate::cloud::enabled() { bail!("cloud daemon is not running; run `setu setup`, then `setu daemon` under your task supervisor or in another terminal (no login service is installed)"); }
    agent_guard()?;
    if with_real_ctx(|ctx| crate::onboard::ensure_daemon(ctx, say))?? == crate::onboard::Ensure::SetUp {
        doctor_summary(say).await;
    }
    Ok(())
}

/// A short doctor result: one line when all is well, the failing checks with their fixes otherwise.
async fn doctor_summary(say: &mut dyn FnMut(&str)) {
    match doctor_checks().await {
        Ok(checks) => {
            let bad: Vec<_> = checks.iter().filter(|c| !c.ok).collect();
            if bad.is_empty() {
                say(&format!("doctor: all {} checks ok", checks.len()));
            }
            for c in bad {
                say(&format!("doctor: {} FAILED: {}", c.name, c.detail));
                if let Some(fix) = &c.fix {
                    say(&format!("  fix: {fix}"));
                }
            }
        }
        Err(e) => say(&format!("doctor could not run: {e:#}")),
    }
}

/// Bare `setu`: first run sets everything up and says what to do next; afterwards it lists runs.
async fn bare() -> Result<()> {
    if crate::cloud::enabled() {
        if api::daemon_up() { return ls_cmd(&[]).await; }
        println!("Setu cloud CLI: run `setu setup`, review/import a project, and run `setu daemon` in a foreground task. See `setu help`.");
        return Ok(());
    }
    if with_real_ctx(|ctx| !crate::onboard::installed(&ctx.layout))? {
        agent_guard()?;
        let mut say = |l: &str| println!("{l}");
        say("Welcome to Setu. Setting it up now...");
        with_real_ctx(|ctx| crate::onboard::first_run(ctx, &mut say))??;
        doctor_summary(&mut say).await;
        let (v1, app) = with_real_ctx(|ctx| (crate::migrate::v1_detected(&ctx.home), ctx.home.join("Applications/Setu.app").exists()))?;
        print!("{}", crate::onboard::next_steps(&paths::projects_dir(), v1, app));
        return Ok(());
    }
    ensure_ready(&mut |l| eprintln!("{l}")).await?;
    ls_cmd(&[]).await?;
    println!("\nRun `setu help` for all commands.");
    Ok(())
}

async fn doctor_checks() -> Result<Vec<crate::doctor::Check>> {
    use crate::doctor::{self, DoctorInputs};
    use crate::globalcfg::GlobalConfig;
    use crate::setup::{RealSys, Sys, LABEL};
    let sys = RealSys;
    let gcfg = GlobalConfig::load()?;
    let daemon_ping = api::call(json!({ "cmd": "ping" }))
        .await
        .ok()
        .and_then(|v| v["version"].as_str().map(String::from));
    if crate::cloud::enabled() { return crate::cloud::doctor(daemon_ping, &gcfg); }
    let launch_agent_loaded = sys
        .run("launchctl", &["print", &format!("gui/{}/{LABEL}", sys.uid())])
        .map(|(code, _)| code == 0)
        .unwrap_or(false);
    let launch_agent_current = std::fs::read_to_string(crate::setup::Layout::real().plist).map(|t| crate::setup::plist_is_current(&t)).unwrap_or(true);
    let proxy_binding = crate::globalcfg::read_proxy_binding();
    let proxy_port = proxy_binding.as_ref().map(|b| b.port).or(gcfg.proxy_port).unwrap_or(crate::globalcfg::DEFAULT_PROXY_PORT);
    let proxy_listening = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], proxy_port)),
        std::time::Duration::from_millis(300),
    )
    .is_ok();
    Ok(doctor::run(
        DoctorInputs {
            daemon_ping,
            cli_version: env!("CARGO_PKG_VERSION").to_string(),
            launch_agent_loaded,
            launch_agent_current,
            gcfg,
            projects: crate::config::load_all()?,
            proxy_listening,
            proxy_binding,
            proxy_port,
            setu_app: std::env::var_os("HOME").and_then(|h| crate::app::doctor_status(crate::app::find_bundled().as_deref(), std::path::Path::new(&h), &crate::app::is_running)),
            settings_problems: crate::settings::current().problems.clone(),
            git_auto_maintenance: git_auto_maintenance_repos(),
        },
        &sys,
    ))
}

/// Managed repos whose effective `maintenance.auto` is not false, and whether their own config
/// sets it (Setu leaves those) or it is unset there (Setu has not taken them over yet).
fn git_auto_maintenance_repos() -> Vec<crate::doctor::AutoMaintenance> {
    let mut repos: Vec<std::path::PathBuf> = crate::config::load_all().unwrap_or_default().into_iter().map(|c| c.repo).collect();
    repos.sort();
    repos.dedup();
    let get = |r: &std::path::Path, scope: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").arg("-C").arg(r).arg("config").args(scope).args(["--get", "maintenance.auto"]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    repos
        .into_iter()
        .filter(|r| r.is_dir())
        .filter(|r| get(r, &[]).as_deref() != Some("false"))
        .map(|r| crate::doctor::AutoMaintenance { set_by_repo: get(&r, &["--local"]).is_some(), repo: r })
        .collect()
}

async fn doctor_cmd(args: &[String]) -> Result<()> {
    let checks = doctor_checks().await?;
    let failed = checks.iter().filter(|c| !c.ok).count();
    if args.iter().any(|a| a == "--json") {
        let v: Vec<Value> = checks.iter().map(|c| json!({ "name": c.name, "ok": c.ok, "detail": c.detail, "fix": c.fix })).collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        for c in &checks {
            println!("{} {:<34} {}", if c.ok { "ok  " } else { "FAIL" }, c.name, c.detail);
            if let (false, Some(fix)) = (c.ok, &c.fix) {
                println!("       fix: {fix}");
            }
        }
        println!("{}", if failed == 0 { "all good".to_string() } else { format!("{failed} check(s) failed") });
    }
    if failed > 0 {
        bail!("doctor found {failed} problem(s)");
    }
    Ok(())
}

/// `import-v1`: dry run unless `--apply`. Writes only project configs (new files), the ledger,
/// and, through the daemon, the run registrations and port leases.
async fn import_v1(args: &[String]) -> Result<()> {
    use crate::cutover::{self, Registered};
    let mut apply = false;
    for a in args {
        match a.as_str() {
            "--apply" => apply = true,
            other => bail!("unknown flag {other}; usage: setu import-v1 [--apply]"),
        }
    }
    let v1 = cutover::read_v1()?;
    // Ask the daemon what is already registered, if one is running (no waiting for one to start).
    let daemon_up = tokio::net::UnixStream::connect(paths::socket_path()).await.is_ok();
    let mut registered: Registered = Registered::new();
    if daemon_up {
        for r in api::call(json!({ "cmd": "ls" })).await?.as_array().cloned().unwrap_or_default() {
            if let Some(k) = r["run"].as_str() {
                registered.insert(k.to_string(), r["ports"]["web"].as_u64().map(|p| p as u16));
            }
        }
    }
    let plan = cutover::plan(&v1, &registered, &crate::ports::port_free)?;
    for n in &plan.notes {
        println!("note: {n}");
    }
    if !apply {
        println!("{}", cutover::table(&plan.rows));
        for c in &plan.configs {
            println!("would write {} ({})", c.path.display(), c.state.label());
        }
        println!("{}", cutover::summarize(&plan.rows));
        println!("dry run: nothing was changed. Re-run with --apply to do it.");
        return Ok(());
    }
    if !daemon_up {
        bail!("the daemon is not running; start it (`setu setup` or `setu daemon`) before `setu import-v1 --apply`");
    }
    cutover::ledger_append(json!({ "action": "import-v1-start", "rows": plan.rows.len() }))?;
    for c in &plan.configs {
        std::fs::create_dir_all(paths::projects_dir())?;
        // create_new: never overwrite a config that appeared since the plan.
        use std::io::Write;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&c.path) {
            Ok(mut f) => {
                f.write_all(c.text.as_bytes())?;
                cutover::ledger_append(json!({ "action": "config-generated", "project": c.project, "path": c.path, "state": c.state.label() }))?;
                println!("wrote {} ({})", c.path.display(), c.state.label());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let mut rows = plan.rows;
    let (mut failed, mut adopted) = (0, 0);
    for r in rows.iter_mut() {
        if r.skipped() || r.registered {
            continue;
        }
        match api::call(json!({ "cmd": "import.adopt", "project": r.project, "path": r.worktree, "port": r.seed() })).await {
            Ok(out) => {
                let port = out["port"].as_u64().map(|p| p as u16);
                r.port = match (out["port_kept"].as_bool(), port) {
                    (Some(true), Some(p)) => cutover::PortPlan::Kept(p),
                    (_, Some(p)) => cutover::PortPlan::Leased(p),
                    _ => cutover::PortPlan::None,
                };
                r.registered = true;
                adopted += 1;
                cutover::ledger_append(json!({ "action": "adopted", "project": r.project, "run": r.run, "path": r.worktree, "port": port, "port_kept": out["port_kept"], "url": out["url"] }))?;
            }
            Err(e) => {
                failed += 1;
                cutover::ledger_append(json!({ "action": "adopt-failed", "project": r.project, "run": r.run, "path": r.worktree, "error": format!("{e:#}") }))?;
                eprintln!("failed: {}/{}: {e:#}", r.project, r.run);
            }
        }
    }
    println!("{}", cutover::table(&rows));
    println!("{}", cutover::summarize(&rows));
    println!("adopted {adopted} worktree(s) in this run");
    cutover::ledger_append(json!({ "action": "import-v1-done", "failed": failed }))?;
    println!("ledger: {}", cutover::ledger_path().display());
    if failed > 0 {
        bail!("{failed} worktree(s) failed; fix them and re-run (done items are skipped)");
    }
    Ok(())
}

fn print_dropped_aliases(out: &Value) {
    let hosts: Vec<&str> = out["dropped_aliases"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if !hosts.is_empty() {
        println!("  custom URL(s) dropped: {} (`setu restore` does not bring them back)", hosts.join(", "));
    }
}

/// `setu alias <run> <host>`, `setu alias rm <run> <host>`, `setu alias ls [run] [--json]`.
async fn alias_cmd(args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: setu alias <run> <host> | setu alias rm <run> <host> | setu alias ls [run] [--json]   (<run> may be `.`)";
    let json_out = args.iter().any(|a| a == "--json");
    let pos: Vec<&String> = args.iter().filter(|a| *a != "--json").collect();
    match pos.as_slice() {
        [c, rest @ ..] if c.as_str() == "ls" && rest.len() <= 1 => {
            let req = match rest.first() {
                Some(r) => with_cmd("alias.ls", run_arg(r)?),
                None => json!({ "cmd": "alias.ls" }),
            };
            let out = api::call(req).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            }
            let list = out.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no custom URLs or aliases; add one with `setu alias <run> <host>`");
            }
            for a in &list {
                println!("{:<44} {:<8} {}", a["run"].as_str().unwrap_or("?"), a["source"].as_str().unwrap_or("?"), a["url"].as_str().unwrap_or("?"));
            }
            Ok(())
        }
        [c, run, host] if c.as_str() == "rm" => {
            let mut req = with_cmd("alias.rm", run_arg(run)?);
            req["host"] = json!(host);
            let out = api::call(req).await?;
            println!("{} no longer answers at {}", out["run"].as_str().unwrap_or("?"), out["host"].as_str().unwrap_or("?"));
            Ok(())
        }
        [run, host] if !matches!(run.as_str(), "rm" | "ls") => {
            let mut req = with_cmd("alias.add", run_arg(run)?);
            req["host"] = json!(host);
            let out = api::call(req).await?;
            let (r, u) = (out["run"].as_str().unwrap_or("?"), out["url"].as_str().unwrap_or("?"));
            if out["added"].as_bool() == Some(false) {
                println!("{r} already answers at {u}");
            } else {
                println!("{r} now also answers at {u}");
            }
            for w in out["warnings"].as_array().cloned().unwrap_or_default() {
                println!("  warning: {}", w.as_str().unwrap_or(""));
            }
            println!("  {{url}} in env stays the main URL; an app that checks allowed origins may need this host added");
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}

/// `setu maintain`: one git maintenance pass on every managed repo now.
async fn maintain(args: &[String]) -> Result<()> {
    if let Some(a) = args.iter().find(|a| *a != "--json") {
        bail!("unknown argument {a:?}; usage: setu maintain [--json]");
    }
    let out = api::call(json!({ "cmd": "git.maintain" })).await?;
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    for o in out["owned"].as_array().into_iter().flatten() {
        println!("took over maintenance of {} (set {})", o["repo"].as_str().unwrap_or(""), o["set"]);
    }
    let repos = out["repos"].as_array().cloned().unwrap_or_default();
    if repos.is_empty() {
        println!("no managed repo has git's automatic maintenance off, so git maintains them itself");
    }
    for r in repos {
        let repo = r["repo"].as_str().unwrap_or("");
        match r["error"].as_str() {
            Some(e) => println!("  failed  {repo}: {e}"),
            None => println!(
                "  {:>6.1}s  {repo}: loose objects {} -> {}, packs {} -> {}",
                r["seconds"].as_f64().unwrap_or(0.0),
                r["loose_before"], r["loose_after"], r["packs_before"], r["packs_after"]
            ),
        }
    }
    Ok(())
}

/// `setu top`: the usage ledger's last sample, per worktree.
async fn top(args: &[String]) -> Result<()> {
    use crate::disk::human_bytes;
    if let Some(a) = args.iter().find(|a| *a != "--json") {
        bail!("unknown argument {a:?}; usage: setu top [--json]");
    }
    let out = api::call(json!({ "cmd": "usage.live" })).await?;
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if out["sampled"].as_bool() != Some(true) {
        println!("no sample yet: the ledger samples every few seconds (setting usage.sample_every), or usage.enabled is off");
        return Ok(());
    }
    let line = |r: &Value| {
        format!(
            "{:>6.1}%  {:>9}  {:>9}/s  {:>6.2} W  {:>4}  {}",
            r["cpu_percent"].as_f64().unwrap_or(0.0),
            human_bytes(r["memory"].as_u64().unwrap_or(0)),
            human_bytes(r["disk_written_per_sec"].as_f64().unwrap_or(0.0) as u64),
            r["watts"].as_f64().unwrap_or(0.0),
            r["processes"].as_u64().unwrap_or(0),
            r["run"].as_str().filter(|s| !s.is_empty()).unwrap_or("(no worktree)")
        )
    };
    println!("{:>7}  {:>9}  {:>11}  {:>8}  {:>4}  worktree   (your processes, last {} ms)", "cpu", "memory", "written", "energy", "procs", out["interval_ms"]);
    for r in out["runs"].as_array().into_iter().flatten() {
        println!("{}", line(r));
    }
    if let Some(o) = out.get("other").filter(|o| !o.is_null()) {
        println!("{}", line(o));
    }
    println!("{}", line(&out["total"]).replace("(no worktree)", "total"));
    Ok(())
}

/// `setu usage`: stored totals per worktree over a window.
async fn usage(args: &[String]) -> Result<()> {
    use crate::disk::human_bytes;
    let mut since = 86_400u64;
    let mut json_out = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json_out = true,
            "--since" => {
                let v = it.next().ok_or_else(|| anyhow!("--since needs a duration, like 24h or 7d"))?;
                since = crate::config::parse_duration(v)?.as_secs();
            }
            other => bail!("unknown argument {other:?}; usage: setu usage [--since 24h] [--json]"),
        }
    }
    let out = api::call(json!({ "cmd": "usage.summary", "since_secs": since })).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let rows = out["runs"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        println!("nothing recorded in that window yet: the ledger stores five-minute totals once each window closes");
        return Ok(());
    }
    println!("{:>10}  {:>9}  {:>9}  {:>9}  worktree   (your processes)", "cpu", "written", "energy", "mem peak");
    for r in rows {
        let cpu = r["cpu_seconds"].as_f64().unwrap_or(0.0);
        println!(
            "{:>10}  {:>9}  {:>7.0} J  {:>9}  {}",
            if cpu >= 3600.0 { format!("{:.1} h", cpu / 3600.0) } else if cpu >= 60.0 { format!("{:.1} min", cpu / 60.0) } else { format!("{cpu:.1} s") },
            human_bytes(r["disk_written"].as_u64().unwrap_or(0)),
            r["energy_joules"].as_f64().unwrap_or(0.0),
            human_bytes(r["memory_peak"].as_u64().unwrap_or(0)),
            r["run"].as_str().filter(|s| !s.is_empty()).unwrap_or("(no worktree)")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn log_follow_reconnects_only_when_the_daemon_is_unreachable() {
        assert!(daemon_unreachable(&anyhow::Error::from(api::DaemonDown)));
        assert!(daemon_unreachable(&anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::BrokenPipe))));
        assert!(daemon_unreachable(&anyhow!("daemon closed the connection")));
        // An error the daemon returned (bad cursor, unknown run) ends the follow.
        assert!(!daemon_unreachable(&anyhow!("invalid log follow cursor")));
        assert!(!daemon_unreachable(&anyhow!("unknown run app/x")));
    }

    #[test]
    fn only_daemon_commands_set_up_or_start_the_daemon() {
        for c in ["ls", "up", "down", "start", "stop", "restart", "new", "adopt", "rm", "env", "disk", "claims", "history"] {
            assert!(needs_daemon(&args(&[c])), "{c}");
        }
        // the exceptions: never auto-setup
        for c in [&["setup", "--dry-run"][..], &["setup", "--undo"], &["setup"], &["doctor"], &["help"], &["--version"], &["daemon"], &["mcp"], &["migrate"], &["migrate", "run", "--yes"], &["import-v1"], &["import-v1", "--dry-run"], &["recipes"], &["path", "p"], &["app"], &["app", "path"], &["logs"], &["frobnicate"], &[]] {
            assert!(!needs_daemon(&args(c)), "{c:?}");
        }
        assert!(needs_daemon(&args(&["import-v1", "--apply"])), "applying needs the daemon");
    }
}


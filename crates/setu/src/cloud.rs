//! An explicit foreground CLI workflow, without Desktop, launchd or resolver installation.
//! Linux uses it by default; SETU_CLOUD=1 also selects it on macOS for qualification.
use crate::{api, globalcfg::{GlobalConfig, UpdateCfg}, paths};
use anyhow::{bail, Result};
use serde_json::json;

pub fn enabled() -> bool { cfg!(target_os = "linux") || std::env::var("SETU_CLOUD").as_deref() == Ok("1") }

pub fn setup(args: &[String]) -> Result<()> {
    if args.iter().any(|a| a == "--undo") {
        println!("Cloud setup installs no service or resolver. Stop the foreground daemon; local data stays in {}.", paths::state_dir().display());
        return Ok(());
    }
    if args.iter().any(|a| !matches!(a.as_str(), "--dry-run" | "--yes")) { bail!("usage: setu setup [--dry-run|--yes|--undo]"); }
    let file = crate::globalcfg::config_path();
    println!("cloud: local config {}; foreground daemon; inherited PATH; no GUI or DNS installation", file.display());
    if !args.iter().any(|a| a == "--dry-run") && !file.exists() {
        let cfg = GlobalConfig { proxy_port: Some(7777), stop_runs_on_exit: true, update: UpdateCfg { auto: false, ..Default::default() }, ..Default::default() };
        cfg.save()?;
    }
    println!("Start `setu daemon` in your task supervisor or a second terminal; stop it with SIGTERM when the task ends.");
    println!("Review `setu project inspect <checkout>` before `setu project import <checkout> --trust`.");
    Ok(())
}

pub async fn url(args: &[String]) -> Result<()> {
    let direct = args.iter().any(|a| a == "--direct");
    let args: Vec<_> = args.iter().filter(|a| a.as_str() != "--direct").collect();
    if args.len() > 1 { bail!("usage: setu url [run] [--direct]"); }
    let req = match args.first() {
        Some(k) => json!({"cmd":"resolve", "run": k}),
        None => json!({"cmd":"resolve", "path": std::env::current_dir()?.canonicalize()?}),
    };
    let key = api::call(req).await?;
    let list = api::call(json!({"cmd":"ls"})).await?;
    let row = list.as_array().and_then(|rows| rows.iter().find(|r| r["run"] == key)).ok_or_else(|| anyhow::anyhow!("run is no longer registered"))?;
    if direct {
        let port = row["ports"]["web"].as_u64().ok_or_else(|| anyhow::anyhow!("run has no web port; inspect `setu ls --json` for its named ports"))?;
        println!("http://127.0.0.1:{port}");
    } else { println!("{}", row["url"].as_str().unwrap_or("")); }
    Ok(())
}

pub fn doctor(ping: Option<String>, gcfg: &GlobalConfig) -> Result<Vec<crate::doctor::Check>> {
    use crate::doctor::Check;
    let row = |name: &str, ok: bool, detail: String, fix: &str| Check { name: name.into(), ok, detail, fix: (!ok).then(|| fix.into()) };
    let mut checks = vec![row("foreground daemon", ping.as_deref() == Some(env!("CARGO_PKG_VERSION")), ping.unwrap_or_else(|| "not answering".into()), "run `setu daemon` under your task supervisor")];
    checks.push(row("process identity", crate::procinfo::start_time(std::process::id() as i32).is_some(), "PID incarnation from the running kernel".into(), "mount readable procfs in this PID namespace; managed servers cannot start without identity proof"));
    let evidence = crate::procinfo::checked_pids_with_cwd_under(&std::env::current_dir()?);
    checks.push(row("cleanup process coverage", evidence.is_ok(), evidence.err().unwrap_or_else(|| "all enumerated live processes have readable cwd evidence in this PID namespace".into()), "cleanup is refused; use a private, fully inspectable PID namespace and workspace, or preserve files for a qualified host"));
    let mem = crate::heavy::mem_state();
    checks.push(row("job admission headroom", mem.ram.is_some() && mem.free_percent.is_some(), crate::heavy::mem_line(&mem), "keep local [heavy] slots = 1 until visible container memory limits can be read"));
    let _ = gcfg;
    let cfgs = crate::config::load_all()?;
    checks.push(row("local project registrations", true, format!("{} validated; repo manifests require explicit trusted import", cfgs.len()), "setu project inspect <checkout>"));
    checks.push(row("routing fallback", true, "loopback proxy; `setu url <run> --direct` bypasses local DNS; no Desktop or resolver installation".into(), ""));
    Ok(checks)
}

//! Small Windows CLI capability boundary. Real read-only operations share the Unix schema;
//! unimplemented ownership, transport, ACL and cleanup capabilities return errors, never success.
use anyhow::{bail, Result};
use serde_json::json;
use std::path::Path;

const HELP: &str = "setu inspection CLI (read-only)\n\n  setu --version\n  setu doctor [--json]\n  setu worktrees <checkout-or-bare-repo> [--json]\n  setu project inspect <checkout> [--overrides <local.toml>]\n  setu recipes --shipped [name]\n\nWindows runtime/daemon, project import, jobs, claims, secret storage and cleanup are unavailable.\nCleanup refuses until native ownership, live-use and anchored filesystem evidence are qualified.\nNo setup, service, login PATH capture or project command is executed by this CLI.\n";

pub fn main() -> i32 {
    let args: Result<Vec<_>, _> = std::env::args_os().skip(1).map(|v| v.into_string()).collect();
    let args = match args { Ok(args) => args, Err(_) => { eprintln!("setu: arguments must be valid Unicode"); return 1; } };
    match dispatch(&args) { Ok(code) => code, Err(e) => { eprintln!("setu: {e:#}"); 1 } }
}

fn dispatch(args: &[String]) -> Result<i32> {
    let command = args.first().map(String::as_str).unwrap_or("--help");
    match command {
        "--help" | "-h" | "help" if args.len() <= 1 => { print!("{HELP}"); Ok(0) }
        "--version" | "-V" | "version" if args.len() == 1 => { println!("setu {} (inspection-only)", env!("CARGO_PKG_VERSION")); Ok(0) }
        "doctor" => doctor(&args[1..]),
        "worktrees" => inventory(&args[1..]),
        "project" => {
            if args.get(1).map(String::as_str) != Some("inspect") {
                bail!("project import/mutation is unavailable: private-file ACL publication and runtime registration are unqualified; no settings written");
            }
            if args.iter().any(|s| matches!(s.as_str(), "--trust" | "--replace")) { bail!("inspection accepts no trust/import/replace flags"); }
            #[cfg(windows)]
            crate::paths::require_inspection_root()?;
            crate::project::main(&args[1..])?;
            Ok(0)
        }
        "recipes" => {
            if args.get(1).map(String::as_str) != Some("--shipped") || args.len() > 3 { bail!("usage: setu recipes --shipped [name]; user recipe state is not loaded"); }
            let all = crate::recipes::load_from(None)?;
            if let Some(name) = args.get(2) {
                let row = all.iter().find(|r| &r.recipe.name == name).ok_or_else(|| anyhow::anyhow!("no shipped recipe by that name"))?;
                print!("{}", row.text);
            } else { for row in all { println!("{}  {}", row.recipe.name, row.recipe.description); } }
            Ok(0)
        }
        _ => Err(unsupported(command)),
    }
}

fn unsupported(command: &str) -> anyhow::Error {
    let reason = match command {
        "rm" | "autoremove" | "disk" | "restore" => "cleanup requires qualified live-use, ownership, claims and anchored filesystem evidence; force/apply cannot bypass unknown evidence",
        "new" | "adopt" | "forget" | "claim" | "release" | "claims" => "runtime registration/claims and private state publication are unavailable",
        "daemon" | "up" | "down" | "start" | "stop" | "restart" | "retry-setup" | "logs" | "ls" | "url" | "mcp" => "native daemon transport and process/job ownership are unavailable",
        "heavy" => "native job lifetime, file locking and memory admission are unavailable",
        "env" | "setup" | "app" | "migrate" | "import-v1" => "private-file ACLs or platform service/secret integration are unavailable",
        _ => return anyhow::anyhow!("command is not supported by the inspection CLI; use --help; no mutation performed"),
    };
    anyhow::anyhow!("{command} is unavailable: {reason}; no mutation performed")
}

fn doctor(args: &[String]) -> Result<i32> {
    if args.iter().any(|a| a != "--json") || args.len() > 1 { bail!("usage: setu doctor [--json]"); }
    let git = crate::repository::git_version();
    let report = json!({
        "platform": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
        "mode": "inspection-only",
        "git": { "version": git.as_ref().ok(), "error": git.as_ref().err().map(|_| "read-only Git version query failed") },
        "supported": ["version", "manifest inspect with local overrides", "Git worktree inventory", "shipped recipe inspection"],
        "cleanup": { "status": "blocked", "live_use": "unknown", "ownership": "unknown", "force_bypass": false },
        "blocked": ["daemon/IPC", "process trees/Job Objects", "private-file ACL publication", "claims/state writer", "heavy admission/locks", "destructive cleanup", "secret storage", "Desktop/services/local DNS"],
        "native_runtime_qualification": "not established by compilation or this capability report"
    });
    if args.first().map(String::as_str) == Some("--json") { println!("{}", serde_json::to_string_pretty(&report)?); }
    else { println!("Inspection-only CLI. Git available: {}. Runtime, writes and cleanup are blocked; ownership/live-use coverage is unknown. Use doctor --json for exact capabilities.", git.is_ok()); }
    // A blocked core capability is not a green doctor result.
    Ok(1)
}

fn inventory(args: &[String]) -> Result<i32> {
    let paths: Vec<_> = args.iter().filter(|a| a.as_str() != "--json").collect();
    if paths.len() != 1 || paths[0].starts_with('-') || args.iter().filter(|a| a.as_str() == "--json").count() > 1 { bail!("usage: setu worktrees <checkout-or-bare-repo> [--json]"); }
    let entries = crate::repository::worktrees(Path::new(paths[0]))?;
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&json!({"source":"git inventory", "cleanup_authorized":false, "entries":entries}))?);
    } else {
        println!("Git inventory only; no process, claim or cleanup authorization:");
        for e in entries { println!("{}  {}{}{}", e.path.display(), e.branch.as_deref().unwrap_or(if e.bare { "(bare)" } else { "(detached)" }), if e.locked.is_some() { " [locked]" } else { "" }, if e.prunable.is_some() { " [prunable]" } else { "" }); }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsafe_or_unimplemented_commands_refuse_even_with_bypass_flags() {
        for cmd in ["rm", "autoremove", "disk", "restore", "new", "claim", "release", "heavy", "daemon", "env", "setup"] {
            let args = [cmd.into(), "--force".into(), "--apply".into(), "--include-unmanaged".into()];
            let e = dispatch(&args).unwrap_err().to_string();
            assert!(e.contains("unavailable") && e.contains("no mutation performed"), "{cmd}: {e}");
        }
        assert!(dispatch(&["project".into(), "import".into(), "missing".into(), "--trust".into()]).is_err());
    }
}

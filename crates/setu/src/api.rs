//! Newline-delimited JSON over a Unix socket. One request per line, one reply per line:
//! `{"cmd":"ls"}` -> `{"ok":true,"data":...}` or `{"ok":false,"error":"..."}`.
//! The CLI, the macOS app and MCP all use this.

use crate::daemon::Daemon;
use crate::model::RunStatus;
use crate::paths;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// macOS `sun_path` holds 104 bytes including the trailing NUL.
const SUN_PATH_MAX: usize = 103;

pub async fn serve(daemon: Arc<Daemon>) -> Result<()> {
    let path = paths::socket_path();
    let dir = path.parent().ok_or_else(|| anyhow!("bad socket path"))?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    if path.as_os_str().len() > SUN_PATH_MAX {
        bail!("socket path {} is longer than macOS allows ({SUN_PATH_MAX} bytes); set SETU_HOME to a shorter dir", path.display());
    }
    if path.exists() {
        if UnixStream::connect(&path).await.is_ok() {
            bail!("another setu daemon is already running ({})", path.display());
        }
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    loop {
        let (stream, _) = listener.accept().await?;
        let d = daemon.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let reply = match serde_json::from_str::<Value>(&line) {
                    Ok(req) => match handle(&d, &req).await {
                        Ok(data) => json!({ "ok": true, "data": data }),
                        Err(e) => json!({ "ok": false, "error": format!("{e:#}") }),
                    },
                    Err(e) => json!({ "ok": false, "error": format!("bad request: {e}") }),
                };
                let mut text = reply.to_string();
                text.push('\n');
                if write.write_all(text.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
    }
}

fn s<'a>(req: &'a Value, field: &str) -> Option<&'a str> {
    req.get(field).and_then(Value::as_str)
}

pub(crate) async fn handle(d: &Arc<Daemon>, req: &Value) -> Result<Value> {
    let cmd = s(req, "cmd").ok_or_else(|| anyhow!("missing cmd"))?;
    match cmd {
        "ping" => Ok(json!({ "version": env!("CARGO_PKG_VERSION") })),
        "ls" => blocking(d, |d| Ok(d.list())).await,
        "up" => {
            let path = PathBuf::from(s(req, "path").ok_or_else(|| anyhow!("up needs a path"))?);
            d.up(&path).await
        }
        "down" => {
            let k = target(d, req)?;
            check_holder(d, &k, s(req, "holder")).await?;
            d.stop(&k, RunStatus::Stopped).await?;
            d.describe_async(&k).await
        }
        "start" => {
            let k = target(d, req)?;
            d.start(&k).await?;
            d.describe_async(&k).await
        }
        "proc.start" | "proc.stop" => {
            let k = target(d, req)?;
            let proc = s(req, "proc").ok_or_else(|| anyhow!("{cmd} needs a proc"))?;
            check_holder(d, &k, s(req, "holder")).await?;
            if cmd == "proc.start" {
                d.start_proc(&k, proc).await?;
            } else {
                d.stop_proc(&k, proc).await?;
            }
            d.describe_async(&k).await
        }
        "restart" => {
            let k = target(d, req)?;
            d.require_server(&k).await?;
            check_holder(d, &k, s(req, "holder")).await?;
            d.stop(&k, RunStatus::Stopped).await?;
            d.start(&k).await?;
            d.describe_async(&k).await
        }
        "logs" => {
            let lines = req.get("lines").and_then(Value::as_u64).unwrap_or(100) as usize;
            let run = s(req, "run").ok_or_else(|| anyhow!("logs needs a run"))?.to_string();
            let proc = s(req, "proc").map(String::from);
            blocking(d, move |d| d.logs(&run, proc.as_deref(), lines)).await
        }
        "logs.follow" => {
            let run = s(req, "run").ok_or_else(|| anyhow!("logs.follow needs a run"))?.to_string();
            let proc = s(req, "proc").map(String::from);
            let cursor = req.get("cursor").filter(|v| !v.is_null()).cloned();
            blocking(d, move |d| d.logs_follow(&run, proc.as_deref(), cursor)).await
        }
        "pin" | "unpin" => {
            let k = target(d, req)?;
            let on = cmd == "pin";
            blocking(d, move |d| d.pin(&k, on)).await
        }
        "resolve" => Ok(json!(target(d, req)?)),
        // Env handlers read and write files: they run on the blocking pool (review #18).
        "env.list" => {
            let sc = scope(d, req)?;
            blocking(d, move |d| d.env_list(&sc)).await
        }
        "env.summary" => blocking(d, |d| Ok(d.env_summary())).await,
        // Settings (`settings.rs`) read and write config.toml. Agents may read them, never write:
        // several guard deletion (claim expiry, archive limits and retention).
        // Setu.app updates: what is ready, restart into it (the app quits itself after this
        // returns), and a Homebrew upgrade now. Agents may read the status, never act.
        "app.status" => Ok(tokio::task::spawn_blocking(crate::daemon::app_status).await?),
        "app.restart" => {
            if actor(req) == "mcp" {
                bail!("agents cannot restart Setu.app; ask the user to choose Restart to Update");
            }
            let auto = req.get("auto").and_then(Value::as_bool).unwrap_or(false);
            tokio::task::spawn_blocking(move || crate::daemon::app_restart(auto)).await?
        }
        "update.check" => {
            if actor(req) == "mcp" {
                bail!("agents cannot update Setu; ask the user to choose Check for Updates");
            }
            crate::prio::spawn_blocking(crate::daemon::update_check).await?
        }
        "git.herds" => {
            let d2 = d.clone();
            let herds = tokio::task::spawn_blocking(move || d2.git_herds(false)).await?;
            Ok(json!({ "herds": herds }))
        }
        "git.maintain" => {
            if actor(req) == "mcp" {
                bail!("agents cannot start git maintenance; ask the user to run `setu maintain`");
            }
            let d2 = d.clone();
            let out = crate::prio::spawn_blocking(move || {
                let (owned, _) = d2.reconcile_git_maintenance();
                let ran = d2.git_maintenance_pass(true);
                (owned, ran)
            })
            .await?;
            Ok(json!({ "owned": out.0, "repos": out.1 }))
        }
        "usage.live" => Ok(d.usage_live()),
        "usage.summary" => {
            let since = req.get("since_secs").and_then(Value::as_u64).unwrap_or(86_400);
            d.usage_summary(crate::disk::now_secs().saturating_sub(since)).await
        }
        "settings.get" => tokio::task::spawn_blocking(|| crate::settings::describe(&crate::globalcfg::config_path())).await?,
        "settings.set" => {
            if actor(req) == "mcp" {
                bail!("agents cannot change Setu's settings; ask the user to change them in Setu.app or config.toml");
            }
            let changes = req.get("changes").and_then(Value::as_object).cloned().ok_or_else(|| anyhow!("settings.set needs changes"))?;
            tokio::task::spawn_blocking(move || crate::settings::apply(&crate::globalcfg::config_path(), &changes)).await?
        }
        "env.effective" => {
            let run = s(req, "run").ok_or_else(|| anyhow!("env.effective needs a run"))?.to_string();
            blocking(d, move |d| d.env_effective(&run)).await
        }
        "env.set" => {
            let secret = req.get("secret").and_then(Value::as_bool);
            let sc = scope(d, req)?;
            let (a, c) = (actor(req).to_string(), client(req).map(String::from));
            let name = s(req, "name").ok_or_else(|| anyhow!("env.set needs a name"))?.to_string();
            let value = s(req, "value").ok_or_else(|| anyhow!("env.set needs a value"))?.to_string();
            blocking(d, move |d| d.env_set(&a, c.as_deref(), &sc, &name, &value, secret)).await
        }
        "env.unset" => {
            let sc = scope(d, req)?;
            let (a, c) = (actor(req).to_string(), client(req).map(String::from));
            let name = s(req, "name").ok_or_else(|| anyhow!("env.unset needs a name"))?.to_string();
            blocking(d, move |d| d.env_unset(&a, c.as_deref(), &sc, &name)).await
        }
        "env.import" => {
            let sc = scope(d, req)?;
            let (a, c) = (actor(req).to_string(), client(req).map(String::from));
            let (path, text) = (s(req, "path").map(String::from), s(req, "text").map(String::from));
            let preview = req.get("preview").and_then(Value::as_bool).unwrap_or(false);
            let overwrite = req.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
            blocking(d, move |d| d.env_import(&a, c.as_deref(), &sc, path.as_deref(), text.as_deref(), preview, overwrite)).await
        }
        "env.reveal" => {
            let sc = scope(d, req)?;
            let a = actor(req).to_string();
            let name = s(req, "name").ok_or_else(|| anyhow!("env.reveal needs a name"))?.to_string();
            blocking(d, move |d| d.env_reveal(&a, &sc, &name)).await
        }
        "disk.report" => {
            let flag = |k: &str| req.get(k).and_then(Value::as_bool).unwrap_or(false);
            d.disk_report(flag("deps"), flag("worktrees")).await
        }
        "disk.prune" => {
            let name = req.get("store").and_then(Value::as_str).ok_or_else(|| anyhow!("disk.prune needs a store name"))?.to_string();
            d.disk_prune(actor(req).to_string(), name, req.get("apply").and_then(Value::as_bool).unwrap_or(false)).await
        }
        "disk.clean" => {
            d.disk_clean(
                req.get("apply").and_then(Value::as_bool).unwrap_or(false),
                req.get("include_unmanaged").and_then(Value::as_bool).unwrap_or(false),
                req.get("purge").and_then(Value::as_bool).unwrap_or(false),
                req.get("deps").and_then(Value::as_bool).unwrap_or(false),
            )
            .await
        }
        "worktree.new" => {
            d.worktree_new(
                actor(req),
                client(req),
                s(req, "project").ok_or_else(|| anyhow!("worktree.new needs a project"))?,
                s(req, "branch").ok_or_else(|| anyhow!("worktree.new needs a branch"))?,
                s(req, "base").filter(|b| !b.is_empty()),
                req.get("start").and_then(Value::as_bool).unwrap_or(false),
            )
            .await
        }
        "worktree.adopt" => d.worktree_adopt(actor(req), client(req), &PathBuf::from(s(req, "path").ok_or_else(|| anyhow!("worktree.adopt needs a path"))?)).await,
        "import.adopt" => {
            if actor(req) == "mcp" {
                bail!("import-v1 is not available to agents; ask the user to run `setu import-v1`");
            }
            let port = req.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
            d.import_adopt(
                actor(req),
                s(req, "project").ok_or_else(|| anyhow!("import.adopt needs a project"))?,
                &PathBuf::from(s(req, "path").ok_or_else(|| anyhow!("import.adopt needs a path"))?),
                port,
            )
            .await
        }
        "worktree.rm" => {
            let force = req.get("force").and_then(Value::as_bool).unwrap_or(false);
            if force && actor(req) == "mcp" {
                bail!("force removal is not available to agents; ask the user to run `setu rm --force` themselves");
            }
            d.worktree_rm(actor(req), client(req), s(req, "run").ok_or_else(|| anyhow!("worktree.rm needs a run"))?, force).await
        }
        "worktree.retry-setup" => d.worktree_retry_setup(actor(req), client(req), s(req, "run").ok_or_else(|| anyhow!("worktree.retry-setup needs a run"))?).await,
        "worktree.forget" => d.worktree_forget(actor(req), client(req), s(req, "run").ok_or_else(|| anyhow!("worktree.forget needs a run"))?).await,
        "worktree.restore" => d.worktree_restore(actor(req), client(req), s(req, "run").ok_or_else(|| anyhow!("worktree.restore needs a run"))?).await,
        "worktree.removed" => blocking(d, |d| Ok(d.removed())).await,
        "projects" => blocking(d, |d| d.projects_list()).await,
        "claim" => {
            let pid = req.get("pid").and_then(Value::as_i64).map(|p| p as i32);
            let (a, c) = (actor(req).to_string(), client(req).map(String::from));
            let run = s(req, "run").ok_or_else(|| anyhow!("claim needs a run"))?.to_string();
            let holder = s(req, "holder").ok_or_else(|| anyhow!("claim needs a holder"))?.to_string();
            blocking(d, move |d| d.claim(&a, c.as_deref(), &run, &holder, pid)).await
        }
        "release" => {
            let (a, c) = (actor(req).to_string(), client(req).map(String::from));
            let run = s(req, "run").ok_or_else(|| anyhow!("release needs a run"))?.to_string();
            let holder = s(req, "holder").map(String::from);
            blocking(d, move |d| d.release(&a, c.as_deref(), &run, holder.as_deref())).await
        }
        "claims" => blocking(d, |d| Ok(d.claims_list())).await,
        "events.list" => {
            let kind = s(req, "kind").map(String::from);
            let run = s(req, "run").map(String::from);
            let since = req.get("since").and_then(Value::as_u64);
            let limit = req.get("limit").and_then(Value::as_u64).map_or(crate::db::DEFAULT_EVENTS, |l| l as usize);
            blocking(d, move |d| d.events(kind.as_deref(), run.as_deref(), since, limit)).await
        }
        "autoremove" => {
            let dry = req.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            if !dry && actor(req) == "mcp" {
                bail!("agents can only preview auto-removal; ask the user to run `setu autoremove`");
            }
            d.autoremove(dry).await
        }
        "alias.add" | "alias.rm" => {
            let k = target(d, req)?;
            let host = s(req, "host").ok_or_else(|| anyhow!("{cmd} needs a host"))?;
            if cmd == "alias.add" {
                d.alias_add(actor(req), client(req), &k, host).await
            } else {
                d.alias_remove(actor(req), client(req), &k, host).await
            }
        }
        "alias.ls" => {
            let k = if s(req, "run").is_some() || s(req, "path").is_some() { Some(target(d, req)?) } else { None };
            blocking(d, move |d| d.alias_list(k.as_deref())).await
        }
        "autoremove.candidates" => blocking(d, |d| d.autoremove_candidates()).await,
        "autoremove.plan" => d.autoremove_plan().await,
        "autoremove.plan.show" => blocking(d, |d| d.autoremove_plan_show()).await,
        "autoremove.status" => {
            let id = s(req, "id").map(str::to_string);
            blocking(d, move |d| d.autoremove_status(id.as_deref())).await
        }
        "autoremove.cancel" => {
            if actor(req) == "mcp" {
                bail!("ask the user to cancel with `setu autoremove --cancel <id>`");
            }
            d.autoremove_cancel(s(req, "id").ok_or_else(|| anyhow!("autoremove.cancel needs the plan id"))?)
        }
        "autoremove.apply" => {
            // Approval is the user's: an agent can make and show a plan, never apply one.
            if actor(req) == "mcp" {
                bail!("agents can only make a plan; ask the user to run `setu autoremove --apply <id>`");
            }
            let id = s(req, "id").ok_or_else(|| anyhow!("autoremove.apply needs the plan id"))?.to_string();
            d.autoremove_apply(&id).await
        }
        other => bail!("unknown cmd {other}"),
    }
}

/// Run a daemon call that reads or writes the database on the blocking pool.
async fn blocking<T: Send + 'static>(d: &Arc<Daemon>, f: impl FnOnce(&Daemon) -> Result<T> + Send + 'static) -> Result<T> {
    let d = d.clone();
    tokio::task::spawn_blocking(move || f(&d)).await?
}

async fn check_holder(d: &Arc<Daemon>, k: &str, holder: Option<&str>) -> Result<()> {
    let (k, holder) = (k.to_string(), holder.map(String::from));
    blocking(d, move |d| d.check_holder(&k, holder.as_deref())).await
}

/// Who is asking: "cli" (default), "app" or "mcp". The MCP shim always sets "mcp".
fn actor(req: &Value) -> &str {
    match s(req, "actor") {
        Some("mcp") => "mcp",
        Some("app") => "app",
        _ => "cli",
    }
}

/// MCP client name from the initialize handshake, for the audit log. Length-capped.
fn client(req: &Value) -> Option<&str> {
    s(req, "client").filter(|c| !c.is_empty() && c.len() <= 80)
}

fn scope(d: &Arc<Daemon>, req: &Value) -> Result<crate::env::Scope> {
    d.env_scope(s(req, "scope").unwrap_or("global"), s(req, "target"))
}

/// `run` (project/run or a unique run name) or `path` (a worktree path).
fn target(d: &Arc<Daemon>, req: &Value) -> Result<String> {
    if let Some(run) = s(req, "run") {
        return d.resolve(run);
    }
    if let Some(path) = s(req, "path") {
        return d.run_for_path(&PathBuf::from(path));
    }
    bail!("give a run name or a path")
}

/// The daemon socket did not answer. A distinct type so callers (the CLI's auto-setup, the MCP shim) can tell
/// "nothing is listening" from an error the daemon itself returned.
#[derive(Debug)]
pub struct DaemonDown;

impl std::fmt::Display for DaemonDown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "setu daemon is not running. Start it with `setu daemon`.")
    }
}

impl std::error::Error for DaemonDown {}

pub fn is_daemon_down(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonDown>().is_some()
}

/// One connect attempt, no waiting: does a daemon answer on the socket right now?
pub fn daemon_up() -> bool {
    std::os::unix::net::UnixStream::connect(paths::socket_path()).is_ok()
}

/// Client side: one request, one reply.
pub async fn call(req: Value) -> Result<Value> {
    let path = paths::socket_path();
    // A daemon that was just started may not have bound its socket yet.
    let mut tries = 0;
    let stream = loop {
        match UnixStream::connect(&path).await {
            Ok(s) => break s,
            Err(_) if tries < 15 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(_) => return Err(DaemonDown.into()),
        }
    };
    let (read, mut write) = stream.into_split();
    let mut text = req.to_string();
    text.push('\n');
    write.write_all(text.as_bytes()).await?;
    let mut lines = BufReader::new(read).lines();
    let line = lines.next_line().await?.ok_or_else(|| anyhow!("daemon closed the connection"))?;
    let reply: Value = serde_json::from_str(&line)?;
    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(reply.get("data").cloned().unwrap_or(Value::Null))
    } else {
        bail!("{}", reply.get("error").and_then(Value::as_str).unwrap_or("request failed"))
    }
}

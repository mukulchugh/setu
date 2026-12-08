//! Setu.app updates the app asks for (`app.status`, `app.restart`, `update.check`). The daemon
//! already brings an installed app up to the bundled version while the app is closed
//! (`app::auto_update`); these let the app finish that while it is open: it asks for a restart,
//! quits itself, and the daemon replaces it and opens it again.

use super::*;
use crate::{app, selfupdate};
use std::sync::atomic::Ordering;

/// The last bundled version an automatic restart was tried for (`app::claim_restart`).
static TRIED: Mutex<Option<String>> = Mutex::new(None);
/// The last restart that went wrong: (version, why). Shown by the app.
static FAILED: Mutex<Option<(String, String)>> = Mutex::new(None);
/// How long the app gets to quit after asking.
const QUIT_WAIT: Duration = Duration::from_secs(60);

fn ctx() -> Result<app::Ctx<'static>> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow!("HOME is not set"))?;
    Ok(app::Ctx { home, bundled: app::find_bundled(), running: &app::is_running })
}

/// Blocking: the bundled and installed versions, the version a restart would bring, whether the
/// app may restart itself, and the last failure.
pub(crate) fn app_status() -> Value {
    let st = ctx().map(|c| app::status(&c)).unwrap_or(app::Status { bundled: None, installed: None });
    let failed = FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    json!({
        "bundled": st.bundled,
        "installed": st.installed,
        "ready": st.ready(),
        "auto_restart": crate::settings::update_restart_app(),
        "failed": failed.map(|(v, why)| json!({ "version": v, "why": why })),
    })
}

/// Blocking: accept a restart to update and carry it out in the background, so the app can quit
/// as soon as this returns. Refused when nothing newer is bundled, and for an automatic restart
/// already tried for this version.
pub(crate) fn app_restart(auto: bool) -> Result<Value> {
    let c = ctx()?;
    let st = app::status(&c);
    let Some(version) = st.ready().map(str::to_string) else {
        bail!("no newer Setu.app is waiting to be installed (installed {}, bundled {})", st.installed.as_deref().unwrap_or("none"), st.bundled.as_deref().unwrap_or("none"));
    };
    app::claim_restart(&TRIED, &version, auto)?;
    *FAILED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let (v, home, bundled) = (version.clone(), c.home, c.bundled);
    std::thread::spawn(move || {
        let c = app::Ctx { home, bundled, running: &app::is_running };
        let opts = app::Restart { wait: QUIT_WAIT, poll: Duration::from_millis(250), open: &app::open_app };
        let why = match app::restart_into_update(&c, &opts) {
            app::Restarted::Done { updated_to: Some(to), error: None } => {
                eprintln!("setu daemon: restarted Setu.app into {to}");
                None
            }
            app::Restarted::Done { error: Some(e), .. } => Some(format!("could not replace the app, so the old one was reopened: {e}")),
            app::Restarted::Done { .. } => None,
            app::Restarted::StillRunning => Some(format!("Setu.app did not quit within {}s, so nothing was changed", QUIT_WAIT.as_secs())),
            app::Restarted::OpenFailed(e) => Some(format!("Setu.app could not be opened again: {e}; open it from ~/Applications")),
        };
        if let Some(why) = why {
            eprintln!("setu daemon: restart to update {v}: {why}");
            *FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some((v, why));
        }
    });
    Ok(json!({ "version": version }))
}

/// Blocking: `brew update` and `brew upgrade setu` now, for a Homebrew install. The new binary
/// restarts the daemon within a minute, and the new app is then offered as a restart.
pub(crate) fn update_check() -> Result<Value> {
    let brew = selfupdate::Watch::from_env()
        .filter(|_| std::env::var_os("SETU_HOME").is_none())
        .and_then(|w| selfupdate::brew_for(w.path()).map(|b| (b, w.path().to_path_buf())));
    let Some((brew, binary)) = brew else {
        bail!("this Setu was not installed with Homebrew; update it the way you installed it");
    };
    if selfupdate::UPGRADING.swap(true, Ordering::SeqCst) {
        bail!("an update check is already running");
    }
    let res = selfupdate::upgrade_via(&brew);
    selfupdate::UPGRADING.store(false, Ordering::SeqCst);
    selfupdate::record_check(crate::disk::now_secs());
    let last = res?;
    let installed = std::process::Command::new(&binary).arg("--version").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_start_matches("setu ").to_string());
    Ok(json!({ "running": env!("CARGO_PKG_VERSION"), "installed": installed, "brew": last }))
}

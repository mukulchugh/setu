//! Where Setu keeps things. `SETU_HOME` puts everything under one root (tests, sandboxes).

use std::path::PathBuf;

fn home() -> PathBuf {
    #[cfg(windows)]
    { std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default() }
    #[cfg(unix)]
    { std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")) }
}

fn root_override() -> Option<PathBuf> {
    let explicit = std::env::var_os("SETU_HOME").map(PathBuf::from);
    #[cfg(windows)]
    { explicit.or_else(|| std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Setu"))) }
    #[cfg(unix)]
    { explicit }
}

/// Windows callers must establish a location before inspecting host-local config paths.
/// This is location evidence only, never proof that ACLs or ownership permit writes.
#[cfg(windows)]
pub fn require_inspection_root() -> anyhow::Result<PathBuf> {
    let root = root_override().ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is missing; set SETU_HOME to an absolute data directory"))?;
    if !root.is_absolute() { anyhow::bail!("Windows SETU_HOME/LOCALAPPDATA must be absolute; no settings read or written"); }
    Ok(root)
}

/// `~/.config/setu`
pub fn config_dir() -> PathBuf {
    root_override().map(|r| r.join("config")).unwrap_or_else(|| {
        if cfg!(target_os = "linux") && !home().join("Library/Application Support/Setu/setu.db").exists() {
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config")).join("setu")
        } else { home().join(".config/setu") }
    })
}

/// `~/.config/setu/projects/<project>.toml`
pub fn projects_dir() -> PathBuf {
    config_dir().join("projects")
}

/// `~/.config/setu/env/global.toml` and `~/.config/setu/env/<project>/<run>.toml`
pub fn env_dir() -> PathBuf {
    config_dir().join("env")
}

/// `~/Library/Application Support/Setu`: `setu.db` and the socket.
pub fn state_dir() -> PathBuf {
    root_override().map(|r| r.join("state")).unwrap_or_else(|| {
        let legacy = home().join("Library/Application Support/Setu");
        if cfg!(target_os = "linux") && !legacy.join("setu.db").exists() {
            let root = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/state"));
            root.join("setu")
        } else { legacy }
    })
}

/// `~/.local/share/setu/archive/<project>/<run>/<ts>.tar`
pub fn archive_dir() -> PathBuf {
    root_override().map(|r| r.join("archive")).unwrap_or_else(|| home().join(".local/share/setu/archive"))
}

/// Unix socket. macOS sun_path is 104 bytes including NUL; `api` checks the length.
pub fn socket_path() -> PathBuf {
    state_dir().join("d.sock")
}

/// `~/Library/Logs/Setu/<project>/<run>/<proc>.log`
pub fn logs_dir() -> PathBuf {
    root_override().map(|r| r.join("logs")).unwrap_or_else(|| {
        let legacy = home().join("Library/Application Support/Setu");
        // Retaining the old DB also retains its logs, including redaction-history context.
        // Moving only the log root makes an otherwise successful upgrade lose its history.
        if cfg!(target_os = "linux") && state_dir() != legacy { state_dir().join("logs") }
        else { home().join("Library/Logs/Setu") }
    })
}

/// Expand a leading `~/`.
pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

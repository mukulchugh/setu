//! Versioned portable configuration, explicitly imported as a reviewed LOCAL snapshot.
//! No repo auto-discovery or automatic trust; editing a clone never changes host policy.
use crate::{config, repository};
#[cfg(unix)]
use crate::{globalcfg, paths};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use toml::{Table, Value};

const MANIFEST: &str = "setu.project.toml";

fn table<'a>(v: &'a Value, what: &str) -> Result<&'a Table> { v.as_table().ok_or_else(|| anyhow!("{what} must be a TOML table")) }
fn only(t: &Table, keys: &[&str], what: &str) -> Result<()> {
    if let Some(k) = t.keys().find(|k| !keys.contains(&k.as_str())) { bail!("{what}: unsupported field {k}; host policy and secret values belong in local config"); }
    Ok(())
}
fn parse(text: &str, what: &str) -> Result<Value> {
    // Parser error excerpts can include secret values. Describe the source, not its contents.
    toml::from_str(text).map_err(|_| anyhow!("invalid TOML in {what}"))
}

// A manifest is shared across hosts: backslashes, drive prefixes and NTFS streams
// must not acquire a different meaning when a Unix-authored clone is inspected on Windows.
fn portable_relative(path: &str) -> Result<()> {
    if path.contains(['\\', ':']) { bail!("portable paths must use forward slashes without drive, UNC or stream syntax"); }
    config::validate_disk_path(path)
}

fn portable(text: &str) -> Result<(String, Table)> {
    let value = parse(text, MANIFEST)?;
    let t = table(&value, MANIFEST)?;
    only(t, &["schema_version", "name", "ports", "procs", "setup", "disk", "worktree", "environment"], MANIFEST)?;
    if t.get("schema_version").and_then(Value::as_integer) != Some(1) { bail!("setu.project.toml needs schema_version = 1; other versions are unsupported"); }
    let name = t.get("name").and_then(Value::as_str).ok_or_else(|| anyhow!("manifest needs name"))?.to_string();
    config::validate_project_name(&name)?;
    config::validate_domain(&format!("{name}.localhost")).map_err(|_| anyhow!("schema 1 project name must also be a valid DNS label"))?;
    let mut out = t.clone();
    for key in ["schema_version", "name", "environment"] { out.remove(key); }
    if let Some(procs) = out.get("procs") {
        for proc in table(procs, "procs")?.values() {
            let p = table(proc, "proc")?;
            only(p, &["run", "port", "cwd", "autostart"], "proc")?;
            if let Some(cwd) = p.get("cwd") {
                let cwd = cwd.as_str().ok_or_else(|| anyhow!("proc cwd must be relative"))?;
                if cwd != "." { portable_relative(cwd).context("portable proc cwd")?; }
            }
        }
    }
    if let Some(w) = out.get("worktree") {
        let w = table(w, "worktree")?;
        only(w, &["base", "link", "copy", "exclude"], "portable worktree")?;
        for key in ["link", "copy", "exclude"] {
            if let Some(paths) = w.get(key).and_then(Value::as_array) {
                for path in paths { if let Some(path) = path.as_str() { portable_relative(path)?; } }
            }
        }
    }
    if let Some(d) = out.get("disk") {
        let d = table(d, "disk")?;
        only(d, &["item"], "portable disk")?;
        for item in d.get("item").and_then(Value::as_array).into_iter().flatten() {
            for key in ["paths", "lockfiles"] {
                for path in item.get(key).and_then(Value::as_array).into_iter().flatten() {
                    if let Some(path) = path.as_str() { portable_relative(path)?; }
                }
            }
        }
    }
    if let Some(setup) = out.get("setup") {
        for step in setup.get("step").and_then(Value::as_array).into_iter().flatten() {
            for path in step.get("inputs").and_then(Value::as_array).into_iter().flatten() {
                if let Some(path) = path.as_str() { portable_relative(path)?; }
            }
        }
    }
    if let Some(e) = t.get("environment") {
        let e = table(e, "environment")?;
        only(e, &["required"], "environment")?;
        if let Some(names) = e.get("required") {
            for name in names.as_array().ok_or_else(|| anyhow!("environment.required must list variable names"))? {
                let n = name.as_str().ok_or_else(|| anyhow!("required environment entries must be names"))?;
                if n.is_empty() || n.starts_with(|c: char| c.is_ascii_digit()) || !n.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()) { bail!("required environment entries must be variable names, never values"); }
            }
        }
    }
    out.insert("project".into(), Value::String(name.clone()));
    out.insert("domain".into(), Value::String(format!("{name}.localhost")));
    // Version one expands no external recipes or detection. Commands are completely visible.
    out.insert("preset".into(), Value::Array(vec![]));
    out.insert("auto_install".into(), Value::Boolean(false));
    Ok((name, out))
}

fn overrides(out: &mut Table, value: &Value) -> Result<()> {
    let local = table(value, "local overrides")?;
    only(local, &["domain", "idle", "max_running", "worktree"], "local overrides")?;
    for (key, value) in local {
        if key == "worktree" {
            let w = table(value, "local worktree")?;
            only(w, &["min_free"], "local worktree")?;
            let dst = out.entry(key.clone()).or_insert_with(|| Value::Table(Table::new()));
            dst.as_table_mut().ok_or_else(|| anyhow!("worktree must be a table"))?.extend(w.clone());
        } else { out.insert(key.clone(), value.clone()); }
    }
    if out.get("max_running").and_then(Value::as_integer).is_some_and(|n| n <= 0) { bail!("local max_running must be positive"); }
    Ok(())
}

fn prepared(checkout: &Path, local: Option<&Path>) -> Result<(String, String)> {
    let checkout = checkout.canonicalize().context("resolving checkout")?;
    let source = checkout.join(MANIFEST);
    let bytes = std::fs::read_to_string(&source).context("reading setu.project.toml")?;
    let (name, mut out) = portable(&bytes)?;
    // Bind the common metadata directory, so ordinary clones and existing linked worktrees work.
    let repo = repository::common_dir(&checkout)?;
    out.insert("repo".into(), Value::String(repo.to_string_lossy().into_owned()));
    if let Some(local) = local {
        // An override file is host input, never a second checked-in source of commands.
        let local = local.canonicalize().context("resolving local override file")?;
        if local.starts_with(&checkout) { bail!("local overrides must be outside the checkout; machine settings do not belong in Git"); }
        overrides(&mut out, &parse(&std::fs::read_to_string(local)?, "local overrides")?)?;
    }
    let body = toml::to_string_pretty(&Value::Table(out))?;
    config::parse_project(&body, &source).map_err(|_| anyhow!("portable settings or local overrides do not match schema 1 runtime settings; check field types and relative paths"))?;
    let header = "# Reviewed local snapshot of setu.project.toml schema 1.\n# Repo edits do not change this registration. Inspect and explicitly re-import to update.\n# Secret values belong in local environment layers, never this manifest.\n";
    Ok((name, format!("{header}{body}")))
}

pub fn main(args: &[String]) -> Result<()> {
    let action = args.first().map(String::as_str).unwrap_or("");
    if !matches!(action, "inspect" | "import") { bail!("usage: setu project inspect|import <checkout> [--trust] [--overrides <local.toml>] [--replace]"); }
    #[cfg(windows)]
    if action == "import" { bail!("Windows project import is unavailable until private-file ACL publication is qualified; no settings written"); }
    let mut checkout = None;
    let mut local = None;
    let mut trust = false;
    let mut replace = false;
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--trust" => trust = true,
            "--replace" => replace = true,
            "--overrides" => local = Some(PathBuf::from(it.next().ok_or_else(|| anyhow!("--overrides needs a local path"))?)),
            _ if !arg.starts_with('-') && checkout.is_none() => checkout = Some(PathBuf::from(arg)),
            _ => bail!("unknown project argument"),
        }
    }
    let checkout = checkout.ok_or_else(|| anyhow!("project needs a checkout path"))?;
    let (name, body) = prepared(&checkout, local.as_deref())?;
    if action == "inspect" {
        print!("{body}");
        #[cfg(all(unix, not(feature = "inspect-only")))]
        println!("# No project commands executed or settings written. Import requires --trust.");
        #[cfg(any(windows, feature = "inspect-only"))]
        println!("# No project commands executed or settings written. Import is unavailable in the inspection CLI.");
        return Ok(());
    }
    #[cfg(unix)]
    { import_prepared(name, body, trust, replace) }
    #[cfg(windows)]
    { let _ = (name, body, trust, replace); bail!("Windows project import is unavailable; no settings written") }
}

#[cfg(unix)]
fn import_prepared(name: String, body: String, trust: bool, replace: bool) -> Result<()> {
    if !trust { bail!("import requires --trust after inspecting commands and cleanup declarations; no settings written"); }
    let dest = paths::projects_dir().join(format!("{name}.toml"));
    if dest.exists() && !replace { bail!("project already registered; inspect it, then use --trust --replace to update explicitly"); }
    if replace { globalcfg::write_atomic_private(&dest, &body)?; }
    else {
        std::fs::create_dir_all(paths::projects_dir())?;
        let temp = dest.with_extension(format!("import-{}.tmp", std::process::id()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        let result = (|| -> Result<()> {
            file.write_all(body.as_bytes())?;
            file.sync_all()?;
            // Publish atomically without replacing another registration that appeared meanwhile.
            std::fs::hard_link(&temp, &dest).context("publishing new registration; an existing project requires --trust --replace")?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&temp);
        result?;
    }
    println!("registered {name}: {} (reviewed local snapshot; no commands executed)", dest.display());
    println!("Repo edits remain inactive until explicitly re-imported. Supply secrets with `setu env`.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_repo_host_policy_and_secret_values_and_unknown_versions() {
        for extra in ["schema_version = 2\nname = 'example'", "schema_version = 1\nname = 'example'\n[auto_remove]\nenabled = true", "schema_version = 1\nname = 'example'\n[env]\nTOKEN = 'never-echo-this'", "schema_version = 1\nname = 'example'\n[worktree]\nadopt = ['/tmp/*']"] {
            let e = portable(extra).unwrap_err().to_string();
            assert!(!e.contains("never-echo-this"));
        }
    }
    #[test]
    fn portable_paths_have_one_meaning_across_unix_and_windows() {
        for path in [r"C:\outside", r"..\outside", "C:/outside", r"\\server\share", "leaf:stream"] {
            let t = format!("schema_version=1\nname='example'\n[procs.web]\nrun='never-executed'\ncwd='{path}'\n");
            assert!(portable(&t).is_err());
            let t = format!("schema_version=1\nname='example'\n[worktree]\nlink=['{path}']\n");
            assert!(portable(&t).is_err());
            for key in ["paths", "lockfiles"] {
                let t = format!("schema_version=1\nname='example'\n[[disk.item]]\nname='cache'\n{key}=['{path}']\n");
                assert!(portable(&t).is_err());
            }
            let t = format!("schema_version=1\nname='example'\n[[setup.step]]\nname='prepare'\nrun='never-executed'\ninputs=['{path}']\n");
            assert!(portable(&t).is_err());
        }
        assert!(portable("schema_version=1\nname='example'\n[procs.web]\nrun='never-executed'\ncwd='src/web'\n").is_ok());
    }
    #[test]
    fn local_policy_overrides_portable_defaults_without_commands() {
        let (_, mut t) = portable("schema_version=1\nname='example'\n[worktree]\nexclude=['.cache']\n[procs.web]\nrun='./dev'\n").unwrap();
        overrides(&mut t, &parse("max_running=1\n[worktree]\nmin_free='1GiB'", "test").unwrap()).unwrap();
        assert_eq!(t["max_running"].as_integer(), Some(1));
        assert_eq!(t["worktree"]["exclude"].as_array().unwrap().len(), 1);
        assert!(overrides(&mut t, &parse("[heavy]\nslots=99", "test").unwrap()).is_err());
    }
}

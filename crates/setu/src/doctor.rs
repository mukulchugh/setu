//! `doctor`: check every layer and print the exact fix for each failure.

use crate::globalcfg::{now_secs, GlobalConfig};
use crate::model::ProjectConfig;
use crate::setup::{self, Sys};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: Option<String>,
}

pub struct DoctorInputs {
    /// Version reported by the daemon's ping, `None` if it did not answer.
    pub daemon_ping: Option<String>,
    pub cli_version: String,
    pub launch_agent_loaded: bool,
    /// The installed plist is what `setu setup` writes now (`setup::plist_is_current`); true when there is none.
    pub launch_agent_current: bool,
    pub gcfg: GlobalConfig,
    pub projects: Vec<ProjectConfig>,
    pub proxy_listening: bool,
    /// What the daemon says it bound (`proxy.json`); `None` when no daemon has published one.
    pub proxy_binding: Option<crate::globalcfg::ProxyBinding>,
    /// The port the proxy is expected on (binding, else config, else :80).
    pub proxy_port: u16,
    /// (state, detail) of the bundled Setu.app against the installed one; `None` when this build has no bundled app.
    pub setu_app: Option<(String, String)>,
    /// Settings in config.toml that fell back to their default (`settings::Resolved::problems`).
    pub settings_problems: Vec<crate::settings::Problem>,
    /// Managed repos where git's automatic maintenance is still on: each fetch can start one.
    pub git_auto_maintenance: Vec<AutoMaintenance>,
}

/// A managed repo where fetches can still start git's automatic maintenance.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoMaintenance {
    pub repo: std::path::PathBuf,
    /// The repo's own config sets `maintenance.auto` (to something other than false), so Setu
    /// leaves it. False: the key is unset there and Setu has not taken the repo over yet (the
    /// daemon does that when it starts and on each maintenance pass).
    pub set_by_repo: bool,
}

const BUILTINS: &[&str] = &[
    "cd", "export", "echo", "exec", "source", ".", "set", "unset", "test", "[", "true", "false", "exit", "eval", "alias", "ulimit", "umask", "wait", "trap", "read", "printf", ":", "if", "for", "while", "(", "{",
];
const PATH_MAX_AGE_SECS: u64 = 30 * 24 * 3600;

fn ok(name: impl Into<String>, detail: impl Into<String>) -> Check {
    Check { name: name.into(), ok: true, detail: detail.into(), fix: None }
}
fn bad(name: impl Into<String>, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check { name: name.into(), ok: false, detail: detail.into(), fix: Some(fix.into()) }
}

/// First word that must be an executable: skips `FOO=bar` assignments; `None` for builtins/templates.
fn command_word(run: &str) -> Option<&str> {
    let w = run.split_whitespace().find(|t| {
        let is_assign = t.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        !is_assign
    })?;
    if BUILTINS.contains(&w) || w.contains("{{") || w.starts_with('$') {
        return None;
    }
    Some(w)
}

fn is_exec(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

fn on_path(word: &str, path: &str) -> bool {
    path.split(':').filter(|d| !d.is_empty()).any(|d| is_exec(&Path::new(d).join(word)))
}

pub fn run(inp: DoctorInputs, sys: &dyn Sys) -> Vec<Check> {
    let mut out = Vec::new();

    out.push(match &inp.daemon_ping {
        None => bad("daemon", "not answering", "setu setup   (or: setu daemon)"),
        Some(v) if *v == inp.cli_version => ok("daemon", format!("answering, version {v}")),
        Some(v) => bad("daemon", format!("version {v} differs from CLI {}", inp.cli_version), format!("launchctl kickstart -k gui/{}/{}", sys.uid(), setup::LABEL)),
    });

    out.push(if inp.launch_agent_loaded && !inp.launch_agent_current {
        bad("launch agent", format!("{} runs the daemon at background priority (an older plist), which throttles dev servers", setup::LABEL), "setu setup")
    } else if inp.launch_agent_loaded {
        ok("launch agent", format!("{} loaded", setup::LABEL))
    } else {
        bad("launch agent", format!("{} not loaded", setup::LABEL), "setu setup")
    });

    out.push(if inp.settings_problems.is_empty() {
        ok("settings", "every value in config.toml is valid")
    } else {
        let list: Vec<String> = inp.settings_problems.iter().map(|p| format!("{}: {}", p.key, p.why)).collect();
        bad("settings", list.join("; "), format!("fix them in Setu.app > Settings, or in {}", crate::globalcfg::config_path().display()))
    });

    out.push(if inp.git_auto_maintenance.is_empty() {
        ok("git maintenance", "every managed repo is maintained once, by Setu, not on every fetch")
    } else {
        let list: Vec<String> = inp.git_auto_maintenance.iter().map(|a| a.repo.display().to_string()).collect();
        let fix = if crate::settings::git_own_maintenance() {
            let (set, pending): (Vec<&AutoMaintenance>, Vec<&AutoMaintenance>) = inp.git_auto_maintenance.iter().partition(|a| a.set_by_repo);
            let mut fixes = Vec::new();
            if !pending.is_empty() {
                let names: Vec<String> = pending.iter().map(|a| a.repo.display().to_string()).collect();
                fixes.push(format!(
                    "{}: not taken over yet; the daemon does it when it starts and on each maintenance pass, or now with `setu maintain` (which also repacks each repo)",
                    names.join(", ")
                ));
            }
            if !set.is_empty() {
                let names: Vec<String> = set.iter().map(|a| a.repo.display().to_string()).collect();
                fixes.push(format!(
                    "{}: these repos set it themselves, so Setu leaves them; to hand one over: git -C {} config maintenance.auto false",
                    names.join(", "),
                    names[0]
                ));
            }
            fixes.join("; ")
        } else {
            "turn on \"Run git maintenance for managed repos\" in Setu.app > Settings > Worktrees".to_string()
        };
        bad("git maintenance", format!("automatic maintenance is on in {}: parallel fetches can start many repacks at once", list.join(", ")), fix)
    });

    let captured = match (&inp.gcfg.path, inp.gcfg.path_captured_at) {
        (None, _) => {
            out.push(bad("login PATH", "no PATH snapshot", "setu setup"));
            None
        }
        (Some(p), at) => {
            let age = at.map(|t| now_secs().saturating_sub(t));
            let detail = match age {
                Some(a) if a > PATH_MAX_AGE_SECS => format!("{} dirs captured {} days ago; consider refreshing with `setu setup`", p.split(':').count(), a / 86400),
                Some(a) => format!("{} dirs captured {} days ago", p.split(':').count(), a / 86400),
                None => format!("{} dirs captured (time unknown)", p.split(':').count()),
            };
            out.push(ok("login PATH", detail));
            Some(p.as_str())
        }
    };

    if let Some((state, detail)) = &inp.setu_app {
        out.push(ok("Setu.app", format!("{state}: {detail}")));
    }

    for pc in &inp.projects {
        for (name, spec) in &pc.procs {
            let mut words = spec.run.split_whitespace();
            if words.next() != Some("setu") || words.next() != Some("x") {
                continue;
            }
            let label = format!("{}/{} command `setu x`", pc.project, name);
            let helper = words.next().unwrap_or("");
            let fix = match crate::recipes::recipe_for_helper(helper) {
                Some(recipe) => format!("`setu x` is gone. In the {0} project config, replace proc {name} with `recipes = [\"{recipe}\"]` (a top-level line, above the first [table]) and delete the old [procs.{name}] block. The recipe's command is built in and stays current; `setu recipes show {recipe}` prints it, and a proc you write yourself still overrides it.", pc.project),
                None => format!("`setu x` is gone and no recipe replaces `{helper}`; put the command itself in the run of proc {name} (`setu recipes ls` lists the recipes)"),
            };
            out.push(bad(label, "`setu x` helpers were removed", fix));
        }
    }

    if let Some(path) = captured {
        for pc in &inp.projects {
            for (name, spec) in &pc.procs {
                let mut words = Vec::new();
                if spec.mise {
                    words.push("mise");
                }
                if let Some(w) = command_word(&spec.run) {
                    words.push(w);
                }
                for w in words {
                    let label = format!("{}/{} command `{w}`", pc.project, name);
                    // The shell that runs procs expands a leading `~`; the daemon also puts its own
                    // directory on procs' PATH, so `setu` always resolves.
                    let expanded = match w.strip_prefix("~/") {
                        Some(rest) => std::env::var_os("HOME").map(|h| Path::new(&h).join(rest)).unwrap_or_else(|| Path::new(w).to_path_buf()),
                        None => Path::new(w).to_path_buf(),
                    };
                    let found = if w == "setu" { true } else if w.contains('/') { is_exec(&expanded) } else { on_path(w, path) };
                    if found {
                        out.push(ok(label, "found"));
                    } else if w.contains('/') {
                        out.push(bad(label, "file not found or not executable", format!("check `run` of proc {name} in the {} project config", pc.project)));
                    } else {
                        out.push(bad(label, "not on the captured PATH", format!("install {w}, then run: setu setup   (re-captures PATH)")));
                    }
                }
            }
        }
    }

    out.push(if inp.proxy_listening {
        ok("proxy", format!("listening on :{}", inp.proxy_port))
    } else {
        bad("proxy", format!("nothing listening on :{}", inp.proxy_port), "setu setup   (or: setu daemon)")
    });
    if let Some(why) = inp.proxy_binding.as_ref().and_then(|b| b.fallback_reason.as_ref()) {
        out.push(bad(
            "proxy port",
            format!("serving on :{} instead of :80 because {why}", inp.proxy_port),
            "free port 80 (for the old Caddy: brew services stop caddy), then restart the daemon: launchctl kickstart -k gui/<uid>/dev.setu.daemon",
        ));
    }

    let mut seen = std::collections::BTreeSet::new();
    for pc in &inp.projects {
        let d = pc.domain.trim_matches('.').to_ascii_lowercase();
        if !seen.insert(d.clone()) {
            continue;
        }
        let name = format!("domain {d}");
        if sys.resolves_to_loopback(&format!("setu-probe.{d}")) {
            out.push(ok(name, "resolves to loopback"));
        } else {
            out.push(bad(name, "does not resolve to 127.0.0.1", "setu setup"));
        }
    }

    let mut sizes: std::collections::HashMap<std::path::PathBuf, u64> = Default::default();
    for (projects, st) in crate::disk::unique_stores(&inp.projects) {
        let Some(min) = st.warn_below else { continue };
        let size = *sizes.entry(st.path.clone()).or_insert_with(|| crate::disk_measure::measure(&st.path).logical);
        let name = format!("store {}/{}", projects.join(","), st.name);
        if size < min {
            out.push(bad(name, format!("{}, below {} (looks emptied; the next install re-downloads everything)", crate::disk::human_bytes(size), crate::disk::human_bytes(min)), format!("warm it by installing dependencies once, e.g. in {}", st.path.display())));
        } else {
            out.push(ok(name, crate::disk::human_bytes(size)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiskStore, ProcSpec};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Duration;

    struct FakeSys {
        resolving: Vec<String>,
    }
    impl Sys for FakeSys {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<(i32, String)> {
            Ok((0, String::new()))
        }
        fn run_sudo_write(&self, _: &Path, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn run_sudo_remove(&self, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn resolves_to_loopback(&self, host: &str) -> bool {
            self.resolving.iter().any(|d| host.ends_with(d.as_str()))
        }
        fn uid(&self) -> u32 {
            501
        }
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("setu-doctor-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn project(procs: &[(&str, &str, bool)], domain: &str, stores: Vec<DiskStore>) -> ProjectConfig {
        let mut map = BTreeMap::new();
        for (n, run, mise) in procs {
            map.insert(n.to_string(), ProcSpec { run: run.to_string(), port: None, mise: *mise, cwd: None, autostart: true });
        }
        ProjectConfig {
            project: "p".into(),
            repo: PathBuf::from("/r"),
            domain: domain.into(),
            idle: Duration::from_secs(1),
            aliases: vec![],
            max_running: 3,
            ports: vec![],
            env: BTreeMap::new(),
            procs: map,
            presets: vec![],
            disk_items: vec![],
            worktree: Default::default(),
            setup_steps: vec![],
            auto_install: true,
            stores,
        }
    }

    fn inputs(path: Option<String>, projects: Vec<ProjectConfig>) -> DoctorInputs {
        DoctorInputs {
            daemon_ping: Some("0.1.0".into()),
            cli_version: "0.1.0".into(),
            launch_agent_loaded: true,
            launch_agent_current: true,
            gcfg: GlobalConfig { path, path_captured_at: Some(now_secs()), ..Default::default() },
            projects,
            proxy_listening: true,
            proxy_binding: None,
            proxy_port: 7777,
            setu_app: None,
            settings_problems: vec![],
            git_auto_maintenance: vec![],
        }
    }

    #[test]
    fn names_repos_where_fetches_still_start_maintenance() {
        let cs = run(inputs(None, vec![]), &FakeSys { resolving: vec![] });
        assert!(find(&cs, "git maintenance").ok);
        let mut i = inputs(None, vec![]);
        i.git_auto_maintenance = vec![AutoMaintenance { repo: "/w/app.git".into(), set_by_repo: true }];
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "git maintenance");
        assert!(!c.ok && c.detail.contains("/w/app.git"), "{c:?}");
        let fix = c.fix.as_deref().unwrap_or_default();
        assert!(fix.contains("set it themselves") && fix.contains("git -C /w/app.git config maintenance.auto false"), "{c:?}");
    }

    /// Right after the daemon starts, a repo with the key unset has not been taken over yet.
    /// Doctor must not claim the repo turned it on.
    #[test]
    fn repos_not_yet_taken_over_are_not_blamed() {
        let mut i = inputs(None, vec![]);
        i.git_auto_maintenance = vec![AutoMaintenance { repo: "/w/new.git".into(), set_by_repo: false }];
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "git maintenance");
        let fix = c.fix.as_deref().unwrap_or_default();
        assert!(!c.ok && c.detail.contains("/w/new.git"), "{c:?}");
        assert!(!fix.contains("themselves") && fix.contains("not taken over") && fix.contains("setu maintain"), "{c:?}");
    }

    #[test]
    fn mixed_repos_get_both_fixes() {
        let mut i = inputs(None, vec![]);
        i.git_auto_maintenance = vec![
            AutoMaintenance { repo: "/w/new.git".into(), set_by_repo: false },
            AutoMaintenance { repo: "/w/app.git".into(), set_by_repo: true },
        ];
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "git maintenance");
        let fix = c.fix.as_deref().unwrap_or_default();
        assert!(c.detail.contains("/w/new.git") && c.detail.contains("/w/app.git"), "{c:?}");
        assert!(fix.contains("/w/new.git: not taken over") && fix.contains("git -C /w/app.git config maintenance.auto false"), "{c:?}");
        assert!(!fix.contains("git -C /w/new.git"), "{c:?}");
    }

    fn find<'a>(cs: &'a [Check], needle: &str) -> &'a Check {
        cs.iter().find(|c| c.name.contains(needle)).unwrap_or_else(|| panic!("no check {needle}: {cs:?}"))
    }

    #[test]
    fn names_settings_that_fell_back() {
        let mut i = inputs(None, vec![]);
        let t: toml::Table = toml::from_str("[claims]\nttl = \"1m\"\n").unwrap();
        i.settings_problems = crate::settings::resolve(&t).problems;
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "settings");
        assert!(!c.ok && c.detail.starts_with("claims.ttl: must be between 5m and 7d; using the default 2h"), "{c:?}");
        assert!(c.fix.as_deref().is_some_and(|f| f.contains("Settings")));
    }

    #[test]
    fn explains_proxy_fallback() {
        let mut i = inputs(None, vec![]);
        i.proxy_binding = Some(crate::globalcfg::ProxyBinding { port: 7777, fallback_reason: Some("port 80 is held by caddy (pid 42)".into()) });
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "proxy port");
        assert!(!c.ok && c.detail.contains("held by caddy (pid 42)") && c.fix.is_some());
    }

    #[test]
    fn all_good() {
        let d = tmpdir("good");
        let bin = d.join("bun");
        std::fs::write(&bin, "").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = project(&[("web", "FOO=bar bun run dev", false)], "a.localhost", vec![]);
        let cs = run(inputs(Some(format!("/nope:{}", d.display())), vec![p]), &FakeSys { resolving: vec!["localhost".into()] });
        assert!(cs.iter().all(|c| c.ok), "{cs:?}");
        assert!(find(&cs, "command `bun`").ok);
    }

    #[test]
    fn daemon_and_agent_failures() {
        let mut i = inputs(None, vec![]);
        i.daemon_ping = None;
        i.launch_agent_loaded = false;
        i.proxy_listening = false;
        let cs = run(i, &FakeSys { resolving: vec![] });
        assert!(!find(&cs, "daemon").ok);
        assert!(!find(&cs, "launch agent").ok);
        assert!(!find(&cs, "login PATH").ok);
        assert!(!find(&cs, "proxy").ok);
        assert!(cs.iter().all(|c| c.ok || c.fix.is_some()));
        let mut i = inputs(None, vec![]);
        i.daemon_ping = Some("0.0.9".into());
        let cs = run(i, &FakeSys { resolving: vec![] });
        let d = find(&cs, "daemon");
        assert!(!d.ok && d.detail.contains("0.0.9") && d.fix.as_deref().unwrap().contains("gui/501"));
        let mut i = inputs(None, vec![]);
        i.launch_agent_current = false;
        let cs = run(i, &FakeSys { resolving: vec![] });
        let a = find(&cs, "launch agent");
        assert!(!a.ok && a.detail.contains("background priority") && a.fix.as_deref() == Some("setu setup"), "an older plist is flagged");
    }

    #[test]
    fn old_path_is_warning_but_ok() {
        let mut i = inputs(Some("/usr/bin:/bin".into()), vec![]);
        i.gcfg.path_captured_at = Some(now_secs() - 40 * 86400);
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "login PATH");
        assert!(c.ok && c.detail.contains("40 days"));
    }

    #[test]
    fn missing_commands_builtins_and_paths() {
        let d = tmpdir("cmds");
        let p = project(&[("a", "somecli dev", false), ("b", "cd x && ls", false), ("c", "{{bin}}/x", false), ("d", "/does/not/exist --x", false), ("e", "node a.js", true)], "q.test", vec![]);
        let cs = run(inputs(Some(d.display().to_string()), vec![p]), &FakeSys { resolving: vec!["q.test".into()] });
        let a = find(&cs, "p/a command");
        assert!(!a.ok && a.fix.as_deref().unwrap().contains("somecli"));
        assert!(!cs.iter().any(|c| c.name.contains("p/b command") && c.name.contains("`cd`")));
        assert!(!cs.iter().any(|c| c.name.starts_with("p/c")));
        assert!(!find(&cs, "p/d command").ok);
        assert!(!find(&cs, "command `mise`").ok);
        assert!(find(&cs, "domain q.test").ok);
    }

    #[test]
    fn setu_x_procs_are_flagged_with_the_recipe_replacement() {
        let d = tmpdir("setux");
        let p = project(&[("trigger", "setu x trigger-dev --max-concurrent-runs 2", false), ("other", "setu x nothing-like-it", false), ("web", "setu up", false)], "q.test", vec![]);
        let cs = run(inputs(Some(d.display().to_string()), vec![p]), &FakeSys { resolving: vec!["q.test".into()] });
        let c = find(&cs, "p/trigger command `setu x`");
        let fix = c.fix.as_deref().unwrap();
        assert!(!c.ok && fix.contains("`setu x` is gone") && fix.contains("recipes = [\"trigger\"]") && fix.contains("delete the old [procs.trigger] block"), "{fix}");
        let o = find(&cs, "p/other command `setu x`");
        assert!(!o.ok && o.fix.as_deref().unwrap().contains("no recipe replaces `nothing-like-it`"));
        assert!(!cs.iter().any(|c| c.name.starts_with("p/web") && !c.ok));
    }

    #[test]
    fn setu_app_is_an_informational_check_only_when_an_app_is_bundled() {
        let d = tmpdir("app");
        let mut i = inputs(Some(d.display().to_string()), vec![]);
        assert!(!run(inputs(Some(d.display().to_string()), vec![]), &FakeSys { resolving: vec![] }).iter().any(|c| c.name == "Setu.app"));
        i.setu_app = Some(("update available".into(), "installed 0.1.0, bundled 0.2.0; run `setu app` to update".into()));
        let cs = run(i, &FakeSys { resolving: vec![] });
        let c = find(&cs, "Setu.app");
        assert!(c.ok && c.detail.contains("run `setu app` to update"), "{c:?}");
    }

    #[test]
    fn command_word_parsing() {
        assert_eq!(command_word("FOO=bar BAZ=1 bun dev"), Some("bun"));
        assert_eq!(command_word("export A=1"), None);
        assert_eq!(command_word("./run.sh"), Some("./run.sh"));
        assert_eq!(command_word("A=1"), None);
    }

    #[test]
    fn domain_and_store() {
        let d = tmpdir("store");
        std::fs::write(d.join("f"), vec![0u8; 100]).unwrap();
        let stores = vec![
            DiskStore { name: "small".into(), path: d.clone(), warn_below: Some(1000), prune: None },
            DiskStore { name: "fine".into(), path: d.clone(), warn_below: Some(10), prune: None },
            DiskStore { name: "unwatched".into(), path: d.clone(), warn_below: None, prune: None },
        ];
        let p = project(&[], "x.test", stores);
        let cs = run(inputs(Some("/usr/bin".into()), vec![p]), &FakeSys { resolving: vec![] });
        let dom = find(&cs, "domain x.test");
        assert!(!dom.ok && dom.fix.as_deref() == Some("setu setup"));
        assert!(!find(&cs, "small").ok);
        assert!(find(&cs, "fine").ok);
        assert!(!cs.iter().any(|c| c.name.contains("unwatched")));
    }

    #[test]
    fn a_store_shared_by_projects_is_checked_once() {
        let d = tmpdir("shared-store");
        std::fs::write(d.join("f"), vec![0u8; 100]).unwrap();
        let st = |w| vec![DiskStore { name: "bun-cache".into(), path: d.clone(), warn_below: Some(w), prune: None }];
        let (mut a, mut b) = (project(&[], "a.test", st(10)), project(&[], "b.test", st(1000)));
        a.project = "a".into();
        b.project = "b".into();
        let cs = run(inputs(Some("/usr/bin".into()), vec![a, b]), &FakeSys { resolving: vec![] });
        let checks: Vec<_> = cs.iter().filter(|c| c.name.contains("bun-cache")).collect();
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name, "store a,b/bun-cache");
        assert!(!checks[0].ok, "the strictest threshold (1000) applies");
    }
}

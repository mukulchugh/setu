//! The `env.*` commands: listing, setting, importing and revealing variables in each scope.

use super::*;

impl Daemon {
    /// Parse `scope` + `target` from a request into an env scope.
    pub fn env_scope(&self, scope: &str, target: Option<&str>) -> Result<env::Scope> {
        match scope {
            "global" => Ok(env::Scope::Global),
            "project" => {
                let p = target.ok_or_else(|| anyhow!("project scope needs a project name"))?;
                self.lock().config(p)?;
                Ok(env::Scope::Project(p.to_string()))
            }
            "profile" => {
                let t = target.ok_or_else(|| anyhow!("profile scope needs <project>/<profile>"))?;
                let (p, name) = t.split_once('/').ok_or_else(|| anyhow!("profile scope needs <project>/<profile>, got {t:?}"))?;
                self.lock().config(p)?;
                let scope = env::Scope::Profile(p.to_string(), name.to_string());
                scope.validate()?;
                Ok(scope)
            }
            "worktree" => {
                let k = self.resolve(target.ok_or_else(|| anyhow!("worktree scope needs a run"))?)?;
                Ok(env::Scope::Worktree(self.lock().state.runs[&k].spec.id.clone()))
            }
            _ => bail!("scope must be global, project, profile or worktree"),
        }
    }

    /// Names, secret flags and masked previews. Never values.
    pub fn env_list(&self, scope: &env::Scope) -> Result<Value> {
        let vars: Vec<Value> = env::read_layer(scope)?
            .into_iter()
            .map(|v| {
                let preview = if v.secret { env::mask(&v.value) } else { Some(v.value.clone()) };
                json!({ "name": v.name, "secret": v.secret, "preview": preview })
            })
            .collect();
        Ok(json!({ "scope": scope.label(), "vars": vars }))
    }

    /// How many variables each layer holds: global, each project, each worktree with any.
    /// Counts only, never names or values. The app opens on a layer that has variables and,
    /// for an empty one, says where they are. Profiles are left out; a layer that cannot be
    /// read counts as empty here (`env.list` reports its error).
    pub fn env_summary(&self) -> Value {
        let (configs, runs) = self.snapshot();
        let count = |s: &env::Scope| env::read_layer(s).map_or(0, |v| v.len());
        let projects: serde_json::Map<String, Value> =
            configs.iter().map(|c| (c.project.clone(), count(&env::Scope::Project(c.project.clone())))).filter(|(_, n)| *n > 0).map(|(k, n)| (k, n.into())).collect();
        let worktrees: serde_json::Map<String, Value> =
            runs.iter().map(|(k, r)| (k.clone(), count(&env::Scope::Worktree(r.spec.id.clone())))).filter(|(_, n)| *n > 0).map(|(k, n)| (k, n.into())).collect();
        json!({ "global": count(&env::Scope::Global), "projects": projects, "worktrees": worktrees })
    }

    /// Every name a run receives, with the layer it comes from. Secrets masked.
    pub fn env_effective(&self, wanted: &str) -> Result<Value> {
        let k = self.resolve(wanted)?;
        let rec = self.lock().state.runs.get(&k).cloned().ok_or_else(|| anyhow!("unknown run {k}"))?;
        let cfg = self.fresh_config(&rec.spec.id.project)?;
        let mut leases = self.lock().state.leases.clone();
        let spec = build_spec(&cfg, &rec.spec.worktree, &rec.spec.id.run, &mut leases)?;
        let layers: Vec<(&str, BTreeMap<String, String>, std::collections::BTreeSet<String>)> = {
            let mut out = Vec::new();
            let wt_scope = env::Scope::Worktree(spec.id.clone());
            let profile = selected_profile(&cfg.project, &env::read_layer(&wt_scope)?)?;
            for (label, scope) in [
                ("global", Some(env::Scope::Global)),
                ("project", Some(env::Scope::Project(cfg.project.clone()))),
                ("profile", profile),
                ("worktree", Some(wt_scope)),
            ] {
                let Some(scope) = scope else {
                    out.push((label, BTreeMap::new(), Default::default()));
                    continue;
                };
                let vars = env::read_layer(&scope)?;
                let secrets = vars.iter().filter(|v| v.secret).map(|v| v.name.clone()).collect();
                out.push((label, vars.into_iter().map(|v| (v.name, v.value)).collect(), secrets));
            }
            out
        };
        const COMPUTED: &[&str] = &["PORT", "SETU_PROJECT", "SETU_RUN", "SETU_URL"];
        let vars: Vec<Value> = spec
            .env
            .iter()
            .map(|(name, value)| {
                let mut sources: Vec<&str> = Vec::new();
                if layers[0].1.contains_key(name) {
                    sources.push("global");
                }
                if cfg.env.contains_key(name) {
                    sources.push("project-config");
                }
                for (label, map, _) in &layers[1..] {
                    if map.contains_key(name) {
                        sources.push(label);
                    }
                }
                if COMPUTED.contains(&name.as_str()) {
                    sources.push("computed");
                }
                let source = sources.last().copied().unwrap_or("computed");
                let secret = layers.iter().any(|(_, _, s)| s.contains(name)) || env::looks_secret(name, value);
                let preview = if secret { env::mask(value) } else { Some(value.clone()) };
                json!({ "name": name, "source": source, "overrides": &sources[..sources.len().saturating_sub(1)], "secret": secret, "preview": preview })
            })
            .collect();
        Ok(json!({ "run": k, "vars": vars }))
    }

    pub fn env_set(&self, actor: &str, client: Option<&str>, scope: &env::Scope, name: &str, value: &str, secret: Option<bool>) -> Result<Value> {
        // Selecting a profile: it must exist now, and the selection is a plain value.
        if let (env::Scope::Worktree(id), true) = (scope, name == env::PROFILE_VAR) {
            if secret == Some(true) {
                bail!("{} is a plain value: it names a profile", env::PROFILE_VAR);
            }
            selected_profile(&id.project, &[env::Var { name: name.to_string(), value: value.to_string(), secret: false }])?;
        }
        let stored_secret = env::write_var(scope, name, value, secret)?;
        env::audit(actor, "set", scope, Some(name), Some(with_client(json!({ "secret": stored_secret }), client)));
        Ok(json!({ "name": name, "secret": stored_secret, "applies": "on the next start of each affected run" }))
    }

    pub fn env_unset(&self, actor: &str, client: Option<&str>, scope: &env::Scope, name: &str) -> Result<Value> {
        let existed = env::unset_var(scope, name)?;
        env::audit(actor, "unset", scope, Some(name), Some(with_client(json!({}), client)));
        Ok(json!({ "name": name, "existed": existed }))
    }

    /// Parse a dotenv file or text inside the daemon; replies carry names only.
    #[expect(clippy::too_many_arguments, reason = "one field per API request key; a struct would only repeat them")]
    pub fn env_import(&self, actor: &str, client: Option<&str>, scope: &env::Scope, path: Option<&str>, text: Option<&str>, preview: bool, overwrite: bool) -> Result<Value> {
        let body = match (path, text) {
            (Some(p), _) => std::fs::read_to_string(p).with_context(|| format!("reading {p}"))?,
            (None, Some(t)) => t.to_string(),
            (None, None) => bail!("import needs a path or text"),
        };
        let report = env::import(scope, &body, preview, overwrite)?;
        if !preview {
            env::audit(actor, "import", scope, None, Some(with_client(json!({ "names": report.imported }), client)));
        }
        Ok(serde_json::to_value(report)?)
    }

    /// The only call that returns a value. Never allowed for MCP; always audited.
    pub fn env_reveal(&self, actor: &str, scope: &env::Scope, name: &str) -> Result<Value> {
        if actor == "mcp" {
            bail!("reveal is not available to agents; ask the user to run `setu env reveal` themselves");
        }
        let value = env::get_value(scope, name)?.ok_or_else(|| anyhow!("{name} is not set in this layer"))?;
        env::audit(actor, "reveal", scope, Some(name), None);
        Ok(json!({ "name": name, "value": value }))
    }
}

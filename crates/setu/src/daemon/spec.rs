//! Building a run's spec: its env layers (global, project, profile, worktree) and its leased ports,
//! reclaiming idle leases when the port range is full.

use super::*;

/// The env layers a run's spec is built from, read from disk (blocking; never call under the state lock).
pub(super) struct Layers {
    pub(super) global: BTreeMap<String, String>,
    pub(super) project: Vec<env::Var>,
    /// The profile the worktree selects with `SETU_PROFILE`, if any.
    pub(super) profile: Vec<env::Var>,
    pub(super) worktree: Vec<env::Var>,
}

impl Layers {
    /// The project layer with the profile's variables on top: what sits below the worktree layer.
    fn project_and_profile(&self) -> Vec<env::Var> {
        let mut merged: BTreeMap<&str, &env::Var> = self.project.iter().map(|v| (v.name.as_str(), v)).collect();
        for v in &self.profile {
            merged.insert(v.name.as_str(), v);
        }
        merged.into_values().map(|v| env::Var { name: v.name.clone(), value: v.value.clone(), secret: v.secret }).collect()
    }
}

/// The profile a worktree layer selects, checked to exist: a run never starts quietly without
/// the env it asked for.
pub(super) fn selected_profile(project: &str, worktree: &[env::Var]) -> Result<Option<env::Scope>> {
    let Some(v) = worktree.iter().find(|v| v.name == env::PROFILE_VAR) else { return Ok(None) };
    let scope = env::Scope::Profile(project.to_string(), v.value.clone());
    scope.validate()?;
    let (plain, secrets) = scope.paths();
    if !plain.exists() && !secrets.exists() {
        bail!("this worktree uses env profile {:?}, which has no variables. Create it with `setu env set profile {project}/{} NAME=value`, or stop using it with `setu env use <run> none`", v.value, v.value);
    }
    Ok(Some(scope))
}

pub(super) fn read_layers(project: &str, id: &RunId) -> Result<Layers> {
    let worktree = env::read_layer(&env::Scope::Worktree(id.clone()))?;
    let profile = match selected_profile(project, &worktree)? {
        Some(scope) => env::read_layer(&scope)?,
        None => vec![],
    };
    Ok(Layers {
        global: env::layer_map(&env::Scope::Global)?,
        project: env::read_layer(&env::Scope::Project(project.to_string()))?,
        profile,
        worktree,
    })
}

/// Build the RunSpec fresh, so env and config edits apply on every start.
pub(super) fn build_spec(cfg: &ProjectConfig, worktree: &Path, run: &str, leases: &mut BTreeMap<String, BTreeMap<String, u16>>) -> Result<RunSpec> {
    let id = RunId { project: cfg.project.clone(), run: run.to_string() };
    let layers = read_layers(&cfg.project, &id)?;
    build_spec_with(cfg, worktree, run, leases, &layers)
}

/// How many idle runs give back their ports at once when the range is full.
pub(super) const RECLAIM_BATCH: usize = 20;

/// `build_spec_with`, and when every port is taken, reclaim the leases of the longest-idle stopped
/// runs (never `keep`, never a run that is up or has processes) and try once more. A reclaimed run
/// gets ports again the next time it starts; its URL is by name, so it does not change.
pub(super) fn build_spec_reclaiming(inner: &Inner, cfg: &ProjectConfig, worktree: &Path, run: &str, leases: &mut BTreeMap<String, BTreeMap<String, u16>>, layers: &Layers) -> Result<RunSpec> {
    match build_spec_with(cfg, worktree, run, leases, layers) {
        Err(e) if e.downcast_ref::<ports::PortsExhausted>().is_some() => {
            let keep = format!("{}/{run}", cfg.project);
            let freed = reclaim_idle_leases(&inner.state.runs, leases, &keep, RECLAIM_BATCH);
            if freed.is_empty() {
                return Err(e.context("every run holding ports is up; stop one, or `setu rm` a worktree you no longer need"));
            }
            eprintln!("setu: the port range was full; reclaimed the ports of {} idle runs: {}", freed.len(), freed.join(", "));
            build_spec_with(cfg, worktree, run, leases, layers)
        }
        r => r,
    }
}

/// Drop the leases of up to `max` idle runs, longest idle first (no recorded event counts as
/// oldest). Returns the run keys whose ports were freed.
pub(super) fn reclaim_idle_leases(runs: &BTreeMap<String, RunRecord>, leases: &mut BTreeMap<String, BTreeMap<String, u16>>, keep: &str, max: usize) -> Vec<String> {
    let mut idle: Vec<(Option<u64>, String)> = leases
        .keys()
        .filter(|k| k.as_str() != keep)
        .filter_map(|k| {
            let r = runs.get(k)?;
            let resting = matches!(r.status, RunStatus::Stopped | RunStatus::Crashed | RunStatus::SetupFailed) && r.procs.is_empty();
            resting.then(|| (autoremove::Events::from_record(r).last(), k.clone()))
        })
        .collect();
    idle.sort();
    let freed: Vec<String> = idle.into_iter().take(max).map(|(_, k)| k).collect();
    for k in &freed {
        leases.remove(k);
    }
    freed
}

pub(super) fn build_spec_with(cfg: &ProjectConfig, worktree: &Path, run: &str, leases: &mut BTreeMap<String, BTreeMap<String, u16>>, layers: &Layers) -> Result<RunSpec> {
    let id = RunId { project: cfg.project.clone(), run: run.to_string() };
    let k = key(&id);
    let lease = ports::lease(leases, &k, &cfg.ports, ports::port_free)?;
    leases.insert(k, lease.clone());
    // Layers: global < project config [env] < project layer < profile < worktree layer < computed.
    // Plain layer values may use {templates}; secret values are literal data and are never
    // rendered, so braces in a secret survive and cannot leak through a template error (review #10).
    let mut layered = cfg.clone();
    let below_worktree = layers.project_and_profile();
    for v in below_worktree.iter().filter(|v| !v.secret) {
        layered.env.insert(v.name.clone(), v.value.clone());
    }
    let worktree_plain: BTreeMap<String, String> = layers.worktree.iter().filter(|v| !v.secret).map(|v| (v.name.clone(), v.value.clone())).collect();
    let mut spec = config::resolve_run(&layered, worktree, run, &lease, &layers.global, &worktree_plain)?;
    let web = spec.web_port;
    let is_computed = |name: &str| matches!(name, "SETU_PROJECT" | "SETU_RUN" | "SETU_URL") || (name == "PORT" && web.is_some());
    for v in below_worktree.iter().filter(|v| v.secret) {
        if !layers.worktree.iter().any(|w| w.name == v.name) && !is_computed(&v.name) {
            spec.env.insert(v.name.clone(), v.value.clone());
        }
    }
    for v in layers.worktree.iter().filter(|v| v.secret) {
        if !is_computed(&v.name) {
            spec.env.insert(v.name.clone(), v.value.clone());
        }
    }
    Ok(spec)
}

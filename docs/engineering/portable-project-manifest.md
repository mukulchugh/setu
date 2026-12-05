# Portable project configuration: incremental design

Status: phased design. The Linux/cloud follow-up implements a limited schema-1 **explicit
snapshot importer**, documented in [cloud mode](cloud-mode.md). That is not this complete
proposal: automatic manifest following, runtime digest/trust revocation, recipe expansion
and enforcement of required environment names remain unimplemented. Runtime commands still
come from local registration TOML. Owner of the implemented subset: Codex cloud; remaining
implementation ownership is unassigned.

## Verified current behavior

At upstream `cc099385580e703ea05a376d0921a95ef929f6ce` (v0.1.15), a global Setu binary
can manage unrelated projects. `paths::config_dir` and `globalcfg::GlobalConfig::load`
load host policy from `~/.config/setu/config.toml`. `config::load_all` reads TOML files
from `~/.config/setu/projects/`; `load_project` parses the runtime project schema and
merges named recipes, with explicit project keys winning. `SETU_HOME` relocates these
locations for isolated tests. Project registration currently contains the repository's
machine-specific path alongside ports, processes, environment layers and worktree settings.

The runtime loader does not read checked-in `.setu.json`. The parent session reports
Quivly staging's file contains `managedBy`, `repo`, `portal`, `install` and `docs` only;
this is metadata, not the runtime project's source of commands. Quivly itself was not
read or changed by this cloud task.

## Proposed source and precedence

Introduce a documented, versioned `setu.project.toml` at the repository root as the
single portable source for named commands, named sidecars, logical ports, required
environment variable names, recipe names, and relative worktree defaults. Use a distinct
filename so existing `.setu.json` metadata is not silently reinterpreted as executable
configuration. Reject unknown schema versions and unknown fields with useful diagnostics.

Proposed future shape (illustrative, **not accepted by v0.1.15 or the limited importer**;
the current supported subset is in the cloud guide):

```toml
schema_version = 1
name = "example"
recipes = []

[commands.check]
run = "./scripts/check"

[procs.web]
run = "./scripts/dev --port {port.web}"
port = "web"

[ports.web]

[environment]
required = ["SERVICE_TOKEN"] # names only, values supplied locally
```

Precedence: built-in recipe defaults → checked-in project defaults → explicit local
project overrides. Host policy is a separate namespace, not a merge layer writable by
the repository. The local registration binds a stable project identity to an absolute
checkout/repository path and optional machine domain, port assignments and lower resource
limits. A local override can restrict concurrency or disable a command. It cannot use
a repo's defaults to raise a host-wide limit. Display effective settings with provenance
so a user can see exactly which source supplied a command or path.

Secrets stay in existing local environment layers / secret providers. The manifest
contains required variable names or references only; never token values, expanded secret
strings, or machine-specific home paths. Validate portable paths as repository-relative;
reject absolute paths and traversal outside the declared root for link/copy/exclude inputs.

## Trust boundary

Cloning, inspecting, detecting a manifest, `doctor`, and showing a configuration never
run its commands, setup hooks, installers, sidecars or supplied plugins. Registration
offers a review of concrete commands and sidecars; explicit opt-in records the reviewed
executable configuration digest locally for that repo identity. A changed command,
sidecar, recipe expansion, setup step, executable environment input or dependency target
invalidates the opt-in. Branch changes are re-evaluated against that digest. No trust
setting is stored in Git, inherited from another repo, or silently granted by discovery.
Changes to adoption/scratch patterns, exclusions or disk-clean declarations also need
local review before those lifecycle settings become active; executable-command trust
alone cannot authorize a change to what background cleanup may consider disposable.

Repository data cannot enable automatic removal, change daily caps, grace, archive
retention, global disk cleanup, heavy-job limits or host DNS/service installation.
Side effects in recipes require the same review as handwritten commands. Manifest
commands execute only through an explicit requested action after trust is established;
background startup cannot become an execution bypass.

## Sequenced delivery and acceptance

1. Land the cleanup/cancellation and heavy admission fixes and qualify them on macOS.
2. Add a parse/validate/effective-config command that performs no execution. Test version
   failures, duplicate identities, path containment, provenance and forbidden global keys.
3. Add explicit registration/trust for portable manifests and local bindings. Preserve
   old runtime TOML registration unchanged, and provide a preview-only migration/export
   command that excludes secret values and host policy.
4. Gate existing startup/install/sidecar paths on reviewed configuration. Test that edited
   manifests, recipes, environment execution inputs and branch switches revoke execution
   trust. Verify that cloning and mere listing have no executable side effects.
5. On a fresh `HOME` and `SETU_HOME`, use two unrelated synthetic repositories, different
   commands and conflicting logical port names. With portable manifests only, cloning
   executes nothing; after separate opt-ins both run with unique URLs and local limits;
   secrets resolve locally; changing one repo cannot affect the other or host cleanup.
   Repeat with one old-style TOML registration to prove compatibility.

The first cloud sandbox verified two-project local registration and inert `.setu.json`.
The follow-up also verifies explicit schema-1 import, local overrides, two normal clones
and real Linux servers. The future automatic-following/digest-based acceptance above is
still unimplemented; it must not be reported as verified by either sandbox.

# Setu in Linux and managed cloud tasks

This is a global CLI with local, per-user or per-task state. It is not a Desktop port,
a container orchestrator, a resource reservation system, or a cross-machine coordinator.
Linux selects the foreground cloud workflow by default. macOS retains its existing
launchd/Desktop behavior; `SETU_CLOUD=1` selects the foreground workflow explicitly there,
but that combination has not been qualified by this Linux session.

## Clean host and task lifetime

Build with Rust and Git available (`cargo build --release --locked`). Install the single
binary in a directory on the operator's PATH, for example `~/.local/bin/setu`. Commands
needed by a project are supplied by that project's config, not hard-coded into Setu.
GNU tar is needed for archive/restore on Linux. The e2e fixtures use Python; the product
does not require a particular project language or package manager.

```sh
export SETU_HOME=/tmp/setu-task # choose a private task directory; persist it only deliberately
setu setup --dry-run
setu setup
# Edit $SETU_HOME/config/config.toml for this task's proxy port and [heavy] limits.
setu daemon
```

`setup` creates local settings only, preserves existing settings, and starts no service.
It never installs a GUI, writes resolver files, invokes sudo, or captures a login-shell
PATH. The daemon inherits the task's PATH; an explicit local PATH remains supported.
No daemon autostart is attempted if a CLI command finds no socket. The error names
`setu daemon` and the task supervisor/second-terminal fallback.

Run the daemon as a foreground task in a supervisor or another terminal. SIGINT/SIGTERM
stops the servers that this daemon started, using their recorded process incarnations.
External servers are not owned by Setu merely because their port is visible. SIGKILL
cannot run shutdown code: use a supervisor that reaps the whole task/PID namespace.
Do not assume ephemeral containers, their sockets, or their state will survive a task.

The cloud proxy binds loopback, defaults to unprivileged port 7777, and respects a local
`proxy_port`. It does not start a DNS service or self-update via Homebrew. On Linux,
defaults are XDG config/state paths; a pre-existing legacy Linux `setu.db` is retained at
its old Library path, with its old `~/.config/setu` project/env registrations and
`~/Library/Logs/Setu` history retained as one coherent installation, even when XDG config
is set. Fresh Linux installations use XDG paths. `SETU_HOME` overrides all paths. macOS paths
and default service behavior are unchanged.

## Versioned project settings: implemented subset

Commit `setu.project.toml` to each repository. This file is distinct from historical
`.setu.json` metadata, which remains inert. Schema 1 is an **explicit snapshot importer**,
not automatic manifest following or the complete [portable-manifest proposal](portable-project-manifest.md).

```toml
schema_version = 1
name = "example"

[environment]
required = ["SERVICE_TOKEN"] # names only; informational, not startup enforcement yet

[ports.web]

[procs.web]
run = "./scripts/dev --port {port.web}"
port = "web"

[[disk.item]]
name = "output"
kind = "output"
paths = [".cache"]
clean_after = "7d"
```

```sh
setu project inspect /workspace/example
setu project import /workspace/example --trust --overrides /tmp/example-local.toml
setu new example feature/one --start
setu ls
setu url example/feature-one --direct
setu claim example/feature-one --as my-session
setu release example/feature-one --as my-session
setu down example/feature-one
```

Inspection and import execute no setup command, installer or sidecar. Import requires
`--trust`, including when no executable is declared: it also authorizes the reviewed
project's lifecycle declarations. Existing registration needs `--trust --replace` to
change. Import produces standard host-local runtime TOML. Repo edits alone never update
that snapshot; explicitly inspect and re-import them. The current implementation does
not pin script contents to commits or implement digest-based runtime trust revocation.

Normal clones and standard `.git` metadata work alongside the existing bare-repo layout.
For a normal clone, new worktrees live in a sibling `<checkout>.setu-worktrees/` directory;
the original checkout remains the protected `main` run. Custom/separate metadata layouts
need qualification; do not infer support from a successful standard-clone test.

Supported portable keys: `schema_version`, `name`, `ports`, `procs` (relative cwd),
`setup`, `disk.item`, `worktree` (`base`, `link`, `copy`, `exclude`), and required environment
**names**. Automatic recipe/preset expansion is deliberately absent from schema 1, so
the inspected commands are complete. Auto-install of missing dependencies is disabled
in imported snapshots; explicit setup steps remain available after import and a `new`
action. Unknown versions/fields fail, without echoing TOML value excerpts.

Local overrides must live outside the checkout. Supported keys are `domain`, `idle`,
`max_running`, and `[worktree] min_free`; they override portable defaults. For example:

```toml
max_running = 1
idle = "30m"
[worktree]
min_free = "1GiB"
```

Repo input cannot set `repo` paths, global heavy limits, proxy/DNS settings, automatic
removal enablement/caps/grace, global updates, adoption/scratch patterns, or secret env
values. Project-specific ignored output declarations are included in the explicit trust
review; they do not bypass cleanup guards. Host policy stays in local `config.toml`.

Supply secrets through existing local `setu env` layers, never Git. Files and raw logs
are private local files (not an encrypted OS vault). The DB and public log API contain
no secret values. CLI logs now use that same redacted API and fail if redaction evidence
is unreadable; they no longer tail raw files. Follow starts with up to 100 complete lines,
then uses validated byte cursors: repeated lines and append bursts are drained without
content deduplication. Each response rechecks current and historical secrets, including
empty polls. Partial lines are withheld until newline; a multiline secret value is
redacted whole and line by line, so a batch boundary inside it leaks nothing. Replies read at most 256 KiB across at most 64 proc logs; a line exceeding that
bound refuses output. Rotation, removal and observed truncation report explicit gaps or
resets; overwritten bytes cannot be recovered and a reset may replay the current file.
This is append-follow qualification, not lossless rotation/rewrite capture. Raw private
files must not be shared. Normal snapshot logs remain a separate bounded-tail interface.

## Networking and job scope

Default domains use `<project>.localhost`. A platform resolver/browser may support those
names, but no local-DNS installation is assumed. `setu url <run> --direct` gives the
leased `127.0.0.1` web port. To exercise the proxy without DNS, send the routed hostname
in a Host header to the loopback proxy. Direct access bypasses the proxy's on-demand
startup behavior: explicitly start the run first. Cloud access from another device
needs the provider's authenticated port forwarding/proxy arrangement; Setu installs none.

Linux `heavy` reads host MemAvailable constrained by every visible cgroup v2 memory limit,
including parent headroom. Its level is capacity-derived (<10% critical, <30% warning),
with optional PSI making it more conservative; it is not Darwin pressure telemetry.
Missing/unresolvable v2 evidence, v1-only cgroups, or unknown memory keep additional jobs
waiting; a lone job can run. Use local `slots = 1` as the supported fallback. Readable
process totals are RSS and may double-count shared pages. Memory is checked, not reserved;
CPU quotas and other users' future allocations are not controlled by this gate.

Locks and claims coordinate only processes sharing the same state/slot directory and
filesystem semantics. Separate `SETU_HOME` roots, containers, users and hosts are separate
coordination domains. There is no cross-machine locking or distributed resource budget.

## Fail-safe cleanup and its supported fallback

`disk`, `disk clean` preview, explicit cleanup plans and refusal reporting work on Linux.
Linux destructive guards require a complete readable process/cwd scan in the current PID
namespace, along with the existing dirty/unpushed/fresh-fetch/claim/main/pin/state guards.
Uninspected live PIDs, missing/unidentified/filtered procfs, a mismatched `/proc/self`
PID view, or unknown identity keep files. Matching UIDs alone do not establish permission. `--force` and
`--include-unmanaged` cannot override this. Unreadable evidence is not an empty process
table, not a successful preview, and not permission to delete.

This managed Codex container denies some live-PID cwd reads and disallows creating a
private user/PID namespace directly (`/proc/self/uid_map` is read-only). On the managed
host, cleanup is **blocked**,
and `doctor`, preview and apply expose the reason. A refused removal must not leave a
pending record that prevents normal work from restarting.

The already available rootless Docker runtime provided a supported separate native Linux
verification scope: Ubuntu 24.04, UID 1000, private PID namespace and writable private
fixture layer, read-only test inputs, network disabled, no privileged/host-PID flags.
The global CLI completed real preview and cleanup against two disposable repos there.
This does not qualify arbitrary multi-user Linux hosts, which may also deny live cwd reads.

Use a dedicated, fully inspectable PID namespace **with a private workspace** on a
qualified Linux host, or preserve the files for a qualified host. A namespace cannot
prove activity by another container/host on a shared volume. WSL additionally cannot
inspect Windows-host writers; destructive cleanup is refused until that adapter is
qualified. There is no bypass flag for missing process coverage.

Run `python3 crates/setu/e2e/linux-cloud-e2e.py /absolute/path/to/setu` to get receipts for
two unrelated clones, real managed HTTP servers, claims, secrets, actual memory readings,
preview/apply, and foreground termination. Its cleanup receipt explicitly distinguishes
`BLOCKED` from `VERIFIED`; it never relabels unavailable coverage as a passed deletion.

# Setu: notes for agents working in this repo

- **Rust daemon and CLI:** `crates/setu` (one crate, binary `setu`). `src/daemon.rs` holds the daemon's state, registration, routing and `run()`; its commands live in `src/daemon/` (lifecycle, env, logs, disk, worktrees, auto-removal, run specs) as further `impl Daemon` blocks, tests in `daemon/tests.rs`. `src/worktree.rs` re-exports `src/worktree/` (exec, names and trash, create, guards, archive, rm, restore), so callers keep using `worktree::…`. launchd runs the daemon as `Interactive`; its own chores run at background priority through `src/prio.rs` (`prio::spawn`/`spawn_blocking` for the chore, `prio::follow` for threads it starts, `prio::lower_child` for processes, which do not inherit a thread's priority).
- **Settings:** `src/settings.rs` holds one table of every `config.toml` key (kind, default, bounds, label, whether it needs a restart). `settings.get`/`settings.set` and Setu.app's Settings window render from it, and code reads tunables through its accessors, which re-read the file when it changes. Agents (actor `mcp`) cannot write settings.
- **macOS app:** `apps/setu-swift` (SwiftUI, a thin client over the daemon socket).
- **Design and evidence:** `docs/slices/`.
- **Old JS Setu:** tagged `v1-final`.
- **Recipes:** `crates/setu/recipes/*.toml`. Setu's Rust code names no third-party dev tool (a test enforces it); what a stack needs (ports, env, procs, detection) is a recipe. Adding one is adding a file. Users override by name in `<config dir>/recipes/`. Project configs name recipes (`recipes = [...]`) and `config.rs` merges them at load (project keys win); `import-v1` writes the line, it does not paste the recipe. `setu app` (`src/app.rs`) installs the bundled Setu.app into `~/Applications`.
- **One-command install:** `brew install mukulchugh/tap/setu && setu`. Bare `setu` and any daemon command run the first-run setup (`src/onboard.rs`, over `setup.rs`'s plan/apply and `app.rs`); `doctor`, `mcp`, `migrate`, `setup --dry-run|--undo`, `recipes`, `path`, `app` and `import-v1` (without `--apply`) never auto-install (`needs_daemon` in `cli.rs`). Upgrades: the daemon re-executes via launchd when its Homebrew binary is replaced (`src/selfupdate.rs`, exit code 75, so the plist's `KeepAlive` `SuccessfulExit=false` restarts it) and updates `~/Applications/Setu.app` when the app is not running (`app::auto_update`). While it runs, the app asks for `app.restart` and quits; the daemon waits for it, replaces it and opens it again (`app::restart_into_update`, `daemon/app_cmds.rs`; `SETU_APP_OPEN` replaces `open` in tests). Tests use `SETU_MAINTENANCE_SECS`, `SETU_RESTART_WATCH` and `SETU_APP_SOURCE`; `crates/setu/e2e/onecmd-e2e.sh` covers the flow, `app-update-e2e.sh` the restart.

## Build and test
- One worktree per lane: `setu new setu <branch> --from origin/main`. Build in that worktree's own `target/`, which the rust-cargo preset cleans a week after the lane goes idle. Never point `CARGO_TARGET_DIR` at a shared checkout; per-lane dirs there are invisible to Setu and once grew to 38 GB.
- `cargo test`: unit and integration. It must stay at zero warnings.
- `scripts/lint.sh`: clippy on both builds (default and `inspect-only`). It fails on `unwrap`, `expect`, `panic!` and similar in non-test code, because the release build aborts on panic and that stops every run. Return an error instead; a real invariant gets `#[expect(clippy::…, reason = "…")]`. Fix its warnings too. `release.sh` runs it.
- `crates/setu/e2e/*-e2e.sh <binary>`: each script runs in its own HOME and SETU_HOME, on non-80 ports.
- `scripts/test-loop.sh [runs] [e2e-script ...]`: runs `cargo test` and the named e2e scripts several times and lists every test that failed even once. `LOAD=4` adds busy CPU workers. Run it before merging changes to processes, locks or timing. A fixture that waits must not fail while it waits: under `set -euo pipefail`, `x=$(cmd | head -1)` ends the script when `cmd` finds nothing yet.
- `scripts/test-cutover-sandbox.sh <binary>`: `setu migrate` run and rollback in a fake home.
- `scripts/test-swift.sh`: the app tests. They work with Command Line Tools only.
- `scripts/release.sh <version> [--publish]`: releases are built and published from this Mac. There is no CI on purpose.

## Rules
- The daemon is the only writer of state (`setu.db`, a Turso database). The CLI, the app and MCP all go through the socket.
- Never launch Setu.app or GUI apps to check UI. The app is tested against daemon-reply fixtures.
- Tests clean up only processes they started, by recorded PID. Never `pkill` or `killall` by pattern.
- Secrets never enter the DB, logs, MCP replies or error messages.
- Destructive actions such as `rm`, auto-removal and disk clean re-prove their guards right before acting, and refuse when they can't.
- Live use on a real machine: run `setu doctor` first. To deploy a new binary, `mv` it into place, then `launchctl kickstart -k gui/$UID/dev.setu.daemon`. Dev servers survive this.

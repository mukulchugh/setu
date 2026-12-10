<p align="center"><img src="brand/icon/setu-icon-1024.png" width="128" alt="Setu"></p>

# Setu

For Linux desktops, servers and managed cloud tasks, see the [foreground cloud workflow](docs/engineering/cloud-mode.md): local setup, explicit versioned-project import, real Linux process supervision and container-aware memory admission. Cleanup refuses missing process evidence. The [platform matrix](docs/engineering/platform-matrix.md) separates verified outcomes, fallbacks and gaps across macOS, Linux, Windows native and WSL; full parity is not yet implemented.

Run every git worktree's app and its workers side by side, each at its own local URL. Setu runs on your development machine or Linux task, with local state for that instance. The Mac installation includes Desktop integration; Linux uses the foreground CLI workflow above.

```
http://my-feature.example.test   ->  my-feature's web app, its workers, its own ports
http://bugfix.example.test       ->  another branch, running at the same time
http://myapp.example.test        ->  main
```

Open a worktree's URL and Setu starts it. If dependencies are missing, it installs them from the lockfile first. When the worktree goes idle, Setu stops it again. A single small background service does the routing, process supervision, env and disk bookkeeping. A native macOS app and an MCP server for AI agents sit on top of it.

- [Install](#install)
- [Quick start](#quick-start)
- [How it works](#how-it-works)
- [Project config reference](#project-config-reference)
- [Recipes](#recipes)
- [URLs and custom domains](#urls-and-custom-domains)
- [Env and secrets](#env-and-secrets)
- [Worktrees](#worktrees)
- [Disk](#disk)
- [Setu.app](#setuapp)
- [AI agents (MCP)](#ai-agents-mcp)
- [Command reference](#command-reference)
- [Global config](#global-config)
- [Moving from the old Setu](#moving-from-the-old-setu)
- [Troubleshooting](#troubleshooting)
- [Development](#development)

## Install

You need macOS 26 or later (Apple silicon or Intel) and [Homebrew](https://brew.sh).

```bash
brew install mukulchugh/tap/setu && setu
```

The first `setu` sets everything up without asking: it captures your shell PATH, starts the Setu service at login, installs Setu.app into `~/Applications`, and runs `setu doctor`, then prints what to do next. The only step that can need `sudo` is writing `/etc/resolver/<domain>` for a custom domain; in a terminal you get one normal password prompt, and without a terminal Setu skips it and prints the exact command.

**Upgrades are automatic.** Once a day a Homebrew-installed Setu runs `brew update` and `brew upgrade setu` itself (turn it off with `[update] auto = false`). After any upgrade, by Setu or by hand, the service notices its binary changed and restarts itself within a minute (running dev servers keep running), and Setu.app offers **Restart to Update** in its menu. With no Setu window open it restarts into the new version by itself (turn that off with `[update] restart_app = false`), and a closed app is updated before its next launch. **Check for Updates** in the app's menu runs the upgrade now.

You can also run the steps yourself: `setu setup` shows its plan and asks first (`--dry-run` only shows it, `--yes` skips the question, `--undo` reverses it; the app is left in place, `setu app uninstall` removes it). Any command that needs the service, like `setu ls`, sets Setu up the first time or restarts the service if it is down. `setu doctor`, `setu mcp` and `setu migrate` never install anything: an AI agent that finds Setu not running is told to ask you to run `setu` once.

**Without Homebrew:**
1. Download `setu-universal-apple-darwin.tar.xz` from [Releases](../../releases). It holds one `setu` for any Mac, plus Setu.app.
2. Put `setu` on your PATH and run `setu`.
3. If you open a downloaded Setu.app directly, macOS says it "is damaged". That happens because the app is signed for local use rather than with a paid Apple Developer ID, and the browser marks the download. Clear the mark once with `xattr -dr com.apple.quarantine Setu.app`, or let `setu app` install it, which does that for you.

Homebrew installs never show this message.

## Quick start

1. **Keep repos as bare clones with worktrees next to them**, the layout Setu expects:

   ```
   ~/workspace/myapp.git/       bare repo
   ~/workspace/myapp/main/      main worktree
   ~/workspace/myapp/<branch>/  one folder per branch
   ```

2. **Describe the project once** in `~/.config/setu/projects/myapp.toml`:

   ```toml
   project = "myapp"
   repo    = "~/workspace/myapp.git"
   domain  = "example.test"            # or "localhost" for zero DNS setup
   recipes = ["next-env"]              # optional, see Recipes

   [procs.web]
   run  = "bun dev"                    # anything that listens on $PORT
   port = "web"

   [ports]
   web = {}
   ```

3. **Work:**

   ```bash
   setu new myapp feat/login          # worktree off the base branch, deps installed, env linked
   open http://feat-login.example.test
   setu ls                            # every run: status, real memory, URL
   setu logs -f                       # follow the current worktree's processes
   ```

Already have worktrees? Run `setu adopt <path>`. It registers the worktree without changing anything in it.

## How it works

- **The daemon** (`setu daemon`, started at login by the LaunchAgent `dev.setu.daemon`) is the only process that holds state. The CLI, the app and MCP all talk to it over a Unix socket.
- **Runs.** Each worktree is a run, named after its branch (slashes become dashes). It gets its own leased ports, one per name in `[ports]`, which stay with the run for its whole life.
- **The proxy** listens on port 80 (IPv4 and IPv6). It answers only requests from your own machine, and routes by hostname to the run's `web` port, websockets included, so hot reload works. If port 80 is taken, it falls back to 7777 and `setu doctor` says why.
- **On demand.** Opening the URL of a stopped run starts it. Browsers see a "Starting…" page (or "Installing dependencies…") that refreshes on its own. After `idle` minutes without requests, the run is stopped.
- **Processes** run in their own process groups. Setu proves they're its own (pid plus start time) before it ever signals them. A daemon restart or upgrade leaves dev servers running, and the next daemon adopts them.
- **State** lives in one database at `~/Library/Application Support/Setu/setu.db` (Turso). Logs are in `~/Library/Logs/Setu/<project>/<run>/<proc>.log`. Config is in `~/.config/setu/`.

## Project config reference

`~/.config/setu/projects/<project>.toml`:

```toml
project     = "myapp"                     # letters, digits, dashes
repo        = "~/workspace/myapp.git"     # the bare repo; worktrees are in ~/workspace/myapp/
domain      = "example.test"              # runs are <run>.example.test; main is myapp.example.test
aliases     = ["app.example.test"]        # extra names for the main run
recipes     = ["trigger", "inngest"]      # see Recipes
preset      = "auto"                      # stack presets: "auto" (read from the default branch's files), a name, or a list
idle        = "30m"                       # stop a run after this long without requests (default 30m)
max_running = 3                           # at most this many runs of this project up at once (default 3)
auto_install = true                       # reinstall missing dependencies on start (default true)

[ports]                                   # one leased port per name, per run
web = {}
worker = {}

[env]                                     # templates: see below
API_BASE = "{url}/api"
WORKER_PORT = "{port.worker}"

[procs.web]                               # the proc with port = "web" is what the URL serves
run  = "bun dev"
port = "web"

[procs.worker]
run  = "bun run worker --port {port.worker}"
cwd  = "apps/worker"                      # relative to the worktree
mise = false                              # true: run through `mise exec`
autostart = true                          # false: on-demand, see On-demand workers (default true)

[worktree]
base     = "origin/staging"               # base for `setu new` (default: origin/staging, else the default branch)
link     = ["apps/web/.env.local"]        # symlinked from main into every worktree
copy     = ["config/local.json"]          # ignored files copied from main on `setu new`
exclude  = [".toolcache"]                 # untracked tool output that never counts as unsaved work
adopt    = ["~/scratch/agents/*/task/*"]   # worktrees made outside Setu here are adopted, so cleanup covers them
scratch  = ["/tmp/merge-check-*"]        # throwaway merge checks: unpushed merges alone do not keep one
min_free = "10GiB"                        # refuse `setu new` below this much free disk

[[setup.step]]                            # run once by `setu new`; replaces the automatic install
name = "install"
run  = "bun install --frozen-lockfile"

[[disk.item]]                             # declare rebuildable output for `setu disk`
name = "build-cache"
paths = [".cache"]
clean_after = "7d"
next_to = ["package.json"]                # optional: only a path with one of these beside it counts
contains = ["CACHEDIR.TAG"]               # optional: only a path holding one of these counts
```

**Templates**, usable in `[env]` values, proc `run` lines and `cwd`:

| Variable | Value |
|---|---|
| `{url}` | the run's main URL, e.g. `http://feat-login.example.test` |
| `{host}`, `{domain}` | `feat-login.example.test`, `example.test` |
| `{project}`, `{run}` | `myapp`, `feat-login` |
| `{worktree}` | the worktree's absolute path |
| `{port.<name>}` | the run's leased port for that name |

Every proc also gets `PORT` (its `web` port), `SETU_PROJECT`, `SETU_RUN` and `SETU_URL`.

**Shared env files.** `[worktree] link` makes Setu symlink each listed file from `main` into every worktree. It does this on `setu new`, on adopt, and before every start, but only where the file is missing; an existing file is never replaced. This is the usual way to share one `.env.local`.

**Tool caches.** An editor or agent tool that drops an untracked cache file into every worktree makes each one look like it has local changes, so neither `setu rm` nor auto-removal will touch it. List such paths in `[worktree] exclude`: Setu adds them to the repo's `info/exclude`, so git ignores them, and `setu rm` archives them with the other ignored files.

**Worktrees made outside Setu.** Agents and scripts often run `git worktree add` themselves: task folders, review checkouts, merge checks in `/tmp`. Setu lists them under "unmanaged" in a plan and never touches them. Name where they live in `[worktree] adopt` and Setu adopts them at its hourly check. Adopting changes nothing inside them, and they count as idle from that moment. From then on, disk clean and `setu autoremove --plan`/`--apply` cover them with the usual guards: uncommitted changes, unpushed commits, processes inside and claims all still keep a worktree.

Patterns are absolute paths (`~/` allowed) with `*` and `?` inside a segment. The first segment must be literal, and a bare `*` segment needs two literal segments before it, so `/tmp/*` or `~/*/x` are refused.

**Scratch worktrees.** A merge check merges pushed branches into a local commit that is never pushed, so the unpushed guard would keep it forever. Name such paths in `[worktree] scratch`. They are adopted too, and once every commit on no remote is a merge, the worktree counts as done with, like a merged branch. Any commit of its own, or any uncommitted change, still keeps it.

## Recipes

Setu doesn't know any tool by name. What a stack needs, such as a background worker, extra ports, or env that follows each worktree, lives in recipes: small TOML files. A project lists the ones it wants:

```toml
recipes = ["trigger", "inngest", "workos-authkit", "nx", "next-env"]
```

When Setu loads the config, it merges each recipe's `[ports]`, `[env]` and `[procs.*]` in. **Anything you write in the project config wins.** Define `[procs.trigger]` or one `[env]` key yourself, and only that piece is replaced.

Shipped recipes:

| Recipe | What it adds |
|---|---|
| `trigger` | A Trigger.dev dev worker. It uses the CLI version the worktree's `@trigger.dev/sdk` pins, and passes `--branch <run>` only where the installed SDK supports dev branches, so every worktree gets its own Trigger branch. It also adds the worktree's `.env.local`, if present. |
| `inngest` | An Inngest dev server on its own leased port, plus its connect-gateway and gRPC ports, so several worktrees can run Inngest at once. Sets `INNGEST_DEV` and `INNGEST_BASE_URL`. Needs `brew install inngest/tap/inngest`. |
| `convex` | A Convex dev process, using your package manager. |
| `workos-authkit` | `NEXT_PUBLIC_WORKOS_REDIRECT_URI = {url}/authentication/callback`, so sign-in returns to the right worktree. |
| `nx` | `NX_DAEMON = false`; Nx's shared daemon gets confused by worktrees. |
| `next-env` | `NEXT_PUBLIC_APP_BASE_URL = {url}`. |

### On-demand workers

A proc with `autostart = false` keeps its ports and env (so the web app can still reach it) but does not start with the run. Start it when you need it:

```toml
recipes = ["inngest", "next-env", "nx", "trigger", "workos-authkit"]

[procs.trigger]                           # no `run`: the recipe supplies it, only the flag changes
autostart = false
[procs.inngest]
autostart = false
```

```bash
setu start trigger         # in a worktree; or: setu start <run> trigger
setu stop trigger          # stops that proc only, the run stays up
```

`setu ls` shows an off proc as `off`, and `setu logs <run> trigger` says so instead of failing. Starting a proc of a run that is not up is an error: start the run first. `setu restart` and on-demand starts from the browser do not start these procs. The proc that serves the URL (`port = "web"`) cannot be on-demand. A worker that crashes is reported in `setu ls` but never blocks the URL: the run is up once its web proc answers.

```bash
setu recipes ls            # shipped and your own
setu recipes show trigger  # the full recipe
```

**Your own recipes** go in `~/.config/setu/recipes/<name>.toml`. A file with the same name as a shipped recipe replaces it. The format:

```toml
name = "mailpit"
description = "Local mail catcher per worktree."

[detect]                    # used by `setu import-v1` to suggest the recipe
any_of = [{ dependency = "nodemailer" }, { file = "mailpit.yml" }, { dir = "mail" }]

[ports]
mail_ui = {}
mail_smtp = {}

[env]
SMTP_URL = "smtp://127.0.0.1:{port.mail_smtp}"

[procs.mail]
run = "mailpit --listen 127.0.0.1:{port.mail_ui} --smtp 127.0.0.1:{port.mail_smtp}"
```

Recipes can also use `{dir}` (where detection matched), `{app_dir}` (`apps/<project>` if that folder exists, else `.`), `{pm}` and `{pm_exec}` (`bunx`, `pnpm exec`, `yarn` or `npx`, from the lockfile).

## URLs and custom domains

- **Main URL.** Every run gets `http://<run>.<domain>`, and the main run gets `http://<project>.<domain>`. Port 80 means there's no port number in the URL.
- **Which domain:**
  - `localhost`: works with no setup at all.
  - `.test`: reserved for exactly this. `setu setup` points it at Setu's built-in DNS server with one resolver file.
  - `.local`: works, but macOS also uses `.local` for local-network discovery, so prefer `.test` for new projects.
- **Extra names for the main run:** the project's `aliases`.
- **Custom URLs for any run, branches included:**

  ```bash
  setu alias feat-login demo.example.test   # <run> is project/run, a run name, or . for this worktree
  setu alias ls [run]                       # `setu ls` shows +N after the URL
  setu alias rm feat-login demo.example.test
  ```

  A custom URL routes exactly like the main one. It must be unique across all runs and projects. It's kept across restarts and dropped by `setu rm`; `setu restore` doesn't bring it back. `{url}` in env stays the main URL, so an app that checks allowed origins may need the alias added there.

## Env and secrets

Env comes in layers. Later layers win:

1. **Global:** `setu env set global NAME=value`
2. **Project config `[env]`,** with recipes merged in
3. **Project:** `setu env set project myapp NAME=value`
4. **Profile,** if the worktree uses one: `setu env set profile myapp/staging NAME=value`
5. **Worktree:** `setu env set worktree myapp/feat-login NAME=value`
6. **Computed:** `PORT`, `SETU_*`

A profile is a named set of values for one project, such as `staging` or `dev`. A worktree picks one with `setu env use myapp/feat-login staging` (`none` to stop); `setu ls` shows it in brackets. A run whose profile has no values refuses to start rather than run with the wrong env. Values Setu injects take precedence over the same names in an app's own `.env` files when the app's loader keeps existing process env (Next.js does).

```bash
setu env effective feat-login                      # every var a run gets, and which layer it came from
setu env set project myapp STRIPE_KEY --secret     # prompts; the value is never echoed
setu env import project myapp .env.example --preview
setu env reveal project myapp STRIPE_KEY           # prints one value; audited
```

- **Secrets** are stored in separate `0600` files, shown masked, and redacted from logs.
- **They never reach** the database, MCP replies or error messages.
- **Change detection:** a running worktree whose env changed shows as stale in `setu ls` until it's restarted.

## Worktrees

```bash
setu new myapp feat/login [--from origin/main] [--start]
setu adopt ~/workspace/myapp/feat-login
setu cd myapp feat/login            # needs the shell function below
setu rm feat-login                  # stop, check, archive ignored files, remove; the branch is kept
setu restore feat-login             # bring it back, archived files included
setu forget feat-login              # unregister only; files untouched
```

- **`--from`:** a branch, tag or commit; Setu fetches first. A local branch name such as `main` means `origin/main` when that has everything the local branch has, because a fetch never moves the local branch. A local branch with commits of its own is used as is.
- **What `setu rm` checks before deleting:** it refuses if the worktree has uncommitted or untracked changes, unpushed commits (unless proven merged), a live process inside it, or a writer claim. Ignored files that can't be rebuilt, such as local databases, are archived first in `~/.local/share/setu/archive/`. A tool daemon the worktree left behind (a detached process running a script from the worktree's own `node_modules`, such as an Nx daemon) is stopped rather than counted as a live process.
- **Writer claims.** `setu claim <run>` tells other agents and Setu that you're editing this worktree. While it's held, removal, restart from another actor, and disk cleaning are refused. `setu release` drops it, and a claim whose process has died is considered stale.
- **Auto-removal** is off by default. Turn it on in the [global config](#global-config) and Setu removes worktrees that are proven merged, or that are clean, fully pushed and idle past `idle_after`. It waits out a grace period and removes at most `daily_cap` a day. Each candidate is shown in `setu ls` and the app before removal, and pinning it keeps it. Anything with local changes or unpushed work is never removed automatically.

  Each hourly check or `setu autoremove` invocation walks the worktrees from where the last one stopped, for up to 30 minutes including removals. Progress is saved between calls and daemon restarts; the CLI reports how much remains in the pass. Because the walk continues where it stopped, the daily cap is shared out in turn rather than spent on the same worktrees each day. Reaching the cap stops eligibility checks until the next local day, and `setu history` records it once that day (`autoremove-capped`). Unvisited or interrupted worktrees stay in place, and every removal still re-proves the guards. A removal already underway can outlast the budget while it finishes safely; another evaluation cannot overlap it. Dry runs report a batch without advancing the saved cursor, and count their own would-removes against the cap.
- **Approved removal** works with auto-removal on or off. `setu autoremove --plan` applies the same rules, lists every worktree that is safe to remove now with the reason, lists what it keeps and why, and saves the list under a short id. `setu autoremove --apply <id>` then removes exactly that list, within a day. Each worktree is checked again first: one used, moved to a new commit, pinned or changed since the plan is kept. Your approval stands in for the grace period and the daily cap. Over MCP an agent can make a plan but not apply one; applying is a CLI command for you. The plan also lists worktrees of the same repo that Setu does not manage (made with `git worktree add` or another tool), which Setu never removes; `setu adopt <path>` brings one under management.
  Apply prints progress as worktrees are checked. Ctrl-C detaches the CLI, and `setu autoremove --status <id>` shows the saved decisions and observed changes to free space on Setu's state volume and to archive usage. `setu autoremove --cancel <id>` lets the current removal finish safely before stopping the batch.
- **`setu cd`** needs a small shell function in `~/.zshrc`:

  ```bash
  setu() { if [ "$1" = "cd" ]; then cd "$(command setu path "$2" "$3")" || return; else command setu "$@"; fi; }
  ```

## Disk

```bash
setu disk                 # what each worktree really costs (APFS clones counted once)
setu disk --worktrees     # also each worktree's own files, which only removing it frees (slow)
setu disk --outside ~/scratch/benchmarks  # measure an explicit directory outside the worktrees
setu disk clean           # preview what can go
setu disk clean --apply   # delete it, and report the space actually freed
setu disk clean --now --apply          # free space now: skip the clean_after wait
setu disk clean --now --deps --apply   # ...and dependencies too (reinstalled on the next start)
```

**Free space now** (`--now`, and the bolt button in the app's Disk pane and the menu bar popover) drops the wait: every declared item in every worktree that isn't running, claimed or in use goes at once, including worktrees Setu never ran. Dependencies go only with `--deps` ("Also Remove Dependencies" in the app). The same safety checks apply.

Only declared, rebuildable items are ever deleted: build output and caches from the stack presets or your `[[disk.item]]`, in stopped worktrees past their `clean_after`. Tracked files, dependencies and anything behind a symlink are never touched. An item with `next_to` or `contains` covers only the paths whose marker is there, so a JavaScript project's `dist`, `build`, `.turbo` and `.nx` (the `js-build` preset) are cleaned only beside the `package.json` or `nx.json` that builds them, and only when git ignores them. `setu rm` uses the same rule: a path an item covers is not archived, anything else ignored is. The `next` preset covers a production build's `.next/server`, `.next/static`, `.next/standalone` and `.next/types` where `next build` left its `BUILD_ID`.

`setu disk` lists unregistered Git worktrees, missing registered paths, and archive usage. It reads project cleanup policy from disk on each run. Declare only output that can be reproduced. If a directory mixes a rebuildable index with historical records, leave the directory undeclared or declare only its separate rebuildable subdirectories.

Shared stores such as Bun's install cache are watched and never cleaned automatically. `setu disk` shows each store's size and, beside it, how much of it is not shared with any worktree: what deleting it would free now.

A store that declares `prune` can be pruned on request. The Bun preset's `bun-cache` declares `prune = "bun-lockfiles"`:

```bash
setu disk prune bun-cache           # preview: what would go and why the rest stays
setu disk prune bun-cache --apply   # remove it, and report the space actually freed
```

It removes package versions that no `bun.lock` in any worktree of any project using the store names, and that nothing wrote in the last 7 days. Worktrees hold their own copies, so nothing installed breaks; a later install downloads a removed version again if it needs it. It refuses while a Bun install (`bun install`, `add`, `x`, `bunx`, ...) is running, if any lockfile cannot be read, or if a worktree has only a binary `bun.lockb`. It re-checks each version right before removing it, removes the cache's index link before the package directory, and never follows a symlink. Projects Setu does not manage are not consulted, so a version only they use can go once it is a week old; their next install fetches it again.

## Setu.app

A menu bar app for macOS 26 with four sections:

- **Runs:** start, stop, open, logs, claims, removal candidates.
- **Environments:** edit every layer; secrets are masked.
- **Disk:** see and free space.
- **Config:** setup and doctor.

It's a thin client of the background service and uses the installed `setu`. `setu app` installs or updates it, `setu app path` compares the bundled and installed versions, and `setu app uninstall` removes it. `setu app` refuses to replace a running app; the app restarts itself into an update when you choose Restart to Update.

## AI agents (MCP)

`setu mcp` is an MCP server over stdio with 23 tools:

- **Runs:** list, start, stop, restart, url, logs, and custom URL add, remove and list.
- **Env:** list, effective, set, unset, import. There is no reveal tool.
- **Disk:** report, clean.
- **Worktrees:** new, adopt, remove, claim, release, claims, removal candidates.

Secret values are never returned. Add it to your agent:

```bash
claude mcp add setu -- setu mcp                                    # Claude Code
printf '[mcp_servers.setu]\ncommand = "setu"\nargs = ["mcp"]\n' >> ~/.codex/config.toml   # Codex
```

In Cursor's `~/.cursor/mcp.json`: `"setu": { "command": "setu", "args": ["mcp"] }`.

## Memory

Many dev servers, type checks, test gates and agent sessions on one machine run out of memory long before any one of them is big. Two commands help:

```bash
setu mem                       # memory per agent session (with everything it started), git checkout and app
setu heavy -- bun run check    # run a heavy job in a machine-wide slot
setu heavy                     # the slots in use, and whether a second job would wait now
```

`setu heavy` lets at most `[heavy] slots` jobs run at once across every terminal and agent session (default 2). A job that would run alone always starts. A job that would run next to another waits until macOS reports normal memory pressure and at least `min_free_percent` of memory free, then starts. It prints why it waits and who holds the slots, and gives up after `wait_max`. A `setu heavy` inside a heavy job runs straight away, so a gate script that wraps its own steps does not wait on itself.

Waiting commands reload the heavy settings every five seconds. Reducing `slots` counts jobs still holding higher-numbered slots and lets them finish before admitting replacements. Increasing it lets an existing waiter use the new capacity. Unknown pressure or free-memory readings keep additional jobs waiting; one lone job can still start. These behaviors require the updated wrapper; a waiter already running an older binary retains that binary's behavior.

Slots are locked files: the kernel releases a slot when its job exits or is killed, so nothing goes stale. A daemon a job leaves behind (a build daemon, a watcher) does not keep the slot. Exit codes pass through. SIGTERM, SIGHUP and SIGINT sent to `setu heavy` reach the job too, so a tool that times out and stops the wrapper stops the job; after a SIGKILL the job runs on outside the slot. Agents should run long jobs in the background or with a long timeout, since a job may wait for a slot first.

Memory figures are physical footprint, the number Activity Monitor shows, not RSS. Each process counts once: in the agent session that started it, else in the git checkout it works in, else in its app.

### Git maintenance

Every `git fetch` can start git's automatic maintenance in the background, and git does not stop a second one while the first runs. With many agents fetching one repo, dozens of repacks then rewrite the same pack files at once, which can push a Mac to a load in the hundreds. Setu owns maintenance for the repos it manages instead:

- In each managed repo where they are unset, it sets `maintenance.auto=false` and `gc.auto=0` in the repo's own config, so fetches start nothing. A value you set yourself is left alone, and `setu doctor` names the repo. Turning off `[git] own_maintenance` unsets the keys Setu set, as long as they still hold Setu's values.
- Every `[git] maintenance_every` (default 1 hour) it runs `git maintenance run --auto` on each such repo, one repo at a time, at background priority. A pass waits while memory pressure is up or heavy jobs run, but never more than a day.
- If several automatic maintenance runs still work on one managed repo (a repo set back by hand, a tool that passes its own config), it keeps the oldest and stops the rest, each with its repack children. A manual `git gc` or `git repack`, and repos Setu does not manage, are never touched. Each stop is in `setu history --kind worktree` as `git-herd-stopped`.

```bash
setu maintain    # run the maintenance pass on every managed repo now
```

### Usage per worktree

The daemon keeps a ledger of what every process you own costs, added up per worktree: CPU, memory, disk writes and energy. It reads each process every `[usage] sample_every` (default 5 s; about 10 ms of work for 600 processes) and keeps five-minute totals for `[usage] keep` (default 30 days). The current five minutes are held in memory, so a daemon restart loses at most that much.

```bash
setu top                 # the last few seconds, per worktree
setu usage --since 24h   # CPU time, disk written and energy per worktree, from the ledger
```

A process belongs to the worktree its working directory is in, else to the worktree of its nearest ancestor that works in one, so a build that changes directory still counts for its worktree. Anything else is "no worktree". CPU of children too short to be sampled is recovered from their parent's children counters, and stays with the worktree they worked in as long as the chain was seen in at least one sample; a chain that starts and ends between two samples is booked to its surviving parent's worktree. Disk bytes and energy of such children are not recovered. Processes of other users (root daemons) are not readable and are not counted. Energy is macOS's per-process energy figure and is approximate. The same data is in the app's Usage pane and in the MCP tool `worktree_usage`. On Linux the ledger is empty for now.

## Command reference

| Command | What it does |
|---|---|
| `setu ls [--json]` | Every run: status, real memory, URL, notes |
| `setu up [path]` | Start the run for a worktree (default: the current directory) |
| `setu down [run]` | Stop a run |
| `setu start [run] <proc>` / `stop [run] <proc>` | Start or stop one proc of a run that is up (on-demand workers) |
| `setu restart [run]` | Stop and start; also takes over a dev server started outside Setu |
| `setu logs [run] [proc] [-f]` | Show or follow logs |
| `setu pin` / `unpin [run]` | Keep a run up, or let idle stop it again |
| `setu new` / `adopt` / `rm` / `restore` / `forget` | Worktree lifecycle, see [Worktrees](#worktrees) |
| `setu retry-setup <run>` | Re-run a new worktree's setup after a failure |
| `setu path <project> [run\|branch]` | A worktree's path (for `setu cd`) |
| `setu alias …` | Custom URLs, see [URLs](#urls-and-custom-domains) |
| `setu claim` / `release` / `claims` | Writer claims |
| `setu env …` | Env layers, see [Env](#env-and-secrets) |
| `setu disk [--worktrees] [clean [--apply]]` | Disk report and cleaning |
| `setu mem [--all] [--json]` | Memory per agent session, git checkout and app, see [Memory](#memory) |
| `setu maintain [--json]` | Run git maintenance on every managed repo now, see [Git maintenance](#git-maintenance) |
| `setu top [--json]` / `setu usage [--since 24h] [--json]` | CPU, memory, disk and energy per worktree, see [Usage per worktree](#usage-per-worktree) |
| `setu heavy -- <cmd…>` / `setu heavy [--json]` | Run a heavy job in a machine-wide slot, or show the slots in use |
| `setu recipes [ls\|show <name>]` | Recipes |
| `setu history [run] [--kind …]` | Audit log of env, worktree, disk and auto-removal events (names only) |
| `setu autoremove [--dry-run]` | Evaluate auto-removal now |
| `setu autoremove --plan` / `--apply <id>` / `--show` | List what is safe to remove, remove exactly that list, or print the stored list |
| `setu` | First run: set everything up. Afterwards: `setu ls` |
| `setu setup [--dry-run\|--yes\|--undo]` | Login service, PATH, DNS, Setu.app |
| `setu doctor [--json]` | Check every layer and print the exact fix |
| `setu app [install\|path\|uninstall]` | Setu.app |
| `setu migrate [plan\|run --yes\|rollback]` | Move from the old JS Setu |
| `setu import-v1 [--apply]` | Adopt the old Setu's projects, worktrees and ports |
| `setu mcp` | MCP server for agents |
| `setu daemon` | Run the service in the foreground |

`setu help` prints all of it with every flag.

## Global config

Setu.app > Settings (⌘,) edits every key below, with its default and allowed range. They live in `~/.config/setu/config.toml`, which you can also edit by hand. Every key is optional. Changes apply within seconds without a restart (timers at their next check), except the two ports and `installs_at_once`; the app offers to restart Setu for those (dev servers keep running). A value out of range falls back to its default on its own, and `setu doctor` names it. Agents (MCP) can read these settings but not change them. Saving from the app does not keep comments in the file.

```toml
proxy_port = 80            # unset: try 80, fall back to 7777
dns_port = 15353           # Setu's built-in DNS for custom domains
stop_runs_on_exit = false  # true: a daemon exit stops Setu-started runs

[update]
auto = true                # once per `every`, `brew update` + `brew upgrade setu` (Homebrew installs only)
every = "24h"

[runs]
start_timeout = "5m"       # a server must open its port within this
stop_grace = "5s"          # then it is killed
server_wait = "60s"        # a request to a starting run waits this long
check_every = "10s"        # crash and idle checks, log rotation
installs_at_once = 2       # dependency installs at the same time
log_max = "20MiB"          # rotate a run's log past this
log_lines_max = 500        # most lines one logs request returns

[worktrees]
min_free = "2GiB"          # refuse `setu new` below this free space (a project's [worktree] min_free wins)
archive_max = "4GiB"       # `setu rm` refuses to archive more ignored files than this
setup_step_timeout = "30m"
git_quick_timeout = "30s"  # short git queries
git_timeout = "2m"         # status, fetch, worktree add
remove_timeout = "15m"     # git worktree remove
archive_timeout = "10m"    # writing or restoring an archive
trash_deleters = 4         # removed worktrees deleted at once

[cleanup]
disk_every = "1h"          # automatic disk clean
auto_remove_every = "1h"   # automatic removal check
archive_keep = "30d"       # archives of removed worktrees
archive_total_max = "0"    # when all archives together pass this, the oldest go first (0: no limit)
store_min_age = "7d"       # package store versions newer than this are kept
removal_plan_keep = "1d"   # a reviewed removal plan stays valid this long

[auto_remove]
enabled = false
merged_after = "24h"       # a merged worktree must be idle this long
idle_after = "14d"         # an unmerged one this long
grace = "24h"              # candidates are shown this long before removal
daily_cap = 5

[claims]
ttl = "2h"                 # an agent's claim lapses without renewal
ttl_without_pid = "15m"    # a claim with no process to watch

[git]
own_maintenance = true     # turn off git's per-fetch maintenance in managed repos and run it once per repo
maintenance_every = "1h"   # how often that pass runs
contain_herds = true       # stop duplicate automatic maintenance runs on a managed repo

[usage]
enabled = true             # the per-worktree usage ledger
sample_every = "5s"        # how often it reads every process
keep = "30d"               # five-minute totals older than this are deleted

[heavy]
slots = 2                  # heavy jobs that may run at once (`setu heavy`)
min_free_percent = 30      # a second job waits for normal pressure and this much memory free
wait_max = "1h"            # then gives up
```

## Moving from the old Setu

If you used the JavaScript Setu (`~/.setu`, a web portal on `:2999`, Caddy), install the new one, then:

```bash
"$(brew --prefix)/bin/setu" migrate              # read-only plan
"$(brew --prefix)/bin/setu" migrate run --yes    # do it
setu migrate rollback                            # undo
```

- **What carries over:** your worktrees are adopted in place, with their URLs and ports. Project configs are generated with the right recipes. Shared `.env.local` links are kept.
- **AI tools:** Claude Code, Codex, Cursor, Claude Desktop and Gemini are switched to the new MCP server, with backups.

Details: [docs/MIGRATING.md](docs/MIGRATING.md).

## Troubleshooting

- **Start with `setu doctor`.** It checks the service, port 80, DNS, every proc's command, stores and the app, and prints the exact fix for anything that's off.
- **A URL says "Starting…" for a long time.** Run `setu logs <run> -f`; the first start of a big app can take a minute. "Setup failed" means the install failed: check the log, then `setu retry-setup <run>`.
- **Port 80 is taken.** Setu serves on `:7777` instead, and `setu doctor` names the program holding 80. Stop that program, then restart the service.
- **A worker says "address already in use".** It opens a fixed port of its own. Lease one in `[ports]` and pass `{port.<name>}`; the `inngest` recipe shows how.
- **"nothing resolves" a domain.** Run `setu setup` to add a resolver for it, or use `localhost`.
- **Restart the service:** `launchctl kickstart -k gui/$UID/dev.setu.daemon`. Dev servers keep running through it.

## Development

```bash
cargo build --release                         # target/release/setu
cargo test                                    # unit and integration tests
crates/setu/e2e/*-e2e.sh target/debug/setu    # end-to-end, each in its own sandbox
scripts/test-swift.sh                         # app tests (Command Line Tools are enough)
scripts/bundle-swift.sh                       # builds target-swift/Setu.app
scripts/release.sh 0.1.3 [--publish]          # build both Mac binaries, the app and the formula locally
```

- **No CI, on purpose:** releases are built on a Mac and published to GitHub Releases and the Homebrew tap by `scripts/release.sh`.
- **Design and evidence:** the design notes, plans and the evidence behind each part are in [docs/slices/](docs/slices/).
- **Old Setu:** the last JavaScript version is tagged [`v1-final`](../../tree/v1-final).

## License

MIT. See [LICENSE](LICENSE).

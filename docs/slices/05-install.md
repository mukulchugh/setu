# Slice 5: install with Homebrew, onboard with one command

Research: `05-install-research.md`.

## What you get
- **Install with Homebrew:** `brew install <tap>/setu`. The Homebrew release is built by `dist` (cargo-dist 0.34.0, available from Homebrew) from a tag, as prebuilt arm64 and x86_64 tarballs. There is no git checkout and no self-update; updates come from `brew upgrade`.
- **`setu setup` does everything once, idempotently.** It shows a plan first, and supports `--dry-run`, `--yes` and `--undo`:
  1. **Capture your login-shell PATH.** It runs `$SHELL -lic 'printf %s "$PATH"'` and stores the result in `~/.config/setu/config.toml`, so dev servers started at login find mise, bun, node and the rest. No sudo.
  2. **Install and start the daemon at login.** It writes `~/Library/LaunchAgents/dev.setu.daemon.plist` and runs `launchctl bootstrap gui/$UID`.
     - The plist is set to `RunAtLoad`, and `KeepAlive` on a crash.
     - `ProcessType` is `Interactive`. The proxy and DNS, the dev servers and setup steps the daemon starts, and the app's requests are work the user waits on; under `Background` macOS ran all of them at scheduling priority 4 (31 is normal) with throttled disk I/O, and a disk report took about 4 times longer. The daemon's own chores (the hourly disk clean, auto-removal, the daily `brew upgrade`, emptying the worktree trash, updating Setu.app) lower themselves to background priority instead (`src/prio.rs`).
     - Upgrading never rewrites the plist. `setu setup` does, and `setu doctor` flags an older plist.
     - It points at the stable path `$(brew --prefix)/opt/setu/bin/…` when installed with brew, or at the current binary otherwise.
     - Logs go to `~/Library/Logs/Setu/daemon.log`.
     - No sudo.
  3. **Custom domains.** A domain ending in `.localhost` needs nothing. For any other project domain, such as `quivly.test`:
     - The daemon answers DNS for it on `127.0.0.1:15353`, A records to 127.0.0.1 and AAAA to ::1.
     - Setup writes `/etc/resolver/<domain>` (`nameserver 127.0.0.1`, `port 15353`) with a `# managed by setu` marker.
     - This is the only sudo step. It is skipped if the domain already resolves to loopback, as `quivly.local` does today through v1's dnsmasq.
  4. **Record everything** in `~/.config/setu/setup.toml`. `--undo` reverses exactly what is recorded there. It only removes resolver files carrying the setu marker, and never touches anything else.
- **`setu doctor`** checks every layer and prints the exact fix for each failure. It exits non-zero if anything fails. It checks:
  - the daemon answers, and its version matches the CLI;
  - the LaunchAgent is loaded, and its plist is the current one (not the older `Background` one);
  - the PATH snapshot exists, and every proc's command, such as `bun` or `inngest`, can be found on it;
  - the proxy port is listening;
  - each project domain resolves to loopback;
  - resolver files carry the setu marker;
  - each shared package store is warm.
- **The daemon spawns procs with the captured PATH**, not launchd's minimal one.

## Not in this slice (needs your call)
- **Publishing.**
  - The main repo `mukulchugh/setu` is private, and Homebrew cannot download release assets from a private repo without a token. So publishing needs either a public repo or a public releases repo, plus a `homebrew-tap` repo.
  - Creating repos, pushing tags and publishing releases are outward-facing, so they wait for your yes.
  - This slice proves the whole Homebrew install with a local tap and a local tarball.
- **Port 80 and the rename to `setu`.** v1's Caddy holds :80 and v1's `setu` command is on PATH. So until cutover the binary stays `setu-rs`, and the proxy stays on 7777 (configurable in `config.toml`). Cutover is its own slice.
- **The app cask.** It comes with the app slice.

## Verification
1. **Unit tests:**
   - the DNS responder: A, AAAA, REFUSED outside the domain, malformed packets;
   - plist generation;
   - plan, apply and undo with a fake privileged runner;
   - the marker check before removing anything;
   - each doctor check.
2. **Real run on this Mac:**
   - `setup --dry-run` shows the plan;
   - `setup` installs the LaunchAgent, and the daemon comes up under launchd with the captured PATH;
   - a quivly-app run started through the launchd daemon finds `bun` and `inngest`;
   - `doctor` passes;
   - `setup --undo` removes the agent.
3. **DNS:** `dig @127.0.0.1 -p 15353 x.demo.test` returns 127.0.0.1. Writing `/etc/resolver` needs your sudo, so it is offered and not done unattended.
4. **Homebrew:**
   - `dist build` produces the tarball and formula;
   - a local tap (`brew tap-new`) installs from the local tarball, and `brew install` then `setu-rs --version` works;
   - `brew uninstall` and `brew untap` clean up.

## Verification results (2026-11-11)
- **Unit tests:** 102 pass. They cover the DNS responder, the plist, setup plan/apply/undo against a fake system, marker-only removal, and the doctor checks.
- **DNS on this Mac:** `dig @127.0.0.1 -p 15353 feat-x.quivly.local` returns 127.0.0.1, and `::1` for AAAA. `example.com` is REFUSED.
- **`setup --dry-run`:** two steps, PATH capture and the LaunchAgent, and no sudo, because `quivly.local` already resolves.
- **`doctor`:**
  - Correctly flags the missing LaunchAgent and PATH snapshot, each with its exact fix, and exits 1.
  - Reports the daemon, proxy, domain and bun store as ok.
- **Homebrew:**
  - `dist` 0.34.0 (from Homebrew) generated `.github/workflows/release.yml` and the formula, and built `setu-aarch64-apple-darwin.tar.xz` (624 KB).
  - A local tap installed it with `brew install`: `/opt/homebrew/bin/setu-rs --version` printed 0.1.0, and `setup` from the Homebrew binary targets `/opt/homebrew/opt/setu/bin/setu-rs`.
  - `brew uninstall` and `brew untap` left nothing behind.
- **Not done by the agent:**
  - `setu-rs setup` itself. Installing a LaunchAgent is blocked for the agent as persistence, so Mukul runs it.
  - Publishing. It needs a public repo or a public releases repo, plus a `mukulchugh/homebrew-tap` repo and a `HOMEBREW_TAP_TOKEN` secret.
- **Follow-ups:** a crate README for the tarball (it currently ships the repo root README), and a formula caveat pointing to `setu-rs setup`.

## Automatic upgrades

A Homebrew-installed daemon upgrades itself once a day (`[update] auto`, `every`, on by default). It runs `<prefix>/bin/brew update --quiet` then `brew upgrade setu`, found from the opt link it was started from; a dev build, a hand-run binary or a sandbox (`SETU_HOME`) never does. The first attempt waits for 10 minutes of uptime, the last attempt's time is kept in `last-upgrade-check` in the state dir so restarts and crash loops never retry early, and only one runs at a time. The daemon does not restart while brew is still running; once it finishes, the existing binary watch restarts onto the new version.

Options ranked before building:

| Option | Fit | Cost |
|---|---|---|
| **`brew update` + `brew upgrade setu` daily** (chosen) | the same source that installs Setu decides; no version parsing; reuses the binary watch | `brew update` refreshes every tap, 10 to 30 s in the background |
| GitHub releases API through `curl`, then `brew upgrade` | fast check | JSON and version parsing; a release is visible before the tap formula is updated |
| `gh release view` | simple | needs a signed-in `gh` |
| an HTTPS client crate | self-contained | a TLS dependency tree in a 1 MB binary |

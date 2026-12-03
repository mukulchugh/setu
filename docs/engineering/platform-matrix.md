# Platform outcomes and verification plan

Updated 2026-12-03. Target: equivalent user outcomes across platforms, not merely compiling
one Rust binary. This session verifies the restricted managed Linux x86_64 host and a supported local
rootless Ubuntu 24.04 private PID/workspace scope. It cannot
establish macOS, Windows, WSL, other Linux distributions, or Desktop parity.

Windows build follow-up: [explicit inspection-only CLI](windows-inspection.md) now
cross-builds real x64/ARM64 PEs from `7a10572`. Native Windows execution is still
unavailable. The table's runtime/cleanup gaps remain; a CLI compile is not parity.

Legend: **V** observed in this container; **I** implementation exists, other environment
unqualified; **C** conditional/blocked (reason below); **D** Darwin-specific implementation;
**G** missing adapter/outcome; **N** not tested. A fallback is identified, not represented
as equivalent functionality. All Linux evidence is scoped to its visible namespaces.

| Shipped capability / user outcome | macOS | Linux desktop | Linux server | Managed ephemeral Linux | Windows native | WSL |
| --- | --- | --- | --- | --- | --- | --- |
| Global CLI, project-agnostic binary | D/N | I/N | I/N | V | I/N: opt-in inspection CLI; G: full runtime | I/N: Linux path, not Windows native |
| Install / one-command onboarding | D: Homebrew + launchd, N | I: local setup, manual binary install | I: same | V: local setup only | G | I/N |
| Desktop UI, menus, notifications | D: SwiftUI, N | G; CLI fallback | G; CLI fallback | G; CLI fallback | G | G; CLI fallback |
| Daemon, socket, durable single writer | D/N | I: Unix socket | I: Unix socket | V: foreground task | G: named-pipe/ACL adapter needed | I/N |
| Login service / restart on upgrade | D: launchd, N | G: supervisor recipe fallback | G: foreground/process supervisor fallback | V: foreground lifetime; no login persistence | G: service/task adapter | G: use foreground task; qualification needed |
| SIGTERM ends owned tasks | D/N | I/N | I/N | V: identity-checked groups | G: Job Objects / process adapter | I/N |
| Auto update, bundled app update | D: Homebrew/app, N | G: operator replaces CLI | G: operator replaces CLI | intentionally operator-managed | G | G: operator-managed CLI |
| Port leases, routed HTTP, aliases | D/N | I/N | I/N | V: loopback + Host header; aliases implemented, not all tested | G: build/runtime adapters | I/N |
| Local domain resolution, DNS setup | D: resolver + DNS, N | G: resolver integration; direct URL fallback | G: explicit DNS/Host fallback | C: no DNS installation; direct/Host fallback V | G: resolver integration | G/N: Windows/WSL boundary unqualified |
| External-device access / preview | operator forwarding; N | operator forwarding; N | operator forwarding; N | provider forwarding required, N | G/N | N: forwarding boundary |
| Ordinary clone and bare Git workflows | I/N: shared code changed | I/N | I/N | V: two normal clones; private-scope bare/cursor/cap CLI passed | G: build + path/process adapters | I/N: filesystem semantics need tests |
| Create/list/adopt/path, protected main | I/N | I/N | I/N | V: create/list/path; adopt implementation, qualification incomplete | G | I/N |
| Repo commands / setup / install / recipes | I/N | I/N | I/N | V: explicit setup/proc commands; legacy recipe tests; no new recipe auto-trust | G | I/N |
| Portable schema, local overrides | I/N | I/N | I/N | V: explicit schema-1 snapshot import | I/N: inspection only; G: trusted import | I/N |
| Automatic following / trust revocation | G: proposal only | G | G | G: snapshot remains fixed until explicit re-import | G | G |
| Runtime env, profiles, secret redaction | D/local files, N | I/N | I/N | V: local secrets, API/CLI normal+follow redaction, no DB values; full profile tests separate | G: ACL + transport + process adapters | I/N: local permissions/interop need qualification |
| Secrets at rest | private files; no encrypted-vault claim | private files, N | private files, N | V: private local layers/raw logs; ephemeral lifetime | G: ACL/vault decisions | N: Windows-readable mounts not qualified |
| Logs / history / audit | I/N: CLI log path changed | I/N | I/N | V: redacted API logs, repeated/burst append-follow and legacy history; rotation/rewrite gaps explicit | G | I/N |
| Owned PID/group/cwd/start-time safety | D: libproc, N | I: /proc, N | I: /proc, N | V: real identities/listeners/groups; coverage restrictions explicit | G: process/Job Object adapter | C: cannot inspect Windows host processes |
| External server / sidecar adoption | D/N | I/N | I/N | I: tests partly qualified, namespace ownership differs | G | N: mixed host/guest ownership |
| Writer claims / release / stale identity | D/N | I/N | I/N | V: live claim and release; PID incarnation tests | G: identity + ACL/transport | I/N; no cross-host lock claim |
| Heavy cap, live resize, waiting jobs | I/N | I/N | I/N | V: file locks scoped to shared state root | G: lock + child lifecycle adapter | I/N |
| Memory admission / memory attribution | D: sysctl/physical footprint, N | I: cgroup v2 + host/RSS, N | I: same | V: actual visible 16-GiB limit; RSS, not physical footprint | G: system/Job Object limits | C/N: v2 evidence conditional; host pressure not equivalent |
| Disk measurement / declared-item preview | D: APFS private size, N | I: allocated blocks, N | I: same | V: preview; allocated size not APFS-exclusive size | G: file identity / allocated-space adapter | N: filesystem/mount semantics |
| Safe disk deletion | D/N | C: full process evidence | C: full process evidence | V in private Linux scope; BLOCKED on managed host: unreadable live cwd | G: process + anchored filesystem adapter | BLOCKED pending Windows-writer proof |
| Worktree rm/archive/restore | D/N | C: guards + GNU tar | C: guards + GNU tar | V in private Linux scope; managed host blocked; GNU tar exercised | G: symlink/reparse point + archive adapters | BLOCKED destructive portion |
| Approved cleanup plan/apply | D/N | C: same guards | C: same guards | V: read-only plan; private-scope apply; unknown evidence still refuses | G | C: plan read-only; destructive apply unavailable |
| Hourly autoremove, grace, cap, fresh proof | I/N | C: evidence + task lifetime | C: same | V: private-scope bounded/resumable scan, one removal and cap; host blocked; no persistence assumption | G | C: no Windows process proof |
| MCP / reveal and force bypass guardrails | D/N | I/N | I/N | existing API restrictions retained; source/tests, full MCP e2e N in this phase | G | I/N |
| Legacy migration and shell integration | D/N | N: old Mac services not equivalent | N | V: retained legacy config/env/logs with XDG set/unset; shell integration N | G | N |

## Scope and adapters

Existing Darwin paths remain native: libproc, sysctl, launchd, APFS measurement and SwiftUI.
The new Linux adapters are limited to procfs identity/listeners/cwd and visible cgroup v2
memory headroom, plus explicit cloud onboarding and a GNU tar restore switch. No general
platform abstraction is introduced. First establish concrete second implementations and
their contracts; extract interfaces only when shared use justifies them.
The strict unknown-coverage result added here is Linux-specific. Darwin still uses its
existing best-effort libproc scan; unreadable/failed-enumeration handling needs a separate
native review and qualification before claiming that same strict coverage contract there.

The full Windows runtime does not currently build; its default build fails explicitly.
The opt-in inspection CLI excludes that unimplemented runtime. Unix sockets,
fd-relative cleanup, POSIX signals/groups, modes, flock and shell assumptions still
occur throughout the runtime. A Windows
port needs named pipes with ACLs, process identity + Job Objects, native file identity and
reparse-point-safe deletion, user-service/task ownership, shell selection, secret-file
ACLs and memory-limit inspection. These are real gaps, not satisfied by a WSL build.
WSL needs separate qualification of Linux filesystems, Windows mounts, Windows-host writers,
port forwarding and resolver behavior. Linux cleanup explicitly refuses WSL until the
host active-use boundary is covered; changing a CLI flag cannot grant missing proof.

Secrets here mean local private-file layers and redaction; no encrypted keychain/vault
integration is claimed. A repo cannot enable global cleanup or override daily cap/grace.
An approved plan retains the established intentional cap/grace substitution, but still
requires fresh HEAD/use/dirty/unpushed/claim/process evidence. MCP cannot reveal values,
apply an approved removal plan, or request force deletion. A CLI force request can bypass
only the established dirty/unpushed/fetch checks, never main, claim, running/process guards
or unknown process coverage. No namespace, user or host is globally locked by another's
private state directory.

## Repeatable verification and future CI

No workflow is published/enabled by this task. The repository intentionally had no CI;
the following is a proposed release-blocking verification matrix, not a green CI badge.
Every job records OS/kernel/architecture, Rust/Git/archive versions, effective memory
scope, filesystem and process visibility, exact exit codes and unfiltered test output.
Unavailable capability is `BLOCKED`/`NOT TESTED`, never a passed or silently skipped test.

1. **Linux clean host (desktop and server images separately):** fresh user, no login service,
   no Setu PATH snapshot, `/proc` and visible cgroup v2. Build with `cargo build --locked`;
   run unfiltered `cargo test`, both heavy e2e suites, `linux-cloud-e2e.py`, then existing
   worktree/autoremove/MCP scripts in their private homes. Run in a private inspectable PID
   namespace and private volume to require a `VERIFIED` cleanup receipt. Test partial
   visibility separately and require a refusal. Neither job substitutes for the other.
2. **Managed ephemeral Linux:** run the same core workflow with the provider's actual
   restrictions and no elevated rights. Require real HTTP and owned-process termination,
   actual memory limits and explicit blocked-cleanup receipts. Kill/recreate the entire
   task and verify no unsupported persistence or login-service assumption. Exercise
   provider forwarding only when a configured preview route is available and authorized.
3. **macOS arm64 and x86_64 runners:** existing `cargo test`, `scripts/test-swift.sh`, recipe,
   worktree, autoremove, heavy, restart, daemon-exit and MCP e2e against a fresh test user.
   Test libproc unreadability, PID reuse, escaped descendants, pressure readings and APFS
   clones. In a disposable logged-in VM, separately verify launchd, app installation/update,
   resolver installation and service restart. Then test `SETU_CLOUD=1` as a separate mode.
   Never run service-changing qualification on Mukul's real Mac as part of this task.
4. **Windows native x64 and arm64 runners:** first run an uncompromised `cargo check`/build
   and record today's compile gap. After adapters land, run native unit/CLI e2e via PowerShell
   with no WSL/Git-Bash substitution. Verify named-pipe ACLs, Job Object ownership, PID reuse,
   path/case/long-path behavior, locked files, reparse points, secret ACLs and service lifetime.
   DNS integration, UI and local HTTPS/ports require explicit native qualification.
5. **WSL2 on a Windows runner with an actual distro:** run Linux tests on its Linux volume,
   then separate Windows-mounted and Windows-accessible workspace cases. Prove Windows
   editors/processes prevent cleanup before lifting the current blanket destructive refusal.
   Verify interoperability, forwarding, DNS and daemon/task lifetime across WSL shutdown.

Targeted new tests should assert platform-native outcomes, not relax a guard to make an
old fixture green. Many guard-dependent fixtures fail on the managed host at unreadable PID 1; other
assertion differences require mechanism-level classification. Private-Linux parallel
runs also observed transient unknown-live-PID refusals. Keep all failures in receipts;
see [verification](checkpoint-verification.md). Use mocks only for deterministic
policy/parser contracts, and real native process/filesystem tests for release qualification.
The cloud ledger links exact current receipts and outstanding owners.

The shortest currently available native runner plan, official platform references and
Windows/WSL source gaps are in [native-runner-plan.md](native-runner-plan.md).

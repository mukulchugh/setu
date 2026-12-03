# Setu engineering ledger

Updated 2026-12-03. Implementation owner: Codex cloud session. Current branch:
`feat/linux-cloud-core`, continuing cloud commit `1f18467`. Upstream `main` was verified
at `cc099385580e703ea05a376d0921a95ef929f6ce` (installed v0.1.15).
No push, PR, deployment, Mac installation/access, or Quivly changes in this session.

## Prioritized work and ownership

| Priority | Work / acceptance | Owner | Current state |
| --- | --- | --- | --- |
| P0 | Bound/resume autoremove, stop after cap, preserve fresh proof/grace/claims and serialize cancellation | Codex cloud | `1f18467`: 32 visits / 60-second cooperative budget, persisted cursor and cancel/reap. Command-level cancellation tests remain green. Full removal/cap fixtures now correctly block on missing process evidence here. |
| P0 | Real Linux core: clean host, two unrelated repos, create/list/path, claim/release, actual servers, non-GUI task lifetime | Codex cloud | Implemented; fresh-HOME/SETU_HOME e2e passed with two normal clones and real HTTP servers. No login PATH capture, resolver, Desktop or login service needed. |
| P0 | Linux active-use safety must keep files on unknown evidence, including force/unmanaged options | Codex cloud | Implemented `/proc` adapter and hard unknown-coverage guard; preview/apply expose refusal. Unknown preflight persists no pending removal and does not prevent restarting ordinary work. Actual deletion remains **BLOCKED** here, not verified. |
| P0 | Heavy admission respects visible container memory and live resizing | Codex cloud | Host MemAvailable constrained by visible cgroup v2 ancestors; actual 16-GiB cap observed, RSS labelled. Live-waiter reload/high old slots preserved. Missing evidence: lone-job / slots=1 fallback. No CPU/memory reservation or cross-machine locking claim. |
| P0 | Secrets stay out of DB/public logs | Codex cloud | Found CLI raw-file tail bypass. CLI normal/follow now use redacted daemon API and fail closed. Synthetic secret reaches real jobs; served logs redact it and DB scan finds no value. Raw private files remain private local data, not an encrypted vault. |
| P1 | Versioned repo config + local policy | Codex cloud | Limited schema-1 explicit trusted **snapshot import** implemented; local limits override, host policy cannot come from repo, clone/inspect/import execute no project commands. Automatic following/digest revocation, recipes, and required-value enforcement are not implemented. See [proposal](portable-project-manifest.md). |
| P1 | Qualify successful cleanup with complete process evidence | Linux environment/release maintainer, unassigned | Need a dedicated inspectable PID namespace and private workspace. Run unfiltered lifecycle/deletion tests and require a VERIFIED cleanup receipt. Do not weaken guards or mark fixtures passed to hide blocked coverage. |
| P1 | Full environment/platform parity | Platform/release maintainers, unassigned | [Capability matrix + proposed CI plan](platform-matrix.md) inventories macOS, Linux desktop/server, managed ephemeral Linux, Windows native and WSL separately. Windows native does not compile; Linux UI/service/DNS and WSL host-writer proof are gaps. Darwin paths were preserved but require qualification, including strict coverage behavior. |
| P1 | Lossless redacted log following | Implementation owner unassigned | Current follow polls bounded 100-line redacted snapshots. Bursts/repeated full windows may coalesce. Add a cursor stream with equivalent fail-closed redaction before claiming lossless tail equivalence. |

Operator instructions and supported fallbacks: [cloud-mode.md](cloud-mode.md).
No general platform layer was introduced: Linux process/memory adapters and the explicit
foreground mode address concrete gaps. Future native adapters remain sequenced work.

## Current receipts

- `cargo build --locked`: passed, zero warnings; Rust 1.100.1, Linux x86_64, kernel 6.18.64.
- Fresh unchanged `1f18467` full suite: **340 passed / 36 failed / 0 ignored**.
  Current full suite: **322 passed / 61 failed / 0 ignored**, zero warnings. **28** old
  failures now pass after native Linux supervision fixes. Current failures comprise
  **4 Darwin app/onboarding failures** and **57 guard-dependent fixtures** whose successful
  deletion/setup cannot be reached under the unreadable-PID guard. There are 53 new fixture
  failures compared with that baseline, retained in the record. The suite is **not green**.
- All **7 newly added targeted tests pass**: Linux self/listener identity; unknown cwd /
  absent procfs; actual cgroup reading; parent-limit arithmetic; manifest host-policy /
  secret-value/version rejection; local override precedence; non-overwriting GNU tar restore.
  Existing deadline/async-owner cancellation and heavy concurrency tests also pass.
- `linux-cloud-e2e.py`: passed core workflow with two fresh ordinary clones, local overrides,
  trusted imports, setup/proc commands, distinct ports, routed/direct HTTP, claim/release,
  public normal/follow log redaction, secret-free DB, actual memory readings, read-only plan
  and owned-server termination on SIGTERM. Cleanup receipt is explicitly **BLOCKED** because
  live PID 1's cwd cannot be inspected. It verifies retention/refusal, not deletion.
- Fresh baseline CLI probes expose missing cloud setup, absent Linux memory readings and
  the old daemon-start fallback; the new workflow does not reach import on that baseline.
- Exact test lists/counts: `/workspace/setu-linux-verification.json`; baseline probes:
  `/workspace/setu-linux-baseline-probes.json`. Logs under `/tmp/setu-linux-*.log` include
  unfiltered current/baseline Rust output, the real CLI workflow, and heavy/legacy e2e runs.
- `heavy-e2e.sh` and `heavy-resize-e2e.py` both passed with the current binary. The legacy
  `cloud-projects-e2e.py` passes bare-project setup and 36-run cursor/restart checks, then
  **fails** its expected-deletion assertion under the new unknown-process guard. Its output
  remains a blocked deletion receipt, not a passed e2e. `git diff --check` passed.
  No Mac, WSL or Windows execution occurred.

## Observations and remaining blockers

The parent session supplied these Mac observations: one heavy slot was verified for new
invocations; two old jobs were left running; old waiters could retain old config and old
slot one could be hidden. The latest autoremove report skipped 78 capped candidates;
an earlier evaluation timed out after one hour, then the next said already running.
16 GiB free and load about 41 was a temporary observation, not durable-fix evidence.
These are parent-supplied Mac facts, not cloud measurements.

The initial cloud phase had 340/36 versus upstream 333/36 and passed no-server cleanup
fixtures using inert Linux process stubs. That was not native active-use qualification;
this follow-up removes the unsafe empty-scan assumption. Earlier historical receipts
remain in `/workspace/setu-verification.json` and `/tmp/setu-{baseline-test,test}.log`.

This managed environment denies some live cwd reads and cannot create a private namespace:
`unshare` fails because `/proc/self/uid_map` is read-only. Safe successful deletion is
therefore an environment blocker. Supported fallback: preserve files or use an inspectable
private PID namespace/workspace on a qualified host. WSL destructive cleanup is separately
refused pending Windows-host use proof. No bypass flag is provided.

The scan budget is cooperative; uninterruptible filesystem calls and a guarded removal
already underway may outlast it while serialization is retained. Explicit planning/apply
retain their three-/six-hour cooperative budgets. Mixed old/new heavy wrappers and separate
state roots do not share the new admission protocol. Full parity and release qualification
remain open; the matrix proposes repeatable native CI rather than claiming it ran here.

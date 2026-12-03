# Setu engineering ledger

Updated 2026-12-03. Owner of this cloud investigation: Codex cloud session.
Repository: `mukulchugh/setu`; upstream default `main` resolved to
`cc099385580e703ea05a376d0921a95ef929f6ce`, exactly installed v0.1.15.
Working branch: `fix/bounded-autoremove-heavy-resize`. No push, PR, installed-daemon
replacement, Mac access, or Quivly changes are authorized in this session.

## Evidence and scope

- Mac observations supplied by Mukul's parent session: one heavy slot is now configured
  and verified for **new** invocations. Two old jobs were left running. Old waiters can
  retain the previous configuration, and counting slot zero alone hides an occupied
  old slot one. These observations are not cloud measurements.
- The latest supplied autoremove report skipped 78 candidates after hitting the daily
  cap. A previous evaluation reported a one-hour timeout; the next reported another
  evaluation already running. Source confirms the cap is checked after eligibility,
  and dropping a Tokio blocking-task handle cannot stop its worker.
- Supplied temporary recovery: 16 GiB free, load about 41. This is a snapshot, not
  evidence of a durable fix.
- Linux provides real Git, Unix sockets, flock, process groups and synthetic repositories.
  Setu's native process/cwd/footprint inspection and memory sysctls are macOS-only;
  Linux stubs cannot validate the real-machine process safety guards or memory readings.

## Priorities, owners, acceptance

| Priority | Work | Owner | Acceptance / state |
| --- | --- | --- | --- |
| P0 | Bounded, resumable automatic scans | Codex cloud | At most 32 visits or 60 seconds of eligibility work per call; persist key cursor; report progress; no Git eligibility after daily cap; local-day reset resumes. Interrupted proof retains grace and never authorizes deletion. Implemented; Linux regressions and restart CLI test passed. |
| P0 | Cancel blocking evaluation safely | Codex cloud | Dropped async owner cancels evaluation; slow Git/gh subprocess groups killed and reaped; serialization retained through worker cleanup; no next removal after cancellation. Existing removal finishes its guarded transaction before releasing lock. Implemented; deadline and owner-abort regressions passed. |
| P0 | Heavy admission under live resizing | Codex cloud | Existing waiters reload policy each poll; all held old slots count after shrink; simultaneous admissions obey total cap; unknown pressure/free memory prevents additional concurrent work, one lone job may start. Implemented; unit and both CLI suites passed with injected pressure. |
| P0 | Preserve removal safety | Codex cloud; macOS maintainer for native checks | Synthetic regressions cover dirty/unpushed work, claims, grace, fresh proof, pins, cap and day rollover. Native live process/cwd guards require macOS validation before release. Never weaken a guard to make Linux pass. |
| P1 | Portable project manifest | Codex cloud design; implementation owner unassigned | Confirm current loader; document versioned repo defaults, local overrides and explicit execution trust. Current model must manage two unrelated synthetic repos on a clean sandbox. Future manifest acceptance includes no execution on clone, trusted-command changes require renewed opt-in, and no repo changes to global cleanup policy. See [design](portable-project-manifest.md). |
| P1 | Release qualification | Mukul / macOS maintainer, outside this session | Review patch, run macOS Rust/Swift/CLI tests, exercise native pressure and process guards and launchd lifecycle. Only then explicitly authorize a release or daemon replacement. |

## Verification record

- `cargo build --locked`: passed, zero warnings, Rust 1.100.1, Linux x86_64.
- Full `cargo test`: patched **340 passed / 36 failed**, unchanged v0.1.15
  **333 passed / 36 failed**. The failure-name sets are identical; all seven new
  regressions pass. Patched tests emit zero warnings. The full suite is **not green**
  on Linux: native process/app integration is unavailable, plus one pre-existing GNU
  tar restore difference. Exact failure list: `/workspace/setu-verification.json`.
- `bash crates/setu/e2e/heavy-e2e.sh <binary>`: passed (slots, nesting, pressure,
  exit codes, signal forwarding, wait timeout).
- `python3 crates/setu/e2e/heavy-resize-e2e.py <binary>`: passed (already-queued
  expansion/shrink/timeout changes, high old slot visibility, unknown pressure).
- `python3 crates/setu/e2e/cloud-projects-e2e.py <binary>`: passed in fresh HOME and
  SETU_HOME. Two unrelated local repositories execute their own explicit setup commands;
  `.setu.json` metadata is inert. A 36-run fleet resumes the scan across daemon restart.
  Real daemon removal deletes one eligible synthetic fixture, retains dirty, unpushed,
  claimed and pinned fixtures, then reports zero eligibility visits under the daily cap.
  These fixtures have no server processes; this does not validate native process guards.
- `git diff --check`: passed. Build artifact: `/workspace/setu/target/debug/setu`.
  Logs: `/tmp/setu-{baseline-test,test,build,heavy-e2e,heavy-resize-e2e,cloud-projects-e2e}.log`.
  Portable-manifest implementation and macOS release qualification remain pending.

## Remaining engineering limits

- The 60-second budget is cooperative: filesystem calls and an already-started guarded
  removal may take longer. The worker retains serialization until finished. This does
  not claim a hard real-time wall-clock limit for deletion.
- Planning remains a full explicit fleet evaluation, with a three-hour cooperative budget;
  apply has a six-hour budget. Interrupted planning must not save an incomplete plan.
- The old installed binary and already-running old CLI waiters cannot acquire new logic
  retroactively. Mixed old/new heavy wrappers do not share the new admission mutex protocol.
- Progress uses stable run keys, not cached eligibility; every actual deletion still
  passes the existing live state checks and worktree removal state machine.

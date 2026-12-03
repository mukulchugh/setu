# First checkpoint: regressions versus runner restrictions

2026-12-03. Continuing cloud-only `dae34f3`. Nothing pushed, deployed, provisioned on a paid
runner, installed on the Mac, or run through GitHub workflows.

- Same restricted runner, unfiltered tests in parallel: unchanged `1f18467` **340 passed / 36 failed**;
  `dae34f3` **322 passed / 61 failed**, zero ignored. Failure-name differences alone are not a
  mechanism classification. A representative rm test stops at live PID 1 cwd EACCES before deletion.
- The denial is real even with both caller and PID 1 reporting UID 1000. Matching ownership is
  insufficient for ptrace-read permission. Do not label this only a cloud restriction: an ordinary
  unprivileged host with unreadable system PIDs also blocks under the current strict contract.
- Three independent behavioral regressions were reproduced through real daemon/CLI fixtures:
  `logs -f` loses identical appended lines (baseline 101 observed; `dae34f3` 100), and a legacy
  Linux upgrade lists its retained run but cannot read its old logs after the path root changes.
  XDG config also hid legacy registrations while retaining their DB. Corrections were
  subsequently verified; no failure is being renamed a skip.
- A genuine process-coverage hole was found: filtered procfs mounts can omit PIDs while still
  listing the caller. The candidate now adds fail-closed mount-filter and PID-view checks.
- The documented local rootless Docker daemon is available. A disposable, network-disabled,
  private Ubuntu 24.04 container with private PID namespace/workspace ran the **unchanged
  `dae34f3` user CLI workflow** on two temporary repos and produced **VERIFIED disk cleanup**
  and a passing doctor coverage check. No privileged flags, host PID sharing, remounts,
  permission relaxation or host-library substitution were used. This is native Linux behavior
  in a private namespace, not general desktop/host coverage.
- Additional native macOS, native Windows and real WSL runners are unavailable under current
  authorization. The Mac is explicitly excluded. Official-source runner plan records macOS 26
  + Swift 6.2 requirements, native Windows compile gaps and the need for an actual WSL2 distro.

Receipts: `/workspace/setu-checkpoint-receipts/` (same-runner comparison, original CLI regression
receipts, image/build/preflight logs, private-Linux CLI cleanup receipt). Full native-container
baseline/candidate suites are running independently. Release decision remains **NO-GO for full
parity** pending corrections and native qualification. Linux testing can progress now without
waiting for new machines.

Final counts, corrections, retained failures and the release decision are in
[checkpoint-verification.md](checkpoint-verification.md); the short prioritized
[engineering ledger](cloud-ledger.md) is current. This page preserves the early checkpoint.

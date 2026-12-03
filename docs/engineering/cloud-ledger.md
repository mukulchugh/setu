# Setu engineering ledger

Updated 2026-12-03. Implementation owner: Codex cloud session. Branch:
`feat/linux-cloud-core`, targeted follow-up from `5ab8a51` after `dae34f3` / `1f18467`; installed/upstream baseline
`cc099385580e703ea05a376d0921a95ef929f6ce` (v0.1.15).
No push, PR, deployment, paid provisioning, workflow execution, Mac access/installation,
or Quivly change. Full-platform release decision: **NO-GO**.

## Prioritized work and acceptance

| Priority / acceptance | Owner | Evidence / next action |
| --- | --- | --- |
| P0: bounded/resumable autoremove, cap short circuit, fresh proof/grace/claims, no overlapping canceled worker | Codex cloud | `1f18467` retained: 32 visits / 60-second cooperative budget, persisted cursor, cancellation/kill/reap serialization. Private-Linux CLI scans 36 fixtures across restart, removes one eligible tree, retains protected trees, then stops at cap. Deadline/drop-owner unit tests pass. |
| P0: actual Linux core from global CLI, two unrelated repos, no GUI/login-service dependency | Codex cloud | Six CLI lanes pass in supported local rootless Ubuntu 24.04, UID 1000, private namespace/workspace. Real HTTP/setup/procs, create/list/path, claims, preview and **VERIFIED cleanup**, SIGTERM lifetime. Managed-host core also passes with explicit **BLOCKED cleanup**. |
| P0: keep files when ownership/live-use coverage is unknown, including force/unmanaged | Codex cloud | Strict proc adapter retained, filtered/unidentified mount + PID-view checks added. Same-UID PID 1 EACCES on host remains refusal. Private namespace is only scoped evidence, never proof against external shared-volume writers. |
| P0: investigate default-parallel cleanup refusals; require a real green native suite | Codex cloud; remaining Linux owner unassigned | Reproduced cwd ENOENT/exit race in both named fixture types with numeric same-process evidence; added bounded positive-exit recheck. Latest targeted phase: 120 pass / 0 fail, two observed 1-ms retry successes. Earlier identity-read refusals and prior transaction assertion remain unresolved; no full-suite green claim. See [follow-up](cwd-exit-followup.md). |
| P0: current pressure, live resize and already waiting commands | Codex cloud | Both heavy CLI suites pass: expand/shrink, old high slot visibility, changed timeout, unknown-pressure concurrency refusal/lone-job fallback. Actual visible 16-GiB cgroup limit read. No reservation or cross-machine lock claim. |
| P0: fix independently reproduced CLI/upgrade regressions | Codex cloud | Fixed content-dedup loss in follow (101 identical lines), legacy log root loss, and XDG hiding legacy config/env with retained DB. New real CLI tests pass on host and private Linux; byte-cursor follow has explicit bounds/gaps and fail-closed redaction. |
| P1: global install + repo manifest + local overrides | Product/config owner, unassigned | Limited schema-1 explicit trusted snapshot import works with two ordinary clones. `.setu.json` stays inert. Complete [portable-manifest proposal](portable-project-manifest.md), automatic following/digest revocation/native shell contract remain future work. No repo-driven global cleanup or secret values. |
| P1: native platform outcomes, not cross-build parity | Platform/release owners, unassigned | [Matrix](platform-matrix.md) and [shortest native runner plan](native-runner-plan.md) cover macOS 26 arm64/Intel, Linux desktop/server, managed Linux, native Windows, real WSL. Mac/Windows/WSL unavailable; Windows Unix compile gaps and WSL host-writer proof remain. |
| P1: stable process handles and log edge contracts | Linux/log owners, unassigned | Pidfd adoption and hostile/unknown process evidence need native qualification. Append-follow passed; rotation/rewrite capture is limited, multiline streaming refuses; snapshot redaction across tail boundaries needs review. |

## Exact `5ab8a51` checkpoint receipts (historical)

All unfiltered suites retain **zero ignored tests**, with zero build warnings:

| Runner | `1f18467` unchanged | `dae34f3` unchanged | Candidate |
| --- | --- | --- | --- |
| Restricted managed host, parallel | 340 / 36 | 322 / 61 | 326 / 61 |
| Private native Linux, non-root, parallel | 340 / 36 | 378 / 5 | 381 / 6 |
| Private native Linux, non-root, serial diagnostic | not rerun | not rerun | 383 / 4 |

Cells are **passed / failed**, not green-suite claims. Four remaining serial cases need
Darwin app/onboarding (`ditto`). Two candidate parallel cleanup failures explicitly print
unknown live cwd (PIDs 2005/9553), then pass serially; the denial's underlying cause is
unproven. The historical transaction test's missing diagnostic was improved without
changing its expectation. Its earlier failure remains unexplained.

The previous blanket classification of 57 failures as managed-only was too broad.
PID 1 refusal explains representative guard stops, but diagnostic precedence and fixtures
that never reach fault injection must be assessed individually. No failures were renamed
skips. Earlier root/noexec container profile failures remain recorded with their concrete
fixture-profile causes; the final runner uses ordinary non-root private writable fixtures.

These full-suite counts predate the narrow cwd-exit follow-up; a new full suite was not
run for it. New evidence supersedes the absence of a known cwd-race mechanism, not the
historical failures or native gaps.

Detailed commands, platform scope, exact failure mechanisms, no-guess decision and test
receipts: [checkpoint-verification.md](checkpoint-verification.md).
Machine-readable hashes/counts: [checkpoint-receipts.json](checkpoint-receipts.json).
Raw logs, regression receipts and private-runner Dockerfile/harness:
`/workspace/setu-checkpoint-receipts/`. Operator fallbacks: [cloud-mode.md](cloud-mode.md).
Official process/WSL/PID references: [linux-process-evidence.md](linux-process-evidence.md)
and [native-runner-plan.md](native-runner-plan.md).

## Targeted cwd-exit follow-up

[Exact results and short handoff](cwd-exit-followup.md),
[numeric evidence / hashes](cwd-exit-receipts.json); raw receipts:
`/workspace/setu-cwd-followup/`. Across five bounded phases: **672 fixture executions,
667 passed / 5 failed / 0 ignored**; all early failures retained. Both isolated fixtures
and serial pairs passed without extra no-op churn. Both named fixture types reproduced
cwd ENOENT while a process exited. One nested event began with R; its first post-decision sample (+39 microseconds) showed
same-start-tick Z, and the next (+1.4 ms) found it absent; a scratch event was a reaped no-op child of the harness.

The narrow fix rechecks only cwd ENOENT, with 1/4-ms retry sleeps and positive exit proof.
Persistent live/unknown or changed identity still refuses; EACCES behavior is unchanged.
The latest **120 / 0** phase recorded 14 positive-exit observations, two requiring 1-ms
sleep. Two new deterministic tests cover positive exit and refusal/reuse contracts;
final adapter tests **5 / 0**, zero ignored, zero build warnings. Two final CLI core
runs passed: private Linux actual cleanup **VERIFIED**; managed host **BLOCKED** with
retention, doctor exit 1. No native/full-suite/hosted workflow was run.

Earlier two identity-read refusals lacked errno and did not recur in the later detailed
phase; one immutable baseline failure is unclassified. They remain open, not renamed
fixture skips. The prototype's aggregate exit propagation was corrected in the checked-in
reproducer and verified with an explicitly failing stub; product counts come from the
recorded per-invocation libtest results, never the stub. Full-parity release remains NO-GO.

## Supplied Mac evidence and practical limits

The parent session observed one heavy slot for new invocations; two old jobs were not
stopped, existing waiters could retain old config, and shrinking to slot zero could hide
old slot one. The latest autoremove report skipped 78 capped candidates. A prior sweep
timed out after one hour and the next evaluation said already running. 16 GiB free and
load about 41 was temporary recovery, not a durable fix. These are parent-supplied facts,
not measurements or changes made to the Mac by this session.

The first cloud phase's inert Linux process stubs did not qualify active-use safety.
The strict adapter now preserves unknown-use files. Direct namespace creation on the
managed host is blocked (`uid_map` read-only); its supported existing rootless Docker
runtime provided private-scope positive cleanup evidence without privileged flags,
remounts or security changes. Other users/namespaces on shared storage remain outside
that proof. WSL deletion remains refused pending Windows-host evidence.

Budgeting is cooperative; an uninterruptible filesystem call or guarded removal already
underway can outlast the budget while serialization remains held. Explicit plan/apply
retain three-/six-hour cooperative budgets. Mixed old/new wrappers or separate state
roots do not share the new admission protocol. Native Desktop/DNS/service outcomes and
Windows adapters remain real gaps. No general platform layer or new CI was introduced.

# Setu engineering ledger

Updated 2026-12-03. Implementation owner: Codex cloud session. Current Windows lane:
`feat/windows-cli-core`, based on `646d257`; preserved reference branch:
`feat/linux-cloud-core`, artifact builds from exact `cae57c2`, after `5ab8a51` / `dae34f3` / `1f18467`; installed/upstream baseline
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
| P1: stable process handles and log edge contracts | Linux/log owners, unassigned | Pidfd adoption and hostile/unknown process evidence need native qualification. Append-follow passed; rotation/rewrite capture is limited, multiline secrets are redacted line by line; snapshot redaction across tail boundaries needs review. |
| P1: cloud builds for all supported/requested targets; separate compilation, format checks and native proof | Codex cloud | Exact `cae57c2`: 6 CLI target builds + universal Mac CLI container verified; Windows GNU/MSVC x64 and MSVC ARM64 checks fail with 155 source errors; SwiftUI app toolchain absent. Two musl builds retain one warning each. No Mac access or new runtime suite. [Build matrix](cloud-build-matrix.md). |
| P1: a real Windows CLI without unsafe runtime stubs | Codex cloud implementation; native Windows/release owner unassigned | Explicit inspection-only x64 GNU and ARM64 gnullvm PE builds; real manifest/local override and Git inventory, nonzero runtime/mutation/cleanup refusal. Host contracts pass; native execution unavailable. Default Windows runtime compile remains blocked. [Capability scope and next acceptance](windows-inspection.md); exact final receipts accompany this lane. |

## Windows inspection follow-up

This separate lane preserves the six-target `cae57c2` archives and old evidence.
It shares schema/repository code and adds small process/location/private-write
boundaries, not a general platform rewrite. Read-only Windows builds require
explicit `--no-default-features --features inspect-only`; normal Windows runtime
builds deliberately fail. Doctor exits 1 and all cleanup/mutation/runtime commands
refuse, including force/apply flags. Unknown Windows ownership/live use never
becomes eligibility. This is a partial build outcome, not full Windows parity.

Current host evidence: 56 inspection tests and 35 selected shared/default-Unix
regression tests pass with zero warnings/ignored. The actual inspection CLI passes
two unrelated disposable-repo contracts on Linux, including unchanged fixture
hashes, dirty/locked retention, inert commands, local overrides, redirected Git
environment and recorded owned-query timeout. Windows test harness compilation is
not execution; POSIX-only fixture coverage is listed explicitly. The full Linux
suite was not rerun and its historical failures remain unresolved.

See [Windows capability matrix and native recipe](windows-inspection.md) and
[exact receipts](windows-inspection-receipts.json) for final source/commands/hashes.
Implementation/build SHA: `7a105720db58b8a338e8a285106fefb82fe369c3`.
Final x64/ARM64 cross-builds, MSVC type-check and x64 test-harness cross-link pass
with zero warnings. The 56/35 host test counts above are confirmed at this exact
source; 358 default-runtime tests were explicitly filtered, not skipped as passed.
All 47 old checksummed reference files and the original bundle still match;
the reference checkout remains clean. Native Windows,
macOS and real WSL remain unavailable/unqualified. No Mac, install, push, publish,
workflow/settings change, paid runner or old Library helper retry. Full-platform
release decision remains **NO-GO**.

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

## Cloud artifact build checkpoint

Build source remains exact `cae57c2367e1aaed0543eca665223a519290d0d7`; this follow-up
changes documentation only. [Matrix + full checksums](cloud-build-matrix.md),
[machine receipts](cloud-build-receipts.json), [future native recipe](cloud-build-native-recipe.md).
Raw build/toolchain logs and deliverable archives: `/workspace/setu-platform-builds/`.

All six CLI target builds exited 0: macOS arm64/x86_64, Linux GNU x86_64/arm64 and static
musl x86_64/arm64. A seventh binary archive contains a standard universal Mach-O CLI
container with both thin payloads preserved exactly. Format, load dependencies/rpaths,
ELF symbol versions, archive members/executable modes and SHA-256 hashes were verified.
Only x86_64 Linux GNU/musl version smoke checks ran; no cleanup/full Linux suite or native
Mac/Windows/WSL execution occurred. Native GNU x86_64 requires glibc 2.39; ARM GNU
requires 2.28 by ELF metadata. Mac CLI load commands declare macOS 15 minimum; generated
SDK 27 metadata does not mean a SwiftUI SDK 27 toolchain exists here. No Developer ID,
notarization or native signature qualification. Musl emits one retained time_t warning
per architecture; the other four target builds have zero warnings.

Windows GNU/MSVC x64 and MSVC ARM64 cross-target checks each reach Setu and fail with
155 POSIX/Unix source errors; no `.exe` is manufactured. Providing real resource
compilers resolved an initial setup issue, not those source gaps. macOS Setu.app requires
Swift 6.2/macOS 26 frameworks/build tools absent here (`swift` exits 127); CLI cross-builds
do not represent a complete app release. No supported native runner besides the excluded
Mac was available. Native recipes are proposed only; no workflow/settings change,
paid runner, push, release publication, Mac access/installation/preparation or source
rewrite occurred. Global CLI + portable snapshot + local override behavior is unchanged.

The recommended full SDK image briefly exhausted disk and interrupted an ARM attempt.
A digest-verified public OCI SDK layer was instead extracted into workspace without
unneeded docs, and supported cargo-zigbuild 0.24.1/Zig 0.17.1 resolved initial linker-flag
failures. These retries and failures remain in receipts; no isolation/permission changes.

Library source save is unconfirmed with no ID; read-only search/recent listing found no
matching item. The prescribed upload helper's separate read-only discovery returns
HTTP 401. No uncertain write or alternate route was retried. Cloud artifacts are ready
for delivery, but Library availability is a remaining delivery blocker. Full platform/
feature-parity release remains **NO-GO** despite successful POSIX CLI builds.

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

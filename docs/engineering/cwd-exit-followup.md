# Targeted Linux cwd-exit follow-up

2026-12-03. Base: cloud checkpoint `5ab8a51`. Scope is the two named parallel failures,
not a new portability rewrite. All builds and fixtures run in cloud. No Mac access,
installation/change, push, hosted workflow, paid provisioning or permission expansion.

## Mechanism established

Both named fixtures were independently repeated, then paired serially and at two test
threads in the existing private rootless Ubuntu 24.04 runner. The immutable checkpoint
binary was retained. Separate diagnostic builds added opt-in test-only metadata, sampled
only after the cleanup guard selected its outcome. No cwd targets, argv, comm, executable
paths, environment values or raw `/proc` files enter the evidence.

A diagnostic nested-repository failure observed PID 51265, start ticks 672184, initial
state R, cwd errno 2 (ENOENT). The first post-decision sample (+39 microseconds from sampling start) showed Z with the
**same start ticks**; the next (+1361 microseconds) found it absent. The scanner retained the fixture.
A scratch-merge failure observed PID 33604, start ticks 696110, state R and cwd ENOENT;
the first post-decision sample found it absent (+16 microseconds from sampling start). Its parent PID 9 matched the harness PID,
which ran/reaped the controlled short-lived no-op children. This establishes ordinary
process-exit interference in both fixture types. It does not retrospectively identify
what happened to historical PIDs 2005/9553, for which no such metadata was retained.

This is a real conservative availability race in the process adapter, triggered by test
process activity, not evidence that a live-user protection should be removed. Linux's
`proc_cwd_link` returns ENOENT when a task has no fs; `do_exit` calls `exit_fs` before
`exit_notify`. That order supports the observed brief runnable-stat/missing-cwd window.
Sources: [Linux v6.18 proc implementation](https://github.com/torvalds/linux/blob/v6.18/fs/proc/base.c#L210-L225),
[Linux v6.18 exit order](https://github.com/torvalds/linux/blob/v6.18/kernel/exit.c#L900-L924).
The running kernel is 6.18.64; source corroboration is not a claim of kernel tracing.

## Narrow change

After a cwd **ENOENT only**, recheck stat immediately, then after 1 and 4 milliseconds.
Continue only after confirmed absence or a non-live state with unchanged start ticks.
A live process after the bounded recheck, unreadable/malformed identity or PID replacement
still refuses. Permission-denied cwd behavior is retained. The configured 5 ms is a
sleep budget; scheduling and filesystem latency are not a hard wall-clock deadline.
No UID is excluded, and no force, claim, dirty, unpushed, proof, grace, cap or cancellation
policy changes. Two deterministic regression tests cover exit transitions, persistent
live/unknown evidence and replacement identities.

## Exact results

Each row preserves every selected fixture outcome; zero tests were ignored. These are
bounded targeted repeats, not fresh full-suite results. At most two containers ran at
once, with at most two fixture threads and two no-op workers per container. The no-op
workers waited/reaped every child. Each test invocation had a 45-second timeout.

| Phase / raw JSONL | Fixture executions | Passed / failed | Observation |
| --- | --- | --- | --- |
| Immutable `5ab8a51`, `unchanged-repeats.jsonl` | 144 | 143 / 1 | Both isolated groups and serial pair pass; one parallel nested failure lacks detailed error |
| Instrumented unchanged behavior, `diagnostic-repeats.jsonl` | 144 | 143 / 1 | Nested cwd ENOENT exit race captured |
| Extra bounded exit comparisons, `diagnostic-extra-repeats.jsonl` | 120 | 118 / 2 | Scratch cwd ENOENT exit race captured; separate nested identity-read refusal |
| First bounded-exit patch, `patched-repeats.jsonl` | 144 | 143 / 1 | Five positive-exit observations; remaining failure is an identity-read refusal |
| Patch with stat diagnostics, `stat-evidence-repeats.jsonl` | 120 | 120 / 0 | Fourteen positive-exit observations, including two **1-ms retry** successes; no stat error occurred |

In the last phase, scratch scans at PIDs 80468 and 96468 each observed a direct child
with cwd ENOENT, actually slept 1 ms, then confirmed Z with the original start ticks.
Their fixtures passed. This directly exercises the new retry rather than inferring it
from a passing rerun. A longer exit delay can still produce a correct refusal after the
bounded recheck; availability is not guaranteed under arbitrary churn.

The two identity-read refusals lacked errno in early phases. The later 120 detailed
executions did not reproduce one, so their cause remains **UNRESOLVED**; no speculative
stat-error bypass was added. The immutable baseline's additional failure is unclassified.
This task does not revisit the historical transaction assertion or claim the default
parallel/full suite is green.

Final focused adapter tests: **5 passed / 0 failed / 0 ignored**, 384 intentionally
unselected by the explicit module filter; includes two new deterministic regressions.
An initial mistyped module filter selected zero and was not treated as verification;
`procinfo::sys::tests` is the corrected filter. Final test/CLI builds had zero warnings.

Both final `linux-cloud-e2e.py` entry-point runs exited **0** against two temporary repos:
private Linux performed **VERIFIED cleanup**, doctor exit **0**; the restricted managed
host preserved files with **BLOCKED cleanup** at unreadable PID 1, doctor exit **1**.
Claims/force protection and the existing clean-host workflow remain exercised. No broad
suite, heavy-admission rewrite or native-platform run was added.

The prototype harness recorded and counted each nonzero libtest outcome but initially did not
propagate an aggregate failure exit. The checked-in
[reproducer](../../crates/setu/e2e/linux-cwd-repeats.py) now does. A deliberately failing
stub returned aggregate exit **1**; its synthetic failures are not product test results.
The current reproducer is derived from the bounded investigative prototype; per-phase
metadata fields evolved and are retained as emitted, not backfilled.

[Machine-readable receipts](cwd-exit-receipts.json) contain per-group counts, numeric
process evidence, binary/source/log hashes and limitations. Raw logs, source snapshots,
immutable/instrumented binaries and the investigative harness are in
`/workspace/setu-cwd-followup/`. The existing private-runner Dockerfile/profile is described
in [checkpoint verification](checkpoint-verification.md). Reproduce only inside its
inspectable private PID namespace **and private disposable workspace**, for example:

```sh
python3 crates/setu/e2e/linux-cwd-repeats.py /absolute/path/to/test-binary review-label
# Bounded additional comparison: 40 scratch-only + 40 paired invocations with no-op workers.
python3 crates/setu/e2e/linux-cwd-repeats.py /absolute/path/to/test-binary review-label exit-stress
```

## Short handoff

- Linux owner: review the narrow ENOENT positive-exit recheck and its metadata/test receipts.
  Preserve fail-closed handling; neither unknown identities nor EACCES became deletable.
- Remaining Linux work: classify identity-read refusals if reproduced with errno, and the
  prior transaction assertion, before claiming full/default-parallel qualification.
- Platform owner: native macOS, Windows and real WSL remain unavailable. No native runner
  was supplied or started. Full-parity release remains **NO-GO**; do not use the Mac,
  provision a paid runner or start hosted workflows under this authorization.
- Global binary, explicit repo snapshot and local overrides remain unchanged. No UI,
  configuration redesign, cleanup policy expansion or permission change was made.

# Cloud portability checkpoint receipts

2026-12-03, cloud-only branch `feat/linux-cloud-core`, patch base `dae34f3`.
Full-platform release decision: **NO-GO**. This is a reviewable Linux checkpoint, not
native macOS/Windows/WSL qualification. No push, PR, deployment, paid provisioning,
GitHub workflow, Mac access/installation or Quivly change occurred.

## Same runner comparisons

Every count is from an unfiltered suite; **zero tests ignored**. A failing suite remains
failed, including the four Darwin-only app/onboarding fixtures. Builds had zero warnings.

| Scope / execution | `1f18467` unchanged | `dae34f3` unchanged | Candidate |
| --- | --- | --- | --- |
| Managed host, default parallel tests | 340 pass / 36 fail | 322 pass / 61 fail | 326 pass / 61 fail |
| Private Linux, UID 1000, default parallel tests | 340 pass / 36 fail | 378 pass / 5 fail | 381 pass / 6 fail |
| Private Linux, UID 1000, serial diagnostic run | not rerun | not rerun | 383 pass / 4 fail |

Restricted-host logs: `unchanged-1f18467-tests.log`, `patched-dae34f3-tests.log`,
`restricted-candidate-tests.log`. Normal logs: `normal-nonroot-1f18467-tests.log`,
`normal-nonroot-dae34f3-tests.log`, `normal-candidate-tests.log`,
`normal-candidate-serial-tests.log`. All live under `/workspace/setu-checkpoint-receipts/`.
The committed [machine-readable index](checkpoint-receipts.json) preserves hashes/counts.

Mechanism evidence, rather than failure-name changes:

- On the restricted host, representative removal tests stop at an unreadable live PID 1
  cwd before deletion. Both caller and PID 1 have UID 1000; the observed denial is EACCES.
  Matching ownership is insufficient. The exact security mechanism causing it is unproven.
- Four Linux failures invoke Darwin `ditto` or expect its bundled-app onboarding outcome.
  These are platform fixture failures, retained without disabling tests or manufacturing
  a successful app copy. They require native macOS execution.
- The original `dae34f3` private-Linux parallel run had one transaction fault-injection
  assertion failure. Its old assertion omitted the actual error. The same immutable binary
  passed in isolation; the cause remains **UNRESOLVED**. The candidate adds error detail
  to the assertion without changing its expected behavior. It passes candidate parallel
  and serial runs. Passing reruns do not retroactively explain that original failure.
- Candidate parallel failures beyond Darwin were scratch-merge autoremove and nested-repo
  archive cleanup. Both printed explicit unknown-live-cwd refusals (PIDs 2005 and 9553).
  They pass serially. This establishes the refusal mechanism and a concurrency-sensitive
  observation, not the reason those PIDs lacked cwd or a general concurrency guarantee.
  Files were retained. Investigate exit/exec/process-evidence races before declaring the
  default-parallel suite green; do not omit such PIDs to make it pass.
- The earlier ledger's blanket classification of 57 failures as managed-only was too broad.
  Short-circuited guard checks can change expected diagnostics or prevent fault-injection
  fixtures reaching their target phase. The above independent normal/serial receipts narrow
  the uncertainty; they do not reclassify every failure without its error mechanism.

## Reproduced and corrected behavior

Three environment-independent regressions were reproduced through actual CLI/daemon
entry points. The receipts retain the failing original outputs:

1. Content-deduplicated `logs -f` reported 100 of 101 identical lines; the baseline reported
   101. Validated byte cursors now preserve ordinary append repetitions/bursts, with complete
   line redaction, bounded replies and explicit rotation/truncation gaps.
2. A retained legacy Linux DB still listed its run while its historical logs became
   inaccessible at the new path. Retained installations now keep their historical log root.
3. Setting `XDG_CONFIG_HOME` hid legacy project config while retaining the old DB. Legacy
   state now retains its config/env registration root as well. New installs still use XDG.

`reproduced-cli-regressions.json` and `reproduced-xdg-regression.json` contain before-fix
receipts. New log-follow and legacy-upgrade e2e scripts verify the corrected global CLI.
The Linux process adapter also rejects filtered/unidentified proc mounts and a mismatched
`/proc/self` PID mapping. A focused parser test covers numeric/textual hidepid filters.
No UID-based exclusion or missing-evidence bypass was introduced.

## Supported private Linux runner

The existing documented rootless Docker daemon was reachable on `/var/run/docker.sock`.
This was an already available local runtime, not a newly provisioned paid/native host.
Image `setu-private-linux-fixtures:ubuntu24` is Ubuntu 24.04 plus Git/Python/CA certificates;
image ID `sha256:34d068fcefae246d7481cc4ddf5ab2d44c9a819a0b415b774141b99ed2877e71`.
The build Dockerfile and harness are retained in `normal-runner/` alongside the receipts.

Runtime: `--rm --init --user=1000:1000 --network=none`, private PID namespace and writable
private fixture layer, read-only binary/source inputs. No privileged/capability/host-PID
flags, remounts, security changes, host-library substitution or cleanup outside fixtures.
Immutable baseline/candidate source exports mount at their compiled manifest paths for
unit-test recipe fixtures. Tests use their own disposable HOME/SETU_HOME/repositories.
They execute native Linux binaries; no cross-compilation or emulation qualifies another OS.

A first Debian image mismatched host glibc; Ubuntu 24.04 resolved that runtime mismatch.
An initial read-only/tmpfs profile denied executable fixture shims (`noexec`) and a root
user invalidated a mode-000 permission fixture. These failed probes remain in receipts.
The supported final profile uses a non-root user and ordinary private writable layer;
no managed-host mount/security setting was relaxed. Requested container limits were not
assumed: actual visible memory was **16 GiB**, not an independently imposed 2-GiB cap.

Reproduce the final suite from this workspace (Docker environment overrides cleared):

```sh
env -u DOCKER_HOST -u DOCKER_CONTEXT -u DOCKER_TLS -u DOCKER_TLS_VERIFY \
  -u DOCKER_CERT_PATH docker --host=unix:///var/run/docker.sock run \
  --rm --init --user=1000:1000 --network=none \
  --mount type=bind,src=/workspace/setu-checkpoint-receipts/normal-runner,dst=/fixtures,readonly \
  --mount type=bind,src=/workspace/setu-checkpoint-receipts/normal-runner/source-candidate,dst=/workspace/setu,readonly \
  -e HOME=/tmp/user -e SETU_HOME=/tmp/setu setu-private-linux-fixtures:ubuntu24 \
  sh -c 'mkdir -p "$HOME"; /fixtures/tests-candidate --test-threads=1'
```

The normal runtime still cannot prove absence of another host/container writer on a shared
volume; the qualified fixtures reside exclusively in its private layer. Ordinary multi-user
hosts may deny unrelated system-PID reads and correctly refuse cleanup under today's contract.

## CLI entry-point results

`normal-candidate-cli-lanes.jsonl` records commands, exit codes, stdout and stderr. All six
lanes exited **0**, using the global candidate binary from unrelated disposable repos:

| Script | Observed outcome |
| --- | --- |
| `linux-cloud-e2e.py` | Two ordinary clones, trust/import + local overrides, create/list, real HTTP setup/procs, claim/release, current/history secret redaction, memory headroom, preview + **VERIFIED actual disk cleanup**, foreground shutdown |
| `log-follow-e2e.py` | Repetitions and 50k-line bursts delivered once, partial lines withheld, current/historical canaries redacted, forged mid-line cursor refused, truncation announced, unreadable redaction fails closed |
| `linux-upgrade-e2e.py` | Real baseline-created DB/run/config/env/logs retained and accessible with XDG config set and unset |
| `cloud-projects-e2e.py` | Unrelated bare fixtures, 36-run bounded scan, persisted cursor after restart, one eligible removal, dirty/unpushed/claim/pin retention, daily-cap short circuit |
| `heavy-e2e.sh` | Concurrent limit, pressure, nesting, exit status, owned signal shutdown, wait timeout |
| `heavy-resize-e2e.py` | Existing waiter expands/shrinks, old high slot stays visible, unknown pressure blocks extra jobs, updated wait timeout honored |

`restricted-candidate-core-e2e.log` also exited 0 for the core workflow, but explicitly
reported cleanup **BLOCKED** and doctor exit **1** at unreadable PID 1. It proves retention
and refusal, not successful deletion. Follow and legacy-upgrade e2e passed there too.
Existing evaluation deadline/kill/reap and dropped-owner serialization tests pass; bounded
cleanup and heavy admission guards were preserved.

## Release gates and next owners

- **P0, Linux implementation owner:** explain default-parallel transient cwd refusals and
  the historical transaction assertion before claiming an unfiltered Linux suite green.
  Preserve refusal on unknown use; add deterministic evidence tests only after identifying
  the mechanism. Stable pidfds and checked coverage remain native adapter work, not a
  broad framework or a reason to skip processes.
- **P0, platform/release owner (unassigned):** use the shortest [native runner plan](native-runner-plan.md).
  macOS 26 arm64 + Intel, native Windows and a real WSL2 distro are unavailable here.
  Windows native has pre-existing Unix socket/signal/file/shell compile gaps; source audit
  is not a native build receipt. Full parity is **NO-GO**.
- **P1, product/config owner:** keep global install + schema-1 explicit snapshot import +
  host-local overrides. The complete [portable-manifest design](portable-project-manifest.md)
  remains a proposal; automatic following/trust revocation/native shell semantics are open.
- **P1, log owner:** append-follow is qualified within stated bounds, not arbitrary rewrite/
  rotation capture. Multiline streaming is refused. Snapshot log redaction across tail
  boundaries and the broader secret-at-rest model need independent qualification.

Official references and their implications are linked in
[Linux process evidence](linux-process-evidence.md) and [native runner plan](native-runner-plan.md).
No new CI workflow was started or added; this repository's intentional CI policy remains
in force until the user authorizes a concrete native verification run.

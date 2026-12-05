# Linux process evidence: observed restrictions and adapter gaps

2026-12-03; inspected baseline cloud commit `dae34f3`. Research/read-only probes by the
Linux evidence lane. No process tracing, privilege changes, namespace changes, production
code changes, or destructive operations were performed by this lane.

## First useful verdict

The cwd denial on this runner is real, including for another process with the same UID.
Keeping files when that evidence is missing is correct. It does **not** establish that
every newly failing fixture is an environment-only failure, and the guard will also block
ordinary unprivileged Linux hosts with unreadable live system processes. Successful cleanup
still needs a native, fully inspectable execution scope and disposable workspace.

There is also a source-level missing-coverage hole: an enumerated PID list containing
the caller is not proof that procfs exposed every relevant PID. Mount filtering must be
checked before the list can authorize cleanup. This is separate from the observed cwd
permission failure and can be corrected without relaxing it.

## Exact read-only receipts

One Python probe observed:

```json
{
  "self_pid": 141917,
  "self_uids": "Uid:\t1000\t1000\t1000\t1000",
  "pid1_uids": "Uid:\t1000\t1000\t1000\t1000",
  "pid1_cwd": {"errno": 13, "error": "Permission denied"},
  "proc_mount_options": [{
    "root": "/",
    "mountpoint": "/proc",
    "mount_options": "ro,nosuid,nodev,noexec,relatime",
    "super_options": "rw"
  }]
}
```

A second independent read-only probe observed caller PID `165184`, `/proc/self` resolving
to `165184`, and `/proc/self/ns/pid` resolving to `pid:[4026532209]`. Reads of both
`/proc/1/ns/pid` and `/proc/1/cwd` failed with errno **13 / EACCES**. Its own cwd was readable
as `/workspace/setu`. No `hidepid` option was present in the captured `/proc` mount record.
The read-only mount setting is not proof of the reason a readlink operation was denied.

These receipts prove same-UID read denial; they do not identify dumpability, user-namespace
capabilities, or a particular security module as its root cause.

## Official contracts and the smallest safe options

1. **UID equality is insufficient.** `/proc/PID/cwd` readlink uses a
   `PTRACE_MODE_READ_FSCREDS` access check. The ptrace algorithm also considers target
   real/effective/saved IDs, dumpability, capabilities in the target's user namespace and
   security modules. Do not skip unknown processes merely because their UID differs,
   or treat matching UID as proof that the scan must succeed. Preserve a structured
   unknown result and the concrete failing PID/operation. [cwd manual](https://man7.org/linux/man-pages/man5/proc_pid_cwd.5.html),
   [ptrace access algorithm](https://man7.org/linux/man-pages/man2/ptrace.2.html).

2. **Enumeration can be filtered.** Kernel documentation specifies `hidepid=2` /
   `invisible` and `hidepid=4` / `ptraceable`, both of which can omit process directories.
   `subset=pid` hides non-task entries; it is not itself the same PID-filtering option.
   `checked_cwds` in `dae34f3` verifies only that its numeric PID is present. Reject unknown
   or filtered procfs mount coverage rather than accepting that as a complete scan. Start
   with a small Linux mount-evidence parser plus deterministic tests for numeric/textual
   filtering options; no remount or permission change is needed. [Kernel procfs mount options](https://docs.kernel.org/filesystems/proc.html#mount-options).

3. **Procfs and PID namespace mapping are distinct.** A procfs instance shows processes
   visible to the namespace of its mounter, not necessarily the namespace of the reader.
   `/proc/self` returns the caller's PID as mapped by that procfs instance. Validate that
   identity mapping before relying on numeric `/proc/<getpid()>` lookups; mere numeric
   membership can collide. A scope with external writers on shared storage is not made
   safe solely by creating a private PID namespace. [PID namespaces and procfs](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html).

4. **Start ticks are useful rechecks, not an atomic handle.** The current parser uses the
   documented starttime field 22 and clock-tick conversion; retaining raw ticks with boot
   identity would make the contract easier to audit than an epoch-time facade. Rechecking
   a PID's start value limits stale/recycled-PID errors, but does not eliminate a race
   between a final recheck and a numeric signal. This is a residual design limitation,
   not a race reproduced by this lane. [stat field definitions](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html).

5. **Pidfds are the Linux-native stable-reference option.** `pidfd_open` is available since
   Linux 5.3 and supports polling/waiting; permissions and kernel support remain relevant.
   `pidfd_send_signal` avoids numeric PID-reuse signal races. Its process-group flag was
   added in Linux 6.9, so it cannot be assumed on older supported kernels. A narrowly
   scoped Linux owned-process handle is preferable to a general cross-platform framework.
   Do not silently fall back to an unproven numeric/group signal if stable-handle proof
   was required. Pidfds do not prove cwd coverage or discover hidden processes.
   [pidfd_open](https://man7.org/linux/man-pages/man2/pidfd_open.2.html),
   [pidfd_send_signal](https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html).

## Shortest meaningful Linux qualification

- **Normal lane:** use an already-authorized native Linux runner with a fresh disposable
  workspace and an already-supported private, inspectable task/PID scope. Record procfs
  mount/filter evidence, namespace mapping, caller identity and whether every enumerated
  live cwd is readable. Do not grant new capabilities, alter dumpability/security policy,
  remount procfs, or ignore unknown PIDs just to obtain a green test.
- Use the global `setu` binary and normal CLI entry points against two disposable repos.
  Verify successful declared-output cleanup only after positive coverage evidence; test a
  real same-user process inside the fixture blocks deletion, then stop/reap only that
  recorded child and retry. Preserve dirty/unpushed/claim/cap/fresh-proof safeguards.
- **Restricted lane:** keep this runner's existing restrictions. Verify the same fixture
  is retained with an explicit unknown-coverage reason, including under force/unmanaged
  options. Test a filtered mount with parser fixtures unless a separately authorized
  runner already provides it; do not change this runner's mount or security configuration.
- Record unavailable coverage as **BLOCKED**, platform-only cases as **NOT RUN / reason**,
  and reproducible output/assertion differences as failures until their mechanism is
  traced. A permission denial explains a guard result; it does not by itself explain every
  downstream state-machine assertion or constitute successful deletion coverage.

Release decision from this evidence alone: **do not qualify successful Linux deletion or
full portability yet**. The current restricted refusal is supported; normal-scope deletion,
filtered-enumeration refusal and native identity/signal contracts remain separate gates.

## Integrated checkpoint update

The candidate adds mount-filter/root and `/proc/self` PID-view validation with a focused
parser regression test. It retains strict unreadable-live-cwd refusal; no UID-based skip
was added. The supported local rootless Docker runtime then produced a real successful
CLI cleanup receipt in its private Linux namespace/workspace. See
[checkpoint verification](checkpoint-verification.md) for exact successes and retained
failures. This supersedes the earlier lack of a normal-scope deletion receipt, while
leaving general host visibility, pidfd adoption and native macOS/Windows/WSL gates open.

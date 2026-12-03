# Shortest native verification plan

Updated 2026-12-03; source audit at `dae34f36b5ccae97abc21681a7220e3f318245e9`.
This is a proposed execution plan and source audit, not a native test receipt. No workflow,
paid runner, machine, distro, service or deployment was started by this lane.

## First checkpoint: availability and release verdict

The parent's read-only inventory for this session found the current managed Linux cloud
computer active, the user's Mac excluded by instruction, and other cloud computers offline.
There is no currently available, authorized native macOS, native Windows or real WSL runner.
An offline computer is not evidence that it is a suitable OS or that running it is authorized.
No new machine, workflow or distro is to be provisioned under the present authorization.

The useful immediate verdict is **NO-GO for a full-parity release**. A supported local rootless Docker runtime now supplies an observed successful-deletion
receipt in a private Linux namespace/workspace; general desktop/server coverage remains
unqualified. macOS has shared-code
changes without native qualification; native Windows has source-level compile blockers;
and WSL host/guest semantics have not run. This does not prevent a cloud-only reviewable
checkpoint with explicit limitations. Native Windows implementation is a larger work item,
not a task that a different runner or cross-compilation flag can finish in a few hours.

## Minimal real matrix, run concurrently when already authorized

| Lane | Smallest suitable existing runner | First useful result | What it cannot establish |
| --- | --- | --- | --- |
| Restricted Linux | Current managed computer | Baseline/candidate CLI and unit comparisons, actual HTTP/jobs, safe refusal when process evidence is unknown | Successful deletion or native desktop/service integration |
| Normal Linux | Available local rootless Docker, Ubuntu 24.04, UID 1000, private namespace/workspace; separate desktop/server runner still needed | Same baseline/candidate binaries through CLI; require an actual `VERIFIED` cleanup receipt | Other users/namespaces or hosts sharing a volume |
| macOS | Existing **macOS 26 arm64** host with **Swift 6.2+** and suitable SDK/Xcode | Rust, Swift reply fixtures and disposable CLI lifecycle using the candidate binary | Intel runtime qualification, GUI/login service and resolver behavior unless explicitly exercised in a disposable native session |
| macOS Intel release lane | Existing **macOS 26 Intel** host | Same native Rust/Swift/CLI checks on Intel | A universal binary containing an Intel slice is not this execution receipt |
| Native Windows | Existing x64 MSVC Windows host, e.g. an authorized Windows Server 2025 runner | Native `cargo check` captures the current compile gap quickly; later adapters need native execution | Git Bash, WSL, Wine, or cross-compilation are not Windows-native behavior |
| Real WSL | Existing Windows host with an already installed/runnable **WSL2 distro**, treated separately from the native lane | Verify distro version, execute Linux CLI on its Linux filesystem, test host access and unchanged cleanup refusal | An installed WSL component or a generic Windows CI label does not prove a working WSL2 kernel/distro |

GitHub's current standard runner reference lists `macos-26`, `macos-26-intel`, and
`windows-2025`; use fixed OS/architecture labels and record the resolved image. Do not
assume a mutable `-latest` alias has the desired SDK/runtime. Jobs normally receive a new
VM, and running one may consume included or charged minutes; this plan authorizes none.
See [runner specifications](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)
and [hosted-runner execution](https://docs.github.com/en/actions/how-tos/manage-runners/github-hosted-runners/use-github-hosted-runners).

Although the current Windows image inventory lists WSL components, GitHub says nested
virtualization is not officially supported. A hosted Windows image therefore cannot be
promised as a dependable WSL2 lane. Prefer an already functioning authorized WSL2 host;
otherwise report WSL **UNAVAILABLE**, without installing/enabling/rebooting anything.
Sources: [official Windows image inventory](https://github.com/actions/runner-images/blob/main/images/windows/Windows2025-Readme.md),
[GitHub's virtualization limitation](https://docs.github.com/en/actions/concepts/runners/github-hosted-runners).

## Preflight and exact candidate checks

Record a settled candidate SHA and baseline SHA on the **same native runner**. Keep each
checkout's own `target/`; never share `CARGO_TARGET_DIR`. Record OS, architecture, kernel,
toolchains, Git/archive versions, filesystem type, process visibility, exact command,
exit code and complete output. Verify the tree is clean before testing. Preserve failures;
do not replace them with a green summary or silently skip their names.

For Linux/macOS, from the candidate checkout:

```sh
git rev-parse HEAD
git status --porcelain
uname -smr
rustc -Vv
cargo -V
git --version
tar --version # BSD tar may report its version differently; record the result
cargo build --locked
cargo test --locked
bash crates/setu/e2e/heavy-e2e.sh "$PWD/target/debug/setu"
python3 crates/setu/e2e/heavy-resize-e2e.py "$PWD/target/debug/setu"
```

Capture the failing exit status and continue independent lanes; avoid `set -e` discarding
later receipts. For the baseline, use an isolated checkout of its SHA on that same host,
repeat the same applicable commands, and compare assertion/error mechanisms, not counts
alone. A command absent from the baseline is an unsupported baseline feature, not proof
that the candidate works. Store/copy the tested binary outside either project fixture
and use it from unrelated directories to verify the global-install contract.

On Linux, use the existing disposable user entry-point workflow:

```sh
python3 crates/setu/e2e/linux-cloud-e2e.py "$PWD/target/debug/setu"
python3 crates/setu/e2e/cloud-projects-e2e.py "$PWD/target/debug/setu"
```

The first script distinguishes core success from `BLOCKED` versus `VERIFIED` deletion.
The older script still asserts successful deletion and must remain a failing receipt
where process evidence is missing. Do not give the daemon additional privileges or alter
isolation merely to force it green. A normal multi-user host can also have unreadable
system processes; successful cleanup must be observed, not inferred from its label.

For native macOS, first inspect the actual toolchain/runtime:

```sh
sw_vers
uname -m
xcode-select -p
xcrun swift --version
xcrun --sdk macosx --show-sdk-version
```

`apps/setu-swift/Package.swift` declares Swift tools 6.2 and deployment target macOS 26.
An older macOS runtime is not a valid substitute just because it can compile a target.
With the repository's expected Command Line Tools testing framework paths available,
run `bash scripts/test-swift.sh`. With full Xcode, also record a direct
`swift test --package-path apps/setu-swift` receipt. If the wrapper's hard-coded CLT paths
are absent, label that exact bootstrap failure; it is not automatically an app failure.
Run the existing worktree, autoremove, MCP, restart and daemon-exit e2e scripts against
the candidate binary in their disposable roots. Do not launch Setu.app to check UI.
Desktop/launchd/resolver qualification needs a separately authorized disposable native
session; it must never run on Mukul's Mac under this task.

Do **not** use `scripts/release.sh` as the candidate verifier: it fetches/builds
`origin/main`, rather than the local candidate, and has publishing behavior. The current
`dist-workspace.toml` also packages Darwin targets only.

On an existing Windows host in **native PowerShell**, preflight without changing it:

```powershell
[System.Runtime.InteropServices.RuntimeInformation]::OSDescription
[System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
$PSVersionTable.PSEdition
rustc -Vv
cargo -V
git --version
cargo check --locked --target x86_64-pc-windows-msvc
```

Require a Windows host/toolchain in the receipt, not a Linux host targeting MSVC. At
`dae34f3`, unguarded `std::os::unix` imports, Unix sockets, `/bin/sh`, `setsid`/`killpg`,
`flock`, fd-relative deletion, mode bits and symlinks occur in `api.rs`, `supervisor.rs`,
`heavy.rs`, `disk.rs`, `worktree.rs`, `project.rs` and other modules. Rust documents
[`std::os::unix` as Unix-only](https://doc.rust-lang.org/std/os/unix/). Do not stub these
operations to claim a compiling Windows product.

A Windows implementation needs small native evidence/transport/filesystem adapters while
sharing lifecycle policy: retained process handles plus creation-time identity, Job Object
ownership/termination, named pipes and ACLs, safe reparse-point/file-identity handling,
file locks and a defined command-shell/argv contract. The current manifest's POSIX command
strings and runtime `/bin/sh` also need an explicit portable/native command decision;
local overrides currently cannot replace proc commands. Microsoft distinguishes a PID's
lifetime from retained handles and exposes creation time under query access; Job Objects
provide owned-group management, including explicit breakaway and close semantics.
Sources: [process handles](https://learn.microsoft.com/en-us/windows/win32/procthread/process-handles-and-identifiers),
[creation times](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes),
[Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects).

For an already available real WSL host, read-only preflight from PowerShell:

```powershell
wsl --version
wsl --status
wsl --list --verbose
# Replace ExistingDistro only with a distro actually listed above as version 2.
wsl --distribution ExistingDistro --exec uname -smr
```

Microsoft documents the listing as reporting each installed distro's state and WSL
version. Do not install, convert, restart, unregister or enable a distro in this task.
Source: [WSL commands](https://learn.microsoft.com/en-us/windows/wsl/basic-commands).
Then build/run the Linux CLI workflow inside that distro, using a fresh Linux-filesystem
fixture and a separate fresh Windows-mounted fixture. Keep all state/worktree data
disposable. Verify the actual host-side HTTP URL too; a request inside WSL proves only
the Linux-side route. NAT and mirrored modes differ, so record the mode and actual tested
route without changing firewall/forwarding settings. See [WSL networking](https://learn.microsoft.com/en-us/windows/wsl/networking).

Microsoft recommends colocating Linux tools/files on the Linux filesystem for performance;
Windows-mounted files have different permission/metadata behavior. Windows applications
can access Linux files through `\\wsl$` with the default distro user's permissions, so
Linux ownership/mode bits alone cannot prove absence of Windows writers. Keep the current
WSL destructive refusal until the host evidence adapter is qualified; never relabel it
as successful cleanup. Sources: [filesystem interoperability](https://learn.microsoft.com/en-us/windows/wsl/filesystems),
[WSL permission semantics](https://learn.microsoft.com/en-us/windows/wsl/file-permissions).

## Separate regressions, expected absence and missing evidence

- **Reproducible shared-code regression candidate:** `cli.rs::logs` follows bounded
  100-line snapshots and deduplicates by content. A full window of identical lines can
  absorb newly appended identical lines; bursts over the window can be lost. This is
  unrelated to process restrictions and affects macOS too. Reproduce via `setu logs -f`
  and a disposable fixture; preserve redaction while fixing or gate release on it.
- **Expected Darwin-only absence:** app/onboarding tests needing Darwin tools cannot
  qualify those features on Linux. Keep their names and exact failures; no passed label.
- **Guard-dependent fixture blocked before its assertion mechanism:** inspect the first
  failing guard/error and operation record before calling it a policy regression. Missing
  process coverage must still retain files. Test shared policy with narrowly injected
  evidence separately from the real native adapter; neither receipt replaces the other.
- **Not yet implemented:** Windows native adapters, automatic manifest following/trust
  revocation, Linux Desktop/service/DNS equivalence and WSL Windows-writer proof remain
  gaps. Retain global binary + explicit repo manifest + local override direction.

The next few hours can produce a sound comparison, reproducible regression fixes and
native preflight receipts on **already available** suitable hosts. They cannot honestly
produce a full Windows port or native qualification when no native runner exists.

## Executed Linux checkpoint

See [checkpoint verification](checkpoint-verification.md) for the supported rootless runtime,
immutable same-runner comparison, full failure receipts and six passing CLI lanes.
No native macOS/Windows/WSL lane ran. This local result does not authorize starting CI
or imply that a shared multi-user host has complete process evidence.

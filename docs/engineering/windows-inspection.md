# Windows CLI: explicit inspection capability

Cloud-only branch `feat/windows-cli-core`, based on documentation checkpoint
`646d2579c7f3e25f3629aee15edd67e2d33a6ccc` and product reference
`cae57c2367e1aaed0543eca665223a519290d0d7`. This is a limited, opt-in CLI,
not a Windows runtime port or a release qualification. Existing reference
Linux/macOS archives and receipts remain separate and unchanged.

Exact implementation/build source: **`7a105720db58b8a338e8a285106fefb82fe369c3`**.
Subsequent receipt-only commits do not change its build inputs.

| Cross-build artifact | Archive SHA-256 | Native execution |
| --- | --- | --- |
| x64 GNU inspection ZIP | `8f03b042da93cea3fbac21ce69c6a84aef15e448d90bed9a56a9b7379b761cda` | Not run |
| ARM64 gnullvm inspection ZIP | `80c590ea239fe57164511b8ba8d8ec131e607200e49ae735c690a996289a9df7` | Not run |
| Exact source tar.gz | `c274deed0b35ff7fad8d9420e3a7e26ba30a6c79958963ee93934b298af38ca7` | Source only |

Both final PE builds exit 0 with zero warnings. Independent PE parsing and LLVM
readobj confirm executable PE32+, AMD64 `0x8664` / ARM64 `0xaa64`, console subsystem,
no non-system DLL names in the import tables, and empty certificate tables
(unsigned). ZIP payload hashes match the original binaries. This is format/import
verification, not native loader or dependency execution proof. MSVC type-check and
x64 GNU test-harness cross-link pass; neither is an MSVC executable or native test run.

Final exact-source Linux receipts: **56 / 0 / 0** inspection tests (passed / failed /
ignored), **35 / 0 / 0** selected shared Unix tests (358 filtered explicitly), zero
warnings. The two-repo CLI harness passes with identical fixture file hashes;
its owned direct-child timeout completes in 10.011 seconds with that recorded
incarnation no longer live. No full Linux suite was rerun. Every one of 47 old
checksummed reference files matches, the original bundle still hashes to
`eccb74d7a55dbf5606d3f49bd33ac09ccba41fd1bab1b8184d2e4a01b359c885`,
and the reference checkout remains clean at `646d257`.

## Product boundary

The reference Windows builds failed in 155 source locations across IPC, daemon,
DB, supervisor, cleanup, worktrees, heavy admission, setup and update code.
Changing POSIX ownership or liveness checks into successful stubs would not
produce a safe runtime. This slice shares real schema, naming, recipes and typed
Git queries while excluding that unimplemented runtime. Default Windows builds
deliberately fail with an explanatory compile error. Explicit selection is required:

```sh
cargo build --locked --release --target x86_64-pc-windows-gnu \
  --no-default-features --features inspect-only
```

`--version` labels the mode. Bare invocation prints help and performs no setup.
No daemon, login PATH capture, shell command, service or GUI is started.

| Capability | Inspection CLI behavior | Evidence / remaining gap |
| --- | --- | --- |
| Version/help | Real output, explicitly labeled inspection-only | Host entry point tested; PE execution untested |
| `doctor [--json]` | Reports supported/blocked capabilities; ownership/live use unknown; exit 1 | Never a green full-runtime report |
| `worktrees <checkout-or-bare> [--json]` | Real Git NUL-delimited inventory, including lock/prunable observations | No claim/process/eligibility proof; `cleanup_authorized=false` |
| `project inspect <checkout> [--overrides local.toml]` | Real schema-1 manifest validation and local override preview | No import, registration or project commands; native Windows path behavior untested |
| `recipes --shipped [name]` | Real bundled recipe inspection | No user recipe discovery or execution on this route |
| Create/adopt/claims/release/import | Error, nonzero, no mutation | Native state/ACL publication and single-writer IPC needed |
| Runtime, HTTP/MCP, logs, process lifetime | Error, nonzero | Named pipe/ACL transport, owned process handles/creation identity and Job Objects needed |
| Heavy admission/isolation | Error, nonzero | Native locks, memory limits and lifetime ownership needed |
| Cleanup preview/apply/restore/autoremove | Error, including force/apply/unmanaged flags | No eligibility evaluation; unknown coverage always retains everything |
| Secrets/private writes | Error | Windows ACL and atomic replacement contract needed; private write function fails before creating directories |
| Service/Desktop/local domains/update | Error | Native integrations absent; SwiftUI app still requires a supported Apple runner |

Cleanup retention here comes from a capability refusal. It is **not** evidence that
Windows active-process, claim, dirty/unpushed, grace, fresh-proof or daily-cap
guards have been implemented or exercised. Those existing Unix guards and bounded
scan/admission engines remain in the default Unix runtime. No bypass relaxes the
Windows boundary.

## Small adapters and shared behavior

`repository.rs` holds common repository identity/pattern rules and typed Git
queries, with a single shared Git environment-isolation helper. Default Unix
queries still use the existing cancellation/serialization engine. The inspection
adapter uses `std::process::Child`; Windows retains the created process handle,
not an assumed numeric PID ownership claim. Queries have a ten-second deadline,
bounded output and a kill/wait owner. This only owns the direct child. It does not
implement Windows process-tree containment, and native cancellation/drain timing
is unqualified. Fixed builtins disable paging, fsmonitor and automatic maintenance;
inherited repository redirection variables are removed. Git must be available on
PATH; missing Git, invalid/truncated output or query failure returns an error.

Paths containing spaces, newlines and Unicode survive the NUL inventory parser.
Non-UTF-8 inventory/metadata is refused explicitly. Git inventory is observational,
never destructive evidence. The implementation relies on standard process handles
and [Git's porcelain format](https://git-scm.com/docs/git-worktree#_porcelain_format),
with explicit child lifetime management because
[dropping Child alone does not wait or terminate it](https://doc.rust-lang.org/std/process/struct.Child.html).

The schema-1 portable manifest remains one reviewed source of repo commands and
portable defaults, with explicitly supplied local policy overrides. `.setu.json`
remains inert. Global cleanup policy and secret values are forbidden in the
manifest. Version one expands no external recipes/detection. Command strings are
displayed, not interpreted as validated Windows shell syntax. Portable relative
path fields reject backslashes, drive/UNC/stream syntax on every host; this is not
a complete Windows reserved-name, reparse-point or filesystem identity contract.
Windows inspection uses absolute `SETU_HOME`, or `LOCALAPPDATA/Setu`, to locate
host-local paths; neither establishes private ACLs or authorizes writes. Missing
or relative location refuses manifest inspection. Location adapters and private
write refusal are small, specific boundaries, not a general platform framework.

## Reproduction and qualification

Build receipts and source SHA are recorded separately in
`windows-inspection-receipts.json`; raw logs/artifacts are under
`/workspace/setu-windows-verification/`. Cross-build toolchains stay in workspace;
no installation on a user machine is implied.

* x86_64 GNU PE: Rust 1.100.1, cargo-zigbuild 0.24.1, Zig 0.17.1.
* ARM64 gnullvm PE: Rust 1.100.1 and public LLVM-MinGW 20261202 UCRT,
  using `CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER=<toolchain>/bin/aarch64-w64-mingw32-clang`.
  The archive SHA-256 is
  `a6e2251b0e80035795726afe6b8f5be7c095826ff28434188ce18c4b82f0802b`.
  The initial Zig ARM attempt failed on missing unwind symbols; the supported
  LLVM-MinGW toolchain resolved linking without stubs. The failure log is retained.
* x86_64 MSVC is checked, not linked. This container has no native Windows SDK/runner.
* [Rust's GNU Windows support](https://doc.rust-lang.org/stable/rustc/platform-support/windows-gnu.html)
  and [gnullvm support](https://doc.rust-lang.org/rustc/platform-support/windows-gnullvm.html)
  explain the cross toolchain choices. Toolchain target support is not application qualification.

The same inspection entry point runs on Linux for contract tests:

```sh
cargo test --locked --no-default-features --features inspect-only -- --test-threads=1
cargo build --locked --no-default-features --features inspect-only
python3 crates/setu/e2e/windows-inspection-e2e.py "$PWD/target/debug/setu"
```

The Python harness requires Python 3.11+ and Git supporting `--path-format=absolute`
and `worktree list --porcelain -z`. It creates two unrelated disposable repositories,
isolated HOME/USERPROFILE/SETU_HOME/global Git config, dirty locked worktrees,
nonexecuted command markers and local override files. It checks Git environment
redirection, real inventory, schema preview, nonzero refusal paths, redacted error
canaries and identical fixture file hashes after inspection. It never deletes a
preexisting worktree. Its Linux timeout fixture records its own PID/start ticks and
verifies that same incarnation is no longer live; this is not native Windows proof.

On a future **verified native Windows runner**, execute the same Python harness
against the unpacked `.exe`, in serial, from a disposable checkout. Git and Python
must already be available. Then build/run the inspection unit tests natively with
an installed supported Rust toolchain. Cross-compilation of a test PE establishes
only syntax/link readiness, not passing tests. Audit native fixture path/TOML
assumptions rather than relabeling failures skips. Two existing POSIX fixtures
(`partial_file_fills_defaults_and_roundtrips_0600`,
`capture_with_real_shell_and_timeout`) are explicitly Unix-only; the existing
Unix symlink preset fixture is also unavailable on this target. The Windows
private-write refusal test compiles but has not run. Native owned-child timeout,
pipe closure and descendant containment still need dedicated Windows fixtures.

No authorized native Windows environment, Wine or PowerShell runtime was available.
No excluded Mac was attached or used. WSL remains a separate native environment;
neither these Windows PEs nor Linux cross artifacts qualify WSL shared-filesystem
or Windows-host-writer safety. No new CI/workflows/settings, paid resources,
push, release publication or Library retry occurred.

## Sequenced next ownership

1. Windows/release owner (unassigned): obtain an already-authorized native x64/ARM64
   runner and execute inspection contracts, capture provenance and PE runtime imports.
   Acceptance: real native results and fixture cleanup; no inferred passes.
2. Windows runtime owner (unassigned): one native daemon/IPC and ACL publication
   slice, then claims and owned Job Object process lifetimes, with refusal on unknown
   evidence. Acceptance: two-repo create/list/claim/release through the actual CLI.
3. Windows safety owner (unassigned): anchored handle/FileID/reparse and live-use
   evidence before any cleanup eligibility. Acceptance: disposable clean merged
   removal plus active, dirty, unpushed, grace/cap/claim retention and bypass refusal.
4. Platform/release owner (unassigned): native macOS, Linux and real WSL regression
   qualification plus remaining UI/DNS/secrets parity. Existing full-suite failures
   in the ledger stay open. Full-platform product release remains **NO-GO**.

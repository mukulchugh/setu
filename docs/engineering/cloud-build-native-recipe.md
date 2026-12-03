# Native verification recipe — not executed

Source SHA: cae57c2367e1aaed0543eca665223a519290d0d7.
The cloud build task starts no runner/workflow and changes no settings. These commands
are a future recipe for an already authorized disposable native runner, never Mukul's
Mac. Cross-builds, version smoke checks and file-format validation are separate evidence.

## macOS CLI: arm64 and Intel are separate native lanes

Requirements already present on the runner: Rust/Cargo compatible with Cargo.lock
(cloud build uses Rust 1.100.1), Git, Python 3, Apple command-line compiler/SDK and tar.
Use a fresh temporary directory, private HOME/SETU_HOME and a single Cargo job. Extract
the exact source archive there and verify SHA-256 before building. Dependencies may need
registry access; do not copy credentials from another computer or capture login PATH.

From the freshly extracted `setu-cae57c2` source, on each matching native architecture:

```sh
# Keep this entire checkout/target tree inside a disposable native-runner temp directory.
export CARGO_BUILD_JOBS=1
cargo build --locked --release --target aarch64-apple-darwin
# Intel lane substitutes x86_64-apple-darwin and executes on Intel hardware.
./target/aarch64-apple-darwin/release/setu --version
```

Record `sw_vers`, `uname -m`, Rust/Git/SDK versions, source/binary hashes and actual exit
codes. A cross-built Intel slice on Apple silicon is not Intel-native verification.
Before making cleanup claims, use only private temporary repositories/configs and a
foreground daemon (`SETU_CLOUD=1`), and require actual clean-merged removal plus live-cwd,
claim and dirty-work retention. The relevant targeted unit fixtures are in worktree and
autoremove modules; run serially in the native disposable checkout, preserving refusals
and failures. Do not run fixed `/tmp/setu-...` shell fixtures against a real user's host,
use an existing state root, install a service, invoke `setu app` or touch existing repos.
Darwin's best-effort process scan still needs the separate strict-coverage review noted
in the platform ledger; cross-compiling does not establish deletion safety.

## macOS Desktop app

Additional requirements: native macOS 26+, Swift 6.2+ and compatible Xcode/macOS 26 SDK,
`lipo`, `codesign`, icon tooling. The SDK used for cloud Rust cross-linking is not this
SwiftUI toolchain. On a separately authorized disposable native runner:

```sh
SETU_APP_UNIVERSAL=1 SETU_APP_NO_CLI=1 bash scripts/bundle-swift.sh
# Native reply-fixture tests; do not launch/install the GUI to test it.
bash scripts/test-swift.sh
```

This builds/ad-hoc signs in the disposable checkout; it is not Developer ID signing or
notarization. Do not use `scripts/release.sh`: it fetches/builds origin/main and has
publishing behavior rather than selecting this cloud commit.

## Linux

GNU x86_64 host build requires glibc 2.39 by observed symbol versions; do not infer it
runs on older distributions. ARM GNU's requested linker floor is 2.28 and must be checked
against actual ELF symbol versions. Musl targets are distinct; inspect their interpreter
and dependency metadata rather than assuming static linking. Run future native CLI
qualification on matching architecture and private PID/workspace scopes. This build task
runs no new Linux cleanup suite. WSL uses matching Linux artifacts, but needs an actual
WSL2 distro and separate Windows/filesystem/host-process qualification; destructive WSL
cleanup remains refused by the product.

## Windows native

Both x86_64 GNU/MSVC and arm64 MSVC target checks reach Setu source and fail with 155
errors in this commit. Native hardware alone will not fix missing Unix socket/fd/process/
filesystem/lock/shell adapters. Do not stub those operations to manufacture an executable.
After the product port exists, use native Windows x64 and arm64 runners with matching
MSVC Build Tools + Windows SDK, Rust/Cargo and Git in PowerShell:

```powershell
cargo build --locked --release --target x86_64-pc-windows-msvc -j 1
# Separate native ARM64 lane uses aarch64-pc-windows-msvc.
```

Then verify process handles/Job Objects, named-pipe ACLs, reparse-point-safe file identity,
secrets, cleanup retention and real commands in disposable repos. WSL/Git Bash/Wine and
cross-target cargo check are not Windows-native runtime qualification. No workflow was
created or started by this handoff.

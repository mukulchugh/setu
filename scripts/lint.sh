#!/usr/bin/env bash
# Lint gate, run by release.sh and before opening a PR.
# It fails on the lints crates/setu/Cargo.toml denies (panicking calls in daemon code). Other
# clippy findings print as warnings: fix them, but they never block, so lints that a newer Rust
# adds cannot stop a release.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
cargo clippy --quiet --all-targets
cargo clippy --quiet --no-default-features --features inspect-only

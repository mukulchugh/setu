#!/usr/bin/env bash
# Flake finder: run the unit tests (and any e2e scripts named) several times and list every test
# that failed even once. Run it before merging a change that touches processes, locks or timing.
#
#   scripts/test-loop.sh 10                                  # cargo test, 10 times
#   scripts/test-loop.sh 10 heavy-resize-e2e.py worktree-e2e.sh
#   LOAD=4 scripts/test-loop.sh 10                           # with 4 busy CPU workers alongside
#
# Exits non-zero if anything failed in any run. Logs stay in the printed directory.
set -euo pipefail
RUNS="${1:-10}"
shift || true
[[ "$RUNS" =~ ^[1-9][0-9]*$ ]] || { echo "usage: scripts/test-loop.sh [runs] [e2e-script ...]" >&2; exit 2; }
cd "$(git rev-parse --show-toplevel)"
E2E="crates/setu/e2e"
for s in "$@"; do [ -f "$E2E/$s" ] || { echo "test-loop: no such e2e script: $E2E/$s" >&2; exit 2; }; done

OUT="$(mktemp -d "${TMPDIR:-/tmp}/setu-test-loop.XXXXXX")"
LOAD_PIDS=()
cleanup() { for p in "${LOAD_PIDS[@]+"${LOAD_PIDS[@]}"}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

cargo build --quiet
cargo test --quiet --no-run
BIN="${CARGO_TARGET_DIR:-$PWD/target}/debug/setu"

for _ in $(seq "${LOAD:-0}"); do
  yes > /dev/null &
  LOAD_PIDS+=("$!")
done

FAILS="$OUT/failures.txt"
: > "$FAILS"
for i in $(seq "$RUNS"); do
  log="$OUT/unit-$i.log"
  if cargo test --quiet > "$log" 2>&1; then
    echo "run $i: cargo test ok"
  else
    names="$(sed -n 's/^---- \(.*\) stdout ----$/\1/p' "$log")"
    if [ -n "$names" ]; then
      printf '%s\n' "$names" >> "$FAILS"
      echo "run $i: cargo test FAILED: $(printf '%s' "$names" | tr '\n' ' ')"
    else
      echo "cargo test (no test named; see $log)" >> "$FAILS"
      echo "run $i: cargo test FAILED with no test named; see $log"
    fi
  fi
  for s in "$@"; do
    slog="$OUT/${s%.*}-$i.log"
    case "$s" in *.py) runner=python3 ;; *) runner=bash ;; esac
    if "$runner" "$E2E/$s" "$BIN" > "$slog" 2>&1; then
      echo "run $i: $s ok"
    else
      echo "$s" >> "$FAILS"
      echo "run $i: $s FAILED; see $slog"
    fi
  done
done

echo
if [ -s "$FAILS" ]; then
  echo "failed at least once (times, name), out of $RUNS runs:"
  sort "$FAILS" | uniq -c | sort -rn
  echo "logs: $OUT"
  exit 1
fi
echo "all $RUNS runs passed${LOAD:+ with $LOAD busy workers}; logs: $OUT"

#!/bin/bash
# End-to-end check of `setu heavy` in a throwaway SETU_HOME: slot cap, nested runs, exit codes,
# stop signals reaching the job, a killed job freeing its slot, and wait_max.
# Usage: crates/setu/e2e/heavy-e2e.sh <path-to-setu-binary>
set -uo pipefail
BIN="${1:?path to setu binary}"
SB=$(mktemp -d /tmp/setu-heavy-e2e.XXXXXX)
export SETU_HOME="$SB/home"
export SETU_TEST_PRESSURE=1   # normal pressure, whatever this machine is doing
# Start outside any heavy job, even when run from inside one (an older Setu's marker names no slots directory).
unset SETU_HEAVY
mkdir -p "$SETU_HOME/config"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done; rm -rf "${SB:?}"; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo; echo "== $*"; }
slots_in_use() { "$BIN" heavy --json | sed -n 's/.*"slot": \([0-9]*\).*/\1/p' | wc -l | tr -d ' '; }

step "two jobs run at once, a third waits"
"$BIN" heavy -- sleep 3 & PIDS+=($!)
"$BIN" heavy -- sleep 3 & PIDS+=($!)
sleep 1
[ "$(slots_in_use)" = 2 ] || fail "expected 2 slots in use"
start=$(date +%s)
"$BIN" heavy -- true 2>"$SB/wait.err" || fail "third job failed"
waited=$(( $(date +%s) - start ))
grep -q "all heavy slots are busy" "$SB/wait.err" || fail "third job did not say why it waited"
[ "$waited" -ge 1 ] || fail "third job did not wait"
wait

step "under pressure a second job waits, a lone job does not"
"$BIN" heavy -- sleep 3 & PIDS+=($!)
sleep 1
SETU_TEST_PRESSURE=2 "$BIN" heavy -- true 2>"$SB/press.err" || fail "job under pressure failed"
grep -q "memory pressure is warning" "$SB/press.err" || fail "did not wait for pressure: $(cat "$SB/press.err")"
wait
SETU_TEST_PRESSURE=4 "$BIN" heavy -- true 2>"$SB/alone.err" || fail "lone job failed"
[ ! -s "$SB/alone.err" ] || fail "lone job waited: $(cat "$SB/alone.err")"

step "a nested setu heavy runs straight away"
out=$("$BIN" heavy -- "$BIN" heavy -- echo inner) || fail "nested run failed"
[ "$out" = inner ] || fail "nested output: $out"

step "exit codes pass through"
"$BIN" heavy -- sh -c 'exit 7'; [ $? = 7 ] || fail "exit code not passed through"

step "SIGTERM to the wrapper stops the job and frees the slot"
"$BIN" heavy -- sh -c 'echo $$ > "$0"; exec sleep 30' "$SB/job.pid" & W=$!; PIDS+=($W)
for _ in $(seq 1 25); do [ -s "$SB/job.pid" ] && break; sleep 0.2; done
JOB=$(cat "$SB/job.pid")
kill -TERM "$W"; wait "$W" 2>/dev/null
sleep 0.5
kill -0 "$JOB" 2>/dev/null && fail "job $JOB still running after SIGTERM to the wrapper"
[ "$(slots_in_use)" = 0 ] || fail "slot not freed"

step "wait_max gives up"
printf '[heavy]\nslots = 1\nwait_max = "3s"\n' > "$SETU_HOME/config/config.toml"
"$BIN" heavy -- sleep 10 & PIDS+=($!)
sleep 1
"$BIN" heavy -- true 2>"$SB/max.err" && fail "second job should give up"
grep -q "waited 3s for a heavy slot" "$SB/max.err" || fail "wrong give-up message: $(cat "$SB/max.err")"

echo; echo "ALL OK"

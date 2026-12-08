#!/bin/bash
# The usage ledger (`ledger.rs`, `daemon/usage_cmds.rs`): `usage.live` and `setu top`.
# - A CPU burner and a disk writer working in one worktree are booked to it; an idle worktree
#   books nothing; a child that works elsewhere still counts for its parent's worktree.
# - The sampler itself stays cheap: the daemon's own CPU is checked while sampling every second.
# - CPU of children too short to sample is booked once, through their parent (checked against
#   /usr/bin/time), and a closed five-minute bucket reaches usage.summary.
# Own HOME and SETU_HOME, non-80 ports. FIXTURES=<dir> saves the replies the app's decoding tests
# read; they carry this machine's process totals ("other", "total") but no names or commands.
# Takes up to six minutes: it waits for a five-minute bucket to close.
# Usage: crates/setu/e2e/usage-e2e.sh <path-to-setu-binary>
set -euo pipefail
BIN="$(cd "$(dirname "${1:?path to setu binary}")" && pwd)/$(basename "$1")"
SB=/tmp/setu-usage-e2e
export HOME="$SB/home" SETU_HOME="$SB/setu"
DAEMON_PID=""
PIDS=()
cleanup() {
  # Children first: a burner started under a waiting shell must not outlive the test.
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && { pkill -P "$p" 2>/dev/null; kill "$p" 2>/dev/null; } || true; done
  [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null || true
  sleep 1; [ -n "${KEEP:-}" ] || rm -rf "${SB:?}"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
rm -rf "${SB:?}"; mkdir -p "$SB/seed" "$HOME" "$SETU_HOME/config/projects"
G="git -c user.email=e@e -c user.name=e -c commit.gpgsign=false -c protocol.file.allow=always -c maintenance.auto=false -c gc.auto=0"
(cd "$SB/seed" && $G init -q -b main . && echo hi > README.md && $G add -A && $G commit -q -m init)
$G clone -q --bare "$SB/seed" "$SB/st.git"
$G -C "$SB/st.git" worktree add -q "$SB/st/main" main
cat > "$SETU_HOME/config/config.toml" <<'TOML'
proxy_port = 17795
dns_port = 25366
path = "/usr/bin:/bin"

[usage]
sample_every = "1s"
TOML
cat > "$SETU_HOME/config/projects/st.toml" <<TOML
project = "st"
repo = "$SB/st.git"
domain = "st.localhost"
preset = []
auto_install = false
TOML

call() {
  python3 -I -c 'import json,socket,sys
s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])
req=json.loads(sys.argv[3]); req["actor"]=sys.argv[2]
s.sendall((json.dumps(req)+"\n").encode()); buf=b""
while not buf.endswith(b"\n"):
    c=s.recv(65536)
    if not c: break
    buf+=c
sys.stdout.write(buf.decode())' "$SETU_HOME/state/d.sock" "$1" "$2"
}
get() { python3 -I -c 'import json,sys; r=json.loads(sys.argv[1]); print(eval(sys.argv[2]))' "$1" "$2"; }
run_of() { echo "[x for x in r['data']['runs'] if x['run']=='$1']"; }
save() { [ -z "${FIXTURES:-}" ] || printf '%s' "$2" > "$FIXTURES/$1.json"; }

"$BIN" daemon >>"$SB/daemon.log" 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 50); do "$BIN" ls >/dev/null 2>&1 && break; sleep 0.2; done
"$BIN" ls >/dev/null 2>&1 || fail "daemon did not come up"
"$BIN" new st feat/a --from main >/dev/null 2>&1 || fail "new feat/a"
"$BIN" new st feat/b --from main >/dev/null 2>&1 || fail "new feat/b"
A="$SB/st/feat/a"

echo "== work in feat/a is booked to it; idle feat/b books nothing"
(cd "$A" && exec perl -e '1 while 1') & PIDS+=($!)
# A child that changes directory away still belongs to its parent's worktree.
(cd "$A" && exec sh -c '(cd /tmp && exec perl -e "1 while 1") & wait') & PIDS+=($!)
# Writes 4 MiB and syncs it, about 10 times a second, over the same 4 MiB file.
(cd "$A" && exec perl -e 'use IO::Handle; open(my $f, "+>", "blob") or die; my $b = "x" x 4194304; while (1) { seek($f, 0, 0); print $f $b; $f->flush; $f->sync; select(undef, undef, undef, 0.1); }') & PIDS+=($!)
sleep 5
R=$(call app '{"cmd":"usage.live"}')
save usage-live "$R"
[ "$(get "$R" "r['ok']")" = True ] || fail "usage.live: $R"
[ "$(get "$R" "r['data']['sampled']")" = True ] || fail "no sample after 5 s: $R"
CPU=$(get "$R" "$(run_of st/feat-a)[0]['cpu_percent']")
python3 -I -c "import sys; sys.exit(0 if float('$CPU') > 150 else 1)" || fail "two burners in feat/a should book ~200% CPU, got $CPU: $R"
[ "$(get "$R" "$(run_of st/feat-a)[0]['processes'] >= 4")" = True ] || fail "feat/a should hold the 2 burners, the waiting shell and the writer: $R"
[ "$(get "$R" "len($(run_of st/feat-b))")" = 0 ] || fail "idle feat/b booked something: $R"
[ "$(get "$R" "$(run_of st/feat-a)[0]['memory'] > 0")" = True ] || fail "no memory for feat/a: $R"

echo "== disk writes are booked to the worktree"
W=$(get "$R" "$(run_of st/feat-a)[0]['disk_written_per_sec']")
python3 -I -c "import sys; w=float('$W'); print(f'feat/a writes {w/1048576:.1f} MiB/s'); sys.exit(0 if w > 4 * 1048576 else 1)" || fail "the writer's synced writes were not booked: $R"

echo "== the sampler stays cheap"
D=$(ps -o time= -p "$DAEMON_PID" | python3 -I -c 'import sys; t=sys.stdin.read().strip(); m,s=t.split(":"); print(float(m)*60+float(s))')
sleep 10
D2=$(ps -o time= -p "$DAEMON_PID" | python3 -I -c 'import sys; t=sys.stdin.read().strip(); m,s=t.split(":"); print(float(m)*60+float(s))')
python3 -I -c "import sys; used=$D2-$D; print(f'daemon CPU over 10 s of 1 s sampling: {used:.2f} s'); sys.exit(0 if used < 1.0 else 1)" || fail "the sampler used too much CPU"

echo "== setu top and setu usage"
TOP=$("$BIN" top)
echo "$TOP" | grep -q "st/feat-a" || fail "setu top does not list feat/a: $TOP"
"$BIN" usage --since 1h >/dev/null || fail "setu usage failed"
R=$(call app '{"cmd":"usage.summary","since_secs":3600}')
[ "$(get "$R" "r['ok']")" = True ] || fail "usage.summary: $R"

echo "== short children are booked once, through their parent"
for p in "${PIDS[@]}"; do pkill -P "$p" 2>/dev/null || true; kill "$p" 2>/dev/null || true; done
PIDS=()
B="$SB/st/feat/b"
# About 3 s of short children, so the chain is seen in at least one 1 s sample: a chain that
# starts and ends between two samples can only be booked to its surviving ancestor.
TOUT=$(cd "$B" && { /usr/bin/time -p sh -c 'for i in $(seq 120); do perl -e "\$x = 0; \$x++ for 1..2000000"; done' >/dev/null; } 2>&1)
TCPU=$(printf '%s\n' "$TOUT" | awk '/^user|^sys/ {s += $2} END {print s}')
echo "/usr/bin/time: ${TCPU}s of CPU in 120 short children"

echo "== a closed bucket reaches usage.summary"
WAIT=$(( 300 - $(date +%s) % 300 + 4 ))
echo "waiting ${WAIT}s for the five-minute bucket to close"
sleep "$WAIT"
R=$(call app '{"cmd":"usage.summary","since_secs":3600}')
save usage-summary "$R"
row() { echo "[x for x in r['data']['runs'] if x['run']=='$1']"; }
[ "$(get "$R" "$(row st/feat-a)[0]['cpu_seconds'] > 5")" = True ] || fail "feat/a's burners missing from the summary: $R"
BCPU=$(get "$R" "$(row st/feat-b)[0]['cpu_seconds']")
python3 -I -c "import sys; b=float('$BCPU'); t=float('$TCPU'); print(f'ledger booked {b:.2f}s to feat/b'); sys.exit(0 if 0.7 * t <= b <= 1.15 * t else 1)" || fail "feat/b booked $BCPU s against /usr/bin/time's $TCPU s: $R"
OUT=$("$BIN" usage --since 1h)
echo "$OUT" | grep -q "st/feat-a" || fail "setu usage does not list feat/a: $OUT"
R=$(call mcp '{"cmd":"usage.live"}')
[ "$(get "$R" "r['ok']")" = True ] || fail "agents should read usage"

echo "PASS usage-e2e"

#!/bin/bash
# Settings (`settings.rs`): the daemon's settings.get / settings.set, what Setu.app uses.
# - A hand-edited value out of bounds falls back on its own and doctor names it.
# - The app's writes keep other keys, refuse bad values without writing, and apply without a restart.
# - Agents (actor mcp) cannot write settings; a port change says it needs a restart.
# Own HOME and SETU_HOME, non-80 ports. Fake data only. FIXTURES=<dir> saves the replies the
# app's decoding tests read.
# Usage: crates/setu/e2e/settings-e2e.sh <path-to-setu-binary>
set -euo pipefail
BIN="$(cd "$(dirname "${1:?path to setu binary}")" && pwd)/$(basename "$1")"
SB=/tmp/setu-settings-e2e
export HOME="$SB/home" SETU_HOME="$SB/setu"
DAEMON_PID=""
cleanup() {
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
CFG="$SETU_HOME/config/config.toml"
cat > "$CFG" <<'TOML'
proxy_port = 17797
dns_port = 25368
path = "/usr/bin:/bin"

[claims]
ttl = "1m"
TOML
cat > "$SETU_HOME/config/projects/st.toml" <<TOML
project = "st"
repo = "$SB/st.git"
domain = "st.localhost"
preset = []
auto_install = false
TOML

# One request over the socket: call <actor> <json>. Prints the reply line.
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
# jq-free reads: get <reply> <python expression over r>
get() { python3 -I -c 'import json,sys; r=json.loads(sys.argv[1]); print(eval(sys.argv[2]))' "$1" "$2"; }
item() { echo "r['data']['settings'][[i['key'] for i in r['data']['settings']].index('$1')]"; }
save() { [ -z "${FIXTURES:-}" ] || printf '%s' "$2" > "$FIXTURES/$1.json"; }

"$BIN" daemon >>"$SB/daemon.log" 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 50); do "$BIN" ls >/dev/null 2>&1 && break; sleep 0.2; done
"$BIN" ls >/dev/null 2>&1 || fail "daemon did not come up"

echo "== a hand-edited value out of bounds falls back alone, and doctor names it"
R=$(call app '{"cmd":"settings.get"}')
save settings-get "$R"
[ "$(get "$R" "r['ok']")" = True ] || fail "settings.get: $R"
[ "$(get "$R" "$(item claims.ttl)['value']")" = 1m ] || fail "stored value not shown"
get "$R" "$(item claims.ttl)['problem']" | grep -q "between 5m and 7d; using the default 2h" || fail "no problem for claims.ttl"
[ "$(get "$R" "$(item proxy_port)['value']")" = 17797 ] || fail "proxy_port not read"
[ "$(get "$R" "len(r['data']['settings'])")" -ge 30 ] || fail "settings list is short"
DOC=$("$BIN" doctor --json 2>/dev/null || true)
printf '%s' "$DOC" | python3 -I -c 'import json,sys
t=sys.stdin.read(); c=[x for x in json.loads(t[t.index("["):]) if x["name"]=="settings"][0]
assert not c["ok"] and "claims.ttl" in c["detail"], c' || fail "doctor does not name claims.ttl"

echo "== the app's write keeps other keys and applies without a restart"
R=$(call app '{"cmd":"settings.set","changes":{"worktrees.min_free":"1TiB","claims.ttl":null}}')
[ "$(get "$R" "r['ok']")" = True ] || fail "settings.set: $R"
[ "$(get "$R" "r['data']['restart']")" = "[]" ] || fail "min_free should not need a restart"
grep -q '^path = "/usr/bin:/bin"' "$CFG" || fail "PATH was dropped: $(cat "$CFG")"
grep -q 'min_free = "1TiB"' "$CFG" || fail "min_free not written"
grep -q '^\[claims\]' "$CFG" && fail "a reset left an empty [claims]"
OUT=$("$BIN" new st feat/a --from main 2>&1 || true)
echo "$OUT" | grep -qi "free" || fail "a 1TiB floor should refuse a new worktree: $OUT"
call app '{"cmd":"settings.set","changes":{"worktrees.min_free":null}}' >/dev/null
"$BIN" new st feat/a --from main >/dev/null 2>&1 || fail "new worktree refused after the reset"

echo "== bad values and agents write nothing"
BEFORE=$(cat "$CFG")
R=$(call app '{"cmd":"settings.set","changes":{"runs.stop_grace":"0s","runs.log_max":"50MiB"}}')
[ "$(get "$R" "r['ok']")" = False ] || fail "0s grace accepted"
get "$R" "r['error']" | grep -q "between 1s and 2m" || fail "unclear error: $R"
save settings-set-error "$R"
R=$(call mcp '{"cmd":"settings.set","changes":{"claims.ttl":"7d"}}')
[ "$(get "$R" "r['ok']")" = False ] || fail "an agent changed a setting"
R=$(call app '{"cmd":"settings.set","changes":{"bogus.key":1}}')
[ "$(get "$R" "r['ok']")" = False ] || fail "unknown key accepted"
[ "$(cat "$CFG")" = "$BEFORE" ] || fail "a refused change touched config.toml"
[ "$(get "$(call mcp '{"cmd":"settings.get"}')" "r['ok']")" = True ] || fail "agents should read settings"

echo "== a port change says it needs a restart"
R=$(call app '{"cmd":"settings.set","changes":{"proxy_port":17798,"runs.log_lines_max":"800"}}')
save settings-set-restart "$R"
[ "$(get "$R" "r['data']['restart']")" = "['proxy_port']" ] || fail "restart list: $R"
[ "$(get "$R" "$(item runs.log_lines_max)['value']")" = 800 ] || fail "a count sent as text should be stored as a number"
grep -q '^proxy_port = 17798' "$CFG" || fail "proxy_port not written"

echo "PASS settings-e2e"

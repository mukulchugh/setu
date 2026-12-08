#!/bin/bash
# "Free space now" (`setu disk clean --now`, the app's button): disk.clean with purge.
# - The normal clean keeps build output that is not yet past its policy; purge frees it at once.
# - Dependencies go only when asked for; secrets and tracked files never go.
# - A worktree with a process working in it is left alone.
# Own HOME and SETU_HOME, non-80 ports. Fake data only. FIXTURES=<dir> saves the reply the
# app's decoding tests read.
# Usage: crates/setu/e2e/purge-e2e.sh <path-to-setu-binary>
set -euo pipefail
BIN="$(cd "$(dirname "${1:?path to setu binary}")" && pwd)/$(basename "$1")"
SB=/tmp/setu-purge-e2e
export HOME="$SB/home" SETU_HOME="$SB/setu"
DAEMON_PID=""
SLEEPER=""
cleanup() {
  [ -n "$SLEEPER" ] && kill "$SLEEPER" 2>/dev/null || true
  [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null || true
  sleep 1; [ -n "${KEEP:-}" ] || rm -rf "${SB:?}"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
rm -rf "${SB:?}"; mkdir -p "$SB/seed" "$HOME" "$SETU_HOME/config/projects"
G="git -c user.email=e@e -c user.name=e -c commit.gpgsign=false -c protocol.file.allow=always -c maintenance.auto=false -c gc.auto=0"
(cd "$SB/seed" && $G init -q -b main . && mkdir -p web && echo 'module.exports = {}' > web/next.config.js \
  && echo '{}' > web/package.json && : > bun.lock && printf '.next/\nnode_modules/\n.env.local\n' > .gitignore \
  && $G add -A && $G commit -q -m init)
$G clone -q --bare "$SB/seed" "$SB/st.git"
$G -C "$SB/st.git" worktree add -q "$SB/st/main" main
cat > "$SETU_HOME/config/config.toml" <<'TOML'
proxy_port = 17796
dns_port = 25367
path = "/usr/bin:/bin"
TOML
cat > "$SETU_HOME/config/projects/st.toml" <<TOML
project = "st"
repo = "$SB/st.git"
domain = "st.localhost"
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
save() { [ -z "${FIXTURES:-}" ] || printf '%s' "$2" > "$FIXTURES/$1.json"; }

"$BIN" daemon >>"$SB/daemon.log" 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 50); do "$BIN" ls >/dev/null 2>&1 && break; sleep 0.2; done
"$BIN" ls >/dev/null 2>&1 || fail "daemon did not come up"

"$BIN" new st feat/a --from main >/dev/null 2>&1 || fail "new feat/a"
"$BIN" new st feat/b --from main >/dev/null 2>&1 || fail "new feat/b"
A="$SB/st/feat/a"; B="$SB/st/feat/b"
for W in "$A" "$B"; do
  mkdir -p "$W/web/.next/cache" "$W/web/.next/server" "$W/web/node_modules/x"
  echo b1 > "$W/web/.next/BUILD_ID"
  head -c 200000 /dev/zero > "$W/web/.next/cache/blob"
  head -c 200000 /dev/zero > "$W/web/.next/server/app.js"
  echo dep > "$W/web/node_modules/x/i.js"
  echo SECRET=1 > "$W/web/.env.local"
done
# Something is working in feat/b.
(cd "$B" && exec sleep 300) &
SLEEPER=$!
sleep 0.5

echo "== the automatic clean keeps fresh build output"
R=$(call app '{"cmd":"disk.clean","apply":true,"include_unmanaged":true}')
[ "$(get "$R" "r['ok']")" = True ] || fail "disk.clean: $R"
[ -f "$A/web/.next/server/app.js" ] || fail "the normal clean took output inside its policy"

echo "== purge frees build output now, keeps dependencies and secrets"
R=$(call app '{"cmd":"disk.clean","apply":true,"purge":true}')
save disk-purge "$R"
[ "$(get "$R" "r['ok']")" = True ] || fail "purge: $R"
[ ! -e "$A/web/.next/server" ] && [ ! -e "$A/web/.next/cache" ] || fail "purge left build output: $(find "$A/web/.next")"
[ -f "$A/web/node_modules/x/i.js" ] || fail "purge took dependencies without being asked"
[ -f "$A/web/.env.local" ] && [ -f "$A/web/next.config.js" ] || fail "purge touched a secret or a tracked file"
[ -f "$B/web/.next/server/app.js" ] || fail "purge took files from a worktree a process is working in"
get "$R" "[b['reason'] for b in r['data']['blocked'] if '/feat/b/' in b['path']]" | grep -q "process" || fail "feat/b not reported as in use: $R"
[ "$(get "$R" "[b for b in r['data']['blocked'] if 'node_modules' in b['path']]")" = "[]" ] || fail "dependencies outside the purge reported as kept: $R"

echo "== purge with dependencies"
R=$(call app '{"cmd":"disk.clean","apply":true,"purge":true,"deps":true}')
[ "$(get "$R" "r['ok']")" = True ] || fail "purge deps: $R"
[ ! -e "$A/web/node_modules" ] || fail "dependencies kept when asked for"
[ -f "$B/web/node_modules/x/i.js" ] || fail "dependencies taken from a worktree in use"

echo "== the CLI previews without deleting"
kill "$SLEEPER"; SLEEPER=""; sleep 0.3
OUT=$("$BIN" disk clean --now 2>&1)
echo "$OUT" | grep -q "would free" || fail "no preview: $OUT"
[ -f "$B/web/.next/server/app.js" ] || fail "a preview deleted files"
"$BIN" disk clean --now --apply >/dev/null 2>&1 || fail "CLI purge failed"
[ ! -e "$B/web/.next/server" ] || fail "CLI purge left output"

echo "PASS purge-e2e"

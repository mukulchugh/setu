#!/usr/bin/env bash
# Restart to update, end to end against a sandbox daemon: a fake Setu.app 0.1.0 is installed and
# "running" (a copy of sleep inside the bundle), a fake 0.2.0 is bundled. The app asks for a
# restart, "quits", and the daemon must replace it and open it again. `open` is replaced by a
# recorder (SETU_APP_OPEN), so nothing is launched. Own HOME and SETU_HOME, non-80 ports.
# Usage: crates/setu/e2e/app-update-e2e.sh <path-to-setu-binary>   (FIXTURES=<dir> saves replies)
set -euo pipefail
BIN="$(cd "$(dirname "${1:?path to setu binary}")" && pwd)/$(basename "$1")"
SB=/tmp/setu-app-update-e2e
export HOME="$SB/home" SETU_HOME="$SB/setu" SETU_APP_SOURCE="$SB/pkg/Setu.app" SETU_APP_OPEN="$SB/opener" SETU_MAINTENANCE_SECS=1
DAEMON_PID=""
cleanup() {
  pkill -f "$SB/" 2>/dev/null || true
  [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null || true
  sleep 1; [ -n "${KEEP:-}" ] || rm -rf "${SB:?}"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
rm -rf "${SB:?}"; mkdir -p "$HOME/Applications" "$SB/pkg" "$SETU_HOME/config/projects"
# A stand-in for the app's binary: built here, since macOS kills a copied system binary.
printf '#include <unistd.h>\n#include <stdlib.h>\nint main(int c, char **v) { sleep(c > 1 ? atoi(v[1]) : 600); return 0; }\n' > "$SB/stub.c"
cc -o "$SB/stub" "$SB/stub.c"
fake_app() { # <dir> <version> <marker>
  mkdir -p "$1/Setu.app/Contents/MacOS"
  printf '<?xml version="1.0"?>\n<plist><dict>\n  <key>CFBundleShortVersionString</key><string>%s</string>\n</dict></plist>\n' "$2" > "$1/Setu.app/Contents/Info.plist"
  cp "$SB/stub" "$1/Setu.app/Contents/MacOS/Setu"
  echo "$3" > "$1/Setu.app/Contents/marker"
}
fake_app "$SB/pkg" 0.2.0 new
fake_app "$HOME/Applications" 0.1.0 old
printf '#!/bin/sh\necho "$*" >> %s/opened\n' "$SB" > "$SB/opener"; chmod +x "$SB/opener"
cat > "$SETU_HOME/config/config.toml" <<'TOML'
proxy_port = 17796
dns_port = 25367
path = "/usr/bin:/bin"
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
field() { python3 -I -c 'import json,sys; v=json.loads(sys.stdin.read()); [v:=v.get(k) if isinstance(v,dict) else None for k in sys.argv[1:]]; print("" if v is None else v)' "$@"; }
marker() { cat "$HOME/Applications/Setu.app/Contents/marker"; }

# The installed app is running before the daemon starts, so its startup update must wait.
"$HOME/Applications/Setu.app/Contents/MacOS/Setu" 600 &
APP_PID=$!
"$BIN" daemon > "$SB/daemon.log" 2>&1 &
DAEMON_PID=$!
for _ in $(seq 50); do [ -S "$SETU_HOME/state/d.sock" ] && break; sleep 0.2; done
sleep 2
[ "$(marker)" = old ] || fail "the daemon replaced a running app"

ST=$(call app '{"cmd":"app.status"}')
[ -n "${FIXTURES:-}" ] && printf '%s' "$ST" > "$FIXTURES/app-status.json"
[ "$(field ok <<<"$ST")" = True ] || fail "app.status: $ST"
[ "$(field data ready <<<"$ST")" = 0.2.0 ] || fail "0.2.0 should be ready: $ST"
[ "$(field data installed <<<"$ST")" = 0.1.0 ] || fail "installed should be 0.1.0: $ST"
echo "ok   status: 0.2.0 ready over a running 0.1.0"

R=$(call mcp '{"cmd":"app.restart"}')
grep -q "agents cannot" <<<"$R" || fail "an agent restarted the app: $R"
echo "ok   agents are refused"

R=$(call app '{"cmd":"app.restart"}')
[ "$(field data version <<<"$R")" = 0.2.0 ] || fail "app.restart: $R"
sleep 1
[ "$(marker)" = old ] || fail "replaced before the app quit"
[ ! -e "$SB/opened" ] || fail "opened while the old app still ran"
kill "$APP_PID"; wait "$APP_PID" 2>/dev/null || true   # the app quits itself
for _ in $(seq 40); do [ -e "$SB/opened" ] && break; sleep 0.25; done
[ "$(marker)" = new ] || fail "not replaced after the app quit: $(cat "$SB/daemon.log")"
[ "$(cat "$SB/opened")" = "-g $HOME/Applications/Setu.app" ] || fail "opened (in the background): $(cat "$SB/opened" 2>/dev/null)"
[ "$(wc -l < "$SB/opened" | tr -d ' ')" = 1 ] || fail "opened more than once"
echo "ok   restart: waited for the quit, replaced the app, opened it once"

ST=$(call app '{"cmd":"app.status"}')
[ -z "$(field data ready <<<"$ST")" ] && [ "$(field data installed <<<"$ST")" = 0.2.0 ] || fail "after: $ST"
[ -n "${FIXTURES:-}" ] && printf '%s' "$ST" > "$FIXTURES/app-status-current.json"
R=$(call app '{"cmd":"app.restart","auto":true}')
grep -q "no newer Setu.app" <<<"$R" || fail "a restart with nothing newer: $R"
echo "ok   nothing left to restart into"

R=$(call app '{"cmd":"update.check"}')
grep -q "not installed with Homebrew" <<<"$R" || fail "update.check in a sandbox: $R"
echo "ok   update.check only for a Homebrew install"
echo "PASS app-update-e2e"

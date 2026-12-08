#!/bin/bash
# Git maintenance herds (`githerd.rs`, `daemon/git_cmds.rs`):
# - The daemon sets maintenance.auto=false and gc.auto=0 in a managed repo where they are unset,
#   leaves a user's explicit value alone, and touches no unmanaged repo.
# - With the keys set, parallel fetches start no maintenance.
# - A herd of automatic maintenance runs on a managed repo is cut to one; a herd on an
#   unmanaged repo, and a manual `git gc`, are left alone.
# - `setu maintain` packs loose objects; turning git.own_maintenance off unsets what Setu set.
# Own HOME and SETU_HOME, non-80 ports. Fake data only.
# Usage: crates/setu/e2e/git-herd-e2e.sh <path-to-setu-binary>
set -euo pipefail
BIN="$(cd "$(dirname "${1:?path to setu binary}")" && pwd)/$(basename "$1")"
SB=/tmp/setu-git-herd-e2e
export HOME="$SB/home" SETU_HOME="$SB/setu"
DAEMON_PID=""
cleanup() {
  pkill -f "$SB/" 2>/dev/null || true
  [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null || true
  sleep 1; [ -n "${KEEP:-}" ] || rm -rf "${SB:?}"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
rm -rf "${SB:?}"; mkdir -p "$SB/seed" "$SB/blobs" "$HOME" "$SETU_HOME/config/projects"
G="git -c user.email=e@e -c user.name=e -c commit.gpgsign=false -c protocol.file.allow=always"
(cd "$SB/seed" && $G init -q -b main . && echo hi > README.md && $G add -A && $G commit -q -m init)
for r in st st2 other; do $G clone -q --bare "$SB/seed" "$SB/$r.git"; done
$G -C "$SB/st.git" worktree add -q "$SB/st/main" main
$G -C "$SB/st2.git" worktree add -q "$SB/st2/main" main
# A user's explicit choice, which Setu must keep.
git -C "$SB/st2.git" config maintenance.auto true
cat > "$SETU_HOME/config/config.toml" <<'TOML'
proxy_port = 17794
dns_port = 25365
path = "/usr/bin:/bin"

[runs]
check_every = "1s"
TOML
for p in st st2; do
  cat > "$SETU_HOME/config/projects/$p.toml" <<TOML
project = "$p"
repo = "$SB/$p.git"
domain = "$p.localhost"
preset = []
auto_install = false
TOML
done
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
# loose <repo> <tag>: write 40000 new loose objects.
loose() {
  python3 -I -c 'import sys
d, tag = sys.argv[1], sys.argv[2]
for i in range(40000): open(f"{d}/{i}", "w").write(f"{tag} {i} " + "x" * 300)' "$SB/blobs" "$2"
  ls "$SB/blobs" | sed "s#^#$SB/blobs/#" | git -C "$1" hash-object -w --stdin-paths >/dev/null
}
count() { git -C "$1" count-objects -v | awk '/^count:/ {print $2}'; }
# runs <repo>: automatic maintenance runs working in that repo right now.
runs() {
  local n=0
  for p in $(pgrep -f 'maintenance run --auto' || true); do
    [ "$(lsof -a -p "$p" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p')" = "$(cd "$1" && pwd -P)" ] && n=$((n + 1))
  done
  echo "$n"
}

"$BIN" daemon >>"$SB/daemon.log" 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 50); do "$BIN" ls >/dev/null 2>&1 && break; sleep 0.2; done
"$BIN" ls >/dev/null 2>&1 || fail "daemon did not come up"
# The daemon takes over the keys in the background just after it starts.
for _ in $(seq 1 30); do
  [ "$(git -C "$SB/st.git" config --local --get maintenance.auto)" = false ] && [ "$(git -C "$SB/st.git" config --local --get gc.auto)" = 0 ] && break
  sleep 0.5
done

echo "== the daemon owns maintenance where it is unset, and only there"
[ "$(git -C "$SB/st.git" config --local --get maintenance.auto)" = false ] || fail "maintenance.auto not set on st.git"
[ "$(git -C "$SB/st.git" config --local --get gc.auto)" = 0 ] || fail "gc.auto not set on st.git"
[ "$(git -C "$SB/st2.git" config --local --get maintenance.auto)" = true ] || fail "a user's explicit value was changed"
git -C "$SB/other.git" config --local --get maintenance.auto >/dev/null && fail "an unmanaged repo was touched"
DOC=$("$BIN" doctor --json 2>/dev/null || true)
printf '%s' "$DOC" | python3 -I -c 'import json,sys
t=sys.stdin.read(); c=[x for x in json.loads(t[t.index("["):]) if x["name"]=="git maintenance"][0]
assert not c["ok"] and "st2.git" in c["detail"] and "st.git," not in c["detail"], c' || fail "doctor does not name st2.git alone"

echo "== with the keys set, parallel fetches start no maintenance"
loose "$SB/st.git" a
git -C "$SB/st.git" remote add origin "$SB/seed" 2>/dev/null || true
FETCHES=()
for i in 1 2 3 4 5 6; do
  git -C "$SB/st/main" fetch -q origin & FETCHES+=($!)
  git -C "$SB/st.git" fetch -q origin & FETCHES+=($!)
done
wait "${FETCHES[@]}"
sleep 0.5
[ "$(runs "$SB/st.git")" = 0 ] && [ "$(runs "$SB/st/main")" = 0 ] || fail "fetches started maintenance"
[ "$(count "$SB/st.git")" -ge 40000 ] || fail "something repacked st.git already"

echo "== a herd on a managed repo is cut to one; an unmanaged herd and a manual gc are left alone"
loose "$SB/other.git" b
for i in 1 2 3 4 5 6; do
  git -C "$SB/st.git" -c maintenance.auto=true -c gc.auto=6700 maintenance run --auto --detach
  git -C "$SB/st/main" -c maintenance.auto=true -c gc.auto=6700 maintenance run --auto --detach
done
for i in 1 2 3 4; do git -C "$SB/other.git" maintenance run --auto --detach; done
(git -C "$SB/st2.git" gc --quiet; echo "manual gc exit $?" > "$SB/manual-gc") &
GC=$!
sleep 0.3
echo "other.git: $(runs "$SB/other.git") runs (unmanaged, left alone)"
[ "$(runs "$SB/other.git")" -ge 2 ] || fail "the unmanaged herd should still be running"
sleep 2.5
LEFT=$(( $(runs "$SB/st.git") + $(runs "$SB/st/main") ))
[ "$LEFT" -le 1 ] || fail "$LEFT maintenance runs still on st.git"
wait "$GC" || true
grep -q "manual gc exit 0" "$SB/manual-gc" || fail "the manual gc was stopped: $(cat "$SB/manual-gc")"
EV=$("$BIN" history --kind worktree --json)
echo "$EV" | grep -q "git-herd-stopped" || fail "no herd-stopped event: $EV"
STOPPED=$(echo "$EV" | python3 -I -c 'import re,sys; print(sum(int(n) for n in re.findall(r"\"stopped_runs\":\s*(\d+)", sys.stdin.read())))')
echo "stopped $STOPPED of the 12 runs started on st.git"
[ "$STOPPED" -ge 3 ] || fail "only $STOPPED runs were stopped: $EV"
echo "$EV" | grep "git-herd-stopped" | grep -q "other.git" && fail "the unmanaged repo's herd was touched: $EV"
for _ in $(seq 1 60); do [ "$(runs "$SB/st.git")$(runs "$SB/st/main")$(runs "$SB/other.git")" = 000 ] && break; sleep 1; done
git -C "$SB/st.git" fsck --no-progress >/dev/null 2>&1 || fail "st.git is damaged after stopping the herd: $(git -C "$SB/st.git" fsck --no-progress 2>&1 | head -5)"

echo "== setu maintain packs a managed repo"
loose "$SB/st.git" c
BEFORE=$(count "$SB/st.git")
OUT=$("$BIN" maintain)
echo "$OUT"
AFTER=$(count "$SB/st.git")
[ "$AFTER" -lt "$BEFORE" ] || fail "loose objects $BEFORE -> $AFTER after setu maintain"
echo "$OUT" | grep -q "st2.git" && fail "maintain ran on st2.git, whose automatic maintenance is on"
R=$(call mcp '{"cmd":"git.maintain"}')
echo "$R" | grep -q '"ok":false' || fail "an agent started maintenance: $R"

echo "== turning the setting off puts back exactly what Setu set, retrying while git's config lock is held"
touch "$SB/st.git/config.lock"
call app '{"cmd":"settings.set","changes":{"git.own_maintenance":false}}' | grep -q '"ok":true' || fail "settings.set"
sleep 3
[ "$(git -C "$SB/st.git" config --local --get maintenance.auto)" = false ] || fail "a key changed while git's config lock was held"
rm -f "$SB/st.git/config.lock"
for _ in $(seq 1 20); do
  git -C "$SB/st.git" config --local --get maintenance.auto >/dev/null || git -C "$SB/st.git" config --local --get gc.auto >/dev/null || break
  sleep 0.5
done
git -C "$SB/st.git" config --local --get maintenance.auto >/dev/null && fail "maintenance.auto still set on st.git"
git -C "$SB/st.git" config --local --get gc.auto >/dev/null && fail "gc.auto still set on st.git"
[ "$(git -C "$SB/st2.git" config --local --get maintenance.auto)" = true ] || fail "the user's value on st2.git changed"

echo "PASS git-herd-e2e"

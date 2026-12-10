#!/bin/bash
# End-to-end check of auto-removal (slice 7, part 2) in a throwaway sandbox: temp bare "origin",
# a bare project repo, fake files only. Never touches a real repo. Durations are tiny.
# Usage: CARGO_TARGET_DIR=... crates/setu/e2e/autoremove-e2e.sh <path-to-setu-binary>
set -euo pipefail
BIN="${1:?path to setu binary}"
SB=/tmp/setu-ar-e2e
export SETU_HOME="$SB/home"
DAEMON_PID=""
cleanup() {
  [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null || true
  sleep 1
  rm -rf "${SB:?}"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo; echo "== $*"; }
wait_for() { # wait_for <seconds> <cmd...>
  local n=$(( $1 * 5 )); shift
  for _ in $(seq 1 "$n"); do "$@" >/dev/null 2>&1 && return 0; sleep 0.2; done
  return 1
}
# grep reads all of `setu ls` here: under pipefail, `grep -q` exits at the first match and the
# still-writing `setu ls` then fails with SIGPIPE (exit 141), failing a check that matched.
is_running() { "$BIN" ls | grep "$1 *running" >/dev/null; }

rm -rf "${SB:?}"
mkdir -p "$SB/seed" "$SETU_HOME/config/projects"
G="git -c user.email=e@e -c user.name=e -c commit.gpgsign=false -c protocol.file.allow=always -c maintenance.auto=false -c gc.auto=0"
cd "$SB/seed"
$G init -q -b main .
printf 'local.db\n.env.local\n' > .gitignore
echo hello > README.md
$G add . && $G commit -q -m init
cd "$SB"
$G clone -q --bare seed origin.git
$G clone -q --bare origin.git app.git
$G -C app.git config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'
$G -C app.git fetch -q origin
$G -C app.git worktree add -q "$SB/app/main" main

# merged_after = 0s: any recorded stop makes a merged branch old enough. grace = 2s.
cat > "$SETU_HOME/config/config.toml" <<'TOML'
proxy_port = 17781
stop_runs_on_exit = true
dns_port = 25354

[auto_remove]
enabled = true
merged_after = "0s"
idle_after = "14d"
grace = "2s"
daily_cap = 5
TOML
cat > "$SETU_HOME/config/projects/ar.toml" <<'TOML'
project = "ar"
repo = "/tmp/setu-ar-e2e/app.git"
domain = "ar.local"
preset = []

[ports.web]

[procs.web]
run = "exec python3 -m http.server {port.web} --bind 127.0.0.1"
port = "web"

[worktree]
min_free = "1MiB"
TOML

"$BIN" daemon >"$SB/daemon.log" 2>&1 &
DAEMON_PID=$!
wait_for 10 "$BIN" ls || fail "daemon did not come up"

step "create two worktrees: feat/merged (pushed and merged into origin main) and feat/dirty (unmerged, dirty)"
"$BIN" new ar feat/merged --start
"$BIN" new ar feat/dirty --start
M="$SB/app/feat/merged"
D="$SB/app/feat/dirty"
echo 'SECRET=1' > "$M/.env.local"                 # ignored file: must be archived, not lost
echo feature > "$M/feature.txt"
$G -C "$M" add feature.txt && $G -C "$M" commit -q -m feature
$G -C "$M" push -q origin HEAD:refs/heads/feat/merged
$G -C "$SB/origin.git" update-ref refs/heads/main "$($G -C "$M" rev-parse HEAD)"   # the "merge"
echo wip > "$D/wip.txt"                           # untracked: dirty
wait_for 20 is_running ar/feat-merged || fail "merged run did not start"
wait_for 20 is_running ar/feat-dirty || fail "dirty run did not start"
"$BIN" down ar/feat-merged
"$BIN" down ar/feat-dirty

step "dry run: reports, changes nothing"
OUT=$("$BIN" autoremove --dry-run); echo "$OUT"
echo "$OUT" | grep -q "ar/feat-merged .*candidate-added" || fail "merged branch should be reported as a candidate"
[ -d "$M" ] || fail "dry run removed something"
if "$BIN" ls --json | grep -q '"candidate_since"'; then fail "dry run must not record a candidate"; fi

step "real run: becomes a candidate, visible in ls; the dirty one is skipped"
OUT=$("$BIN" autoremove); echo "$OUT"
echo "$OUT" | grep -q "ar/feat-merged .*candidate-added" || fail "expected candidate-added"
echo "$OUT" | grep -q "ar/feat-dirty .*skipped.*\[dirty\]" || fail "dirty branch should be skipped with its reason"
[ -d "$M" ] || fail "must not be removed before grace"
"$BIN" ls | tee "$SB/ls.txt"
grep -q "will be removed in .*merged (ancestor)" "$SB/ls.txt" || fail "ls should show the pending removal"
grep -q 'pin ar/feat-merged' "$SB/ls.txt" || fail "ls should say how to keep it"
"$BIN" ls --json | grep -q '"candidate_since"' || fail "ls --json should carry removal.candidate_since"

step "before grace ends: still kept"
OUT=$("$BIN" autoremove); echo "$OUT"
if echo "$OUT" | grep -q "ar/feat-merged .*removed"; then
  echo "(grace already elapsed on this machine)"
else
  echo "$OUT" | grep -q "candidate-kept" || fail "expected candidate-kept"
  [ -d "$M" ] || fail "removed before grace"
fi

step "after grace: removed with an archive; the branch is kept"
if [ -d "$M" ]; then
  sleep 3
  OUT=$("$BIN" autoremove); echo "$OUT"
  echo "$OUT" | grep -q "ar/feat-merged .*removed" || fail "expected removed after grace"
fi
[ ! -d "$M" ] || fail "merged worktree should be gone"
ARC=$(ls "$SETU_HOME"/archive/ar/feat-merged/*.tar) || fail "archive missing"
echo "archive: $ARC"
tar -tf "$ARC" | grep -q '.env.local' || fail "archive should hold the ignored .env.local"
$G -C "$SB/app.git" rev-parse --verify -q refs/heads/feat/merged >/dev/null || fail "branch must be kept"
EV=$("$BIN" history --kind autoremove --limit 200 --json)
echo "$EV" | grep -q '"op": "autoremove-candidate"' || fail "candidate not audited"
echo "$EV" | grep -q '"op": "autoremove-removed"' || fail "removal not audited"
echo "$EV" | grep -q '"op": "autoremove-skipped"' || fail "skip not audited"

step "the unmerged dirty branch was never touched"
[ -f "$D/wip.txt" ] || fail "dirty worktree was touched"
"$BIN" ls | grep 'ar/feat-dirty' >/dev/null || fail "dirty run should still be registered"

step "pin keeps a candidate: restore, make it a candidate, pin, and it survives past grace"
"$BIN" restore ar/feat-merged >/dev/null
"$BIN" up "$M" >/dev/null
wait_for 20 is_running ar/feat-merged || fail "restored run did not start"
"$BIN" down ar/feat-merged
OUT=$("$BIN" autoremove 2>&1) || true
echo "$OUT" | grep -q "candidate-added" || fail "expected a new candidate; autoremove said: $OUT"
"$BIN" pin ar/feat-merged >/dev/null
sleep 3
OUT=$("$BIN" autoremove); echo "$OUT"
echo "$OUT" | grep -q "ar/feat-merged .*candidate-cleared.*pinned" || fail "pin should reset the candidate"
[ -d "$M" ] || fail "pinned worktree was removed"

step "disabled means off"
sed -i.bak 's/enabled = true/enabled = false/' "$SETU_HOME/config/config.toml"
refusal=$("$BIN" autoremove 2>&1 || true)
echo "$refusal" | grep -q "auto_remove is off" || fail "disabled run should refuse: $refusal"
echo "$refusal"
echo "$refusal" | grep -q "autoremove --plan" || fail "the refusal should point at the approval flow"

step "approved removal with auto-removal off: a tool cache keeps it until excluded"
"$BIN" unpin ar/feat-merged >/dev/null
mkdir -p "$M/.toolcache" && echo '{}' > "$M/.toolcache/hook.json"
OUT=$("$BIN" autoremove --plan); echo "$OUT"
echo "$OUT" | grep -q "ar/feat-merged .*\[dirty\].*\.toolcache" || fail "the tool cache should keep it as dirty"
echo "$OUT" | grep -q "ar/feat-dirty .*\[dirty\]" || fail "the real work should be kept as dirty"
echo "$OUT" | grep -q "nothing is safe to remove now" || fail "no plan expected yet"
printf '\n[worktree]\nmin_free = "1MiB"\nexclude = [".toolcache"]\n' > "$SB/wt.toml"
sed -i.bak '/^\[worktree\]/,$d' "$SETU_HOME/config/projects/ar.toml"
cat "$SB/wt.toml" >> "$SETU_HOME/config/projects/ar.toml"
$G -C "$SB/app.git" worktree add -q -b raw "$SB/elsewhere/raw" main   # a worktree Setu does not manage
OUT=$("$BIN" autoremove --plan); echo "$OUT"
echo "$OUT" | grep -q "would remove (1)" || fail "the merged worktree should now be planned"
echo "$OUT" | grep -q "ar/feat-merged .*merged" || fail "planned with its reason"
echo "$OUT" | grep -q "$SB/elsewhere/raw" || fail "the unmanaged worktree should be listed"
ID=$(echo "$OUT" | sed -n 's/^plan \([0-9a-f]\{6\}\):.*/\1/p')
[ -n "$ID" ] || fail "no plan id printed"
[ -d "$M" ] || fail "a plan removed something"
"$BIN" autoremove --show | grep -q "plan $ID: 1 worktree" || fail "--show should print the stored plan"
WRONG=$("$BIN" autoremove --apply ffffff 2>&1 || true)
echo "$WRONG" | grep -q "is not the current plan" || fail "a wrong id must be refused: $WRONG"
[ -d "$M" ] || fail "a refused apply removed something"
OUT=$("$BIN" autoremove --apply "$ID"); echo "$OUT"
echo "$OUT" | grep -q "ar/feat-merged .*removed" || fail "the planned worktree should be removed"
[ ! -d "$M" ] || fail "merged worktree should be gone after apply"
[ -f "$D/wip.txt" ] || fail "the dirty worktree was touched by apply"
[ -d "$SB/elsewhere/raw" ] || fail "an unmanaged worktree was touched"
ARC=$(ls -t "$SETU_HOME"/archive/ar/feat-merged/*.tar | head -1)
tar -tf "$ARC" | grep -q '.toolcache/hook.json' || fail "the excluded cache should be archived, not lost"
AGAIN=$("$BIN" autoremove --apply "$ID" 2>&1 || true)
echo "$AGAIN" | grep -q "already accepted" || fail "a plan applies once: $AGAIN"
STATUS=$("$BIN" autoremove --status "$ID")
echo "$STATUS" | grep -q 'completed' || fail "apply result was not retained: $STATUS"
"$BIN" history --kind autoremove --limit 200 --json | grep -q '"op": "autoremove-approved-removed"' || fail "approved removal not audited"

step "disk --worktrees: each worktree's own files"
OUT=$("$BIN" disk --worktrees); echo "$OUT"
echo "$OUT" | grep -q "own files" || fail "disk --worktrees should show own files"
echo "$OUT" | grep -q "worktrees' own files" || fail "disk --worktrees should total own files"

echo; echo "ALL OK"

# Slice 7: worktree lifecycle, writer claims, and robust auto-removal

Sources to port from (proven behaviour, not to copy blindly):
- v1 `~/.setu/lib.js` (createWorktree, assertRemovableWorktree, envLocalPath, baseBranchRef, ensureSetuExcludes)
- v1 `~/.setu/worktree-removal.js` and `~/.setu/remove-command.js` (the removal state machine)
- v1 `~/.setu/writer-claims.js` and `~/.setu/writer-claims-cli.js`
- the invariants in `~/Documents/handoffs/setu-v2-2026-11-11/V1-REVIEW.md` §4 (7–19), and defect D1 in §6

## What you get

### Lifecycle
- **`setu new <project> <branch> [--from <base>] [--start]`:**
  - fetch;
  - `git worktree add -b <branch> <project-dir>/<branch> <base>`. The default base is `origin/staging` if it exists, else `origin/<default branch>`; the project config can set it;
  - link the env files the project declares (`[worktree] link = ["apps/quivly-app/.env.local"]`, symlinked from the main worktree);
  - copy the files the project declares (`[worktree] copy = [...]`, ignored files only);
  - run the `[setup]` steps (for example `bun install --frozen-lockfile`).

  It refuses an existing branch worktree, a run-name collision, and a disk below the free-space floor (the v1 admission idea).
- **`setu adopt <path>`:** register an existing worktree. It installs nothing and changes nothing.
- **`setu rm <run> [--force]`:** a persisted, retryable operation. In order:
  1. stop the run;
  2. check the guards;
  3. archive irreplaceable ignored files;
  4. move the checkout into `<project dir>/.setu-trash` and `git worktree prune` (fallback: `git worktree remove`);
  5. drop state;
  6. release the port lease;
  7. write a marker.

  The branch is always kept, and a retry resumes from the recorded step.

  **Step 4, measured.** A checkout with a 336k-file `node_modules` on an idle Mac:

  | Option | Time until `rm` returns | Notes |
  |---|---|---|
  | `git worktree remove` (the old step 4) | 37 s idle, over 120 s under load | deletes in place; an interrupted run leaves a half-deleted tree |
  | delete declared deps first, then `git worktree remove` | not measured; same work | the same files are deleted before returning |
  | parallel delete, then `git worktree remove` | not measured; still blocking | more disk contention while agents work |
  | **rename into a same-volume trash, then `git worktree prune`** | **0.09 s** | the delete (29 s) runs in the background |

  Setu takes the rename path. A lock refuses before the move, because `prune` skips locked entries. The move is skipped (and `git worktree remove` used) when the path is a symlink, another worktree is nested inside it, the trash is not a real directory, or the rename fails (another volume). After `prune`, state is dropped only when git no longer lists the checkout at its old or its trash path. One background sweeper per daemon empties the trash, so sweeps never overlap; each sweep deletes up to 4 trees at once (4 trees of 336k files: 155 s one at a time, 58 s four at a time), deleting only direct children that are real directories and not registered worktrees; it never follows symlinks. The daemon also sweeps every project's trash at startup, so a delete cut short by a restart finishes. Space is freed a minute or two after `rm` returns; the CLI says so.

  If the fallback `git worktree remove` is interrupted, the checkout is left with tracked files deleted; the retry accepts a tree whose only changes are those deletions, and still refuses any edit or new file.
- **`setu restore <run>`:** recreate the worktree from its kept branch and put back the archived files.

### Writer claims (agents coordinate edits)
- **`setu claim <run> [--as <name>] [--pid <pid>]`, `release <run>`, `claims`:**
  - A claim records the holder's name, its pid and pid start time, and a heartbeat.
  - A claim is stale when its pid is gone (incarnation checked) or its heartbeat is older than a TTL (default 2 h).
  - Stale claims are shown as stale and can be taken over.
- **Guards:** destructive actions refuse while a live claim exists: disk clean, `rm`, auto-removal, and restart from another actor.
- **MCP:** `worktree_claim`, `worktree_release`, `worktree_claims`, plus `worktree_new`, `worktree_adopt`, `worktree_remove` (never `--force`).
- **Setu.app:** a claim badge per run, showing who holds it.

### Auto-removal, robust (opt-in)
1. **Unknown means keep.** Age comes only from Setu's own event times: last stop, last proxied request, last start. A run Setu never started counts as stopped from when Setu first saw it. Any missing input, git error or timeout skips the worktree.
2. **Proven safe, re-checked right before deleting:**
   - not `main`;
   - clean, including untracked files;
   - every commit on the remote, checked against a fresh fetch (a failed fetch means skip);
   - no process with its cwd inside;
   - no live claim;
   - the run is stopped.
3. **Merged means proven merged:** `git branch --merged <base>`, or the PR merged according to `gh` (that catches squash merges). If `gh` fails, the branch counts as not merged.
4. **Nothing irreplaceable is lost.** Ignored files that are neither declared regenerable (`[[disk.item]]`) nor dependencies are archived to `~/.local/share/setu/archive/<project>/<run>/<ts>.tar` and kept 30 days. `restore` brings them back.
5. **Two phases:** a worktree first becomes a candidate, visible in `ls` and the app, and is removed after a grace period (default 24 h) unless pinned. There is a daily cap (default 5), and every step is audited. Sweeps walk the runs from a saved cursor, so when the cap stops one, the next day continues where it stopped instead of starting again from the first run name; reaching the cap is audited once a day (`autoremove-capped`).

**Config (`~/.config/setu/config.toml` `[auto_remove]`):**

| Key | Default |
|---|---|
| `enabled` | `false` |
| `merged_after` | `24h` |
| `idle_after` | `14d` |
| `grace` | `24h` |
| `daily_cap` | `5` |

### Approved removal (plan, then apply)
Hourly removal stays off on a machine whose owner wants every cleanup reported first. `setu autoremove --plan` runs the same evaluation (rules 1 to 4, the same thresholds) with no grace period, stores the eligible worktrees as a plan (run, HEAD, last recorded use, reason) under a six-hex id in the `meta` table, and removes nothing. `setu autoremove --apply <id>` removes exactly that plan within a day: an entry used since, at a different HEAD, pinned or no longer eligible is kept, and every removal still goes through `rm` and its guards. The approval replaces the grace period and the daily cap. A plan is consumed by its first apply. Over MCP an agent can make a plan but not apply one. The plan also lists the repo's git worktrees that have no run, which Setu never removes.

`[worktree] exclude` names untracked tool output (an agent or editor cache) that should never count as local changes. Setu appends the paths to the repo's `info/exclude` (on `new`, adopt and every evaluation), so `rm` archives them with the other ignored files. On one machine in Nov 2026, 22 of 147 skipped worktrees were dirty only because of such a cache.

`[worktree] adopt` and `scratch` take absolute path patterns. At the hourly maintenance tick (and at daemon start), unmanaged worktrees of the repo whose path matches are registered like `setu adopt`, without linking files. Registration records `stopped_at`, so age counts from adoption, never from file times. `scratch` adds one proof to `merge_proof`: with a fresh fetch, a declared scratch worktree whose commits on no remote are all merges (`git log --no-merges HEAD --not --remotes` is empty) counts as merged. Every removal path re-checks it, like any other merge proof. On one machine on 2 Dec 2026, 18 worktrees of one repo were unmanaged (agent task folders, agent worktrees, merge checks in `/tmp`), and merge-check leftovers held about 13 GB.

An evaluation fetches each repo once, not once per worktree: all worktrees share the repo's refs.

## Verification
- **Unit tests, on temp git repos with a bare remote:**
  - new, adopt, rm and restore;
  - every refusal: dirty tree, untracked files, unpushed commits, a live process, a live claim, `main`, a missing age (the D1 case), a failed fetch, ignored data archived and restored;
  - a crash between steps, then a retry;
  - squash-merged detection with a fake `gh`;
  - claim staleness by pid incarnation and by TTL.
- **Sandbox end to end:** new, then start, then claim, then refused removal, then release, then rm, then restore.
- **Live:** `new` and `rm` on a throwaway quivly-app branch. That needs the owner's go-ahead, because it runs `bun install`.
- No app launches.

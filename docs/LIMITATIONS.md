# Known limitations

Append-only log of limits found in real use. Each entry: what happened, the cause in Setu, and where the fix is tracked. A fixed entry stays, marked with the version that fixed it. Later status lines may be added under an entry; its original text stays as written.

## 2026-11-18: disk and ports run out when agents keep hundreds of worktrees

**What happened (one Mac, 460 GB data volume):**
- The data volume reached 100% (1.2 GB free) with about 317 worktrees, 216 of them in one project. Setu refused new worktrees, and installs, tests and builds failed in every agent session.
- The 1,000-port range (4000 to 4999) ran out. 297 runs held 1,050 leases; one project leased 5 ports per run (`web` plus four Inngest ports).

**Causes in Setu:**
- **Ports are never freed on stop.** A run keeps its lease until `setu rm` or `setu forget`. Ports for an optional process (Inngest) are leased even for runs that never start it.
- **Dependencies are never cleaned.** `node_modules` has no clean policy (`dependencies are kept`), so an idle worktree keeps its whole installed tree forever. Its data is shared with Bun's cache through APFS clones, but each of its roughly 310,000 files still costs filesystem metadata (measured below).
- **Auto-removal is too slow and too narrow for agent churn.** It removes at most `daily_cap = 5` worktrees a day, after `merged_after = 24h` plus `grace = 24h`, or `idle_after = 14d`. Worktrees Setu never ran (created with `setu new` and used only for tests) have no recorded event times, so they are never candidates ("unknown means keep").
- **There is no low-disk warning.** Setu noticed only when an operation failed near 1 to 2 GB free.

**Measured (18 Nov):**
- One idle worktree: 312,051 files, 4.08 GB logical, 0.10 GB private data (APFS `ATTR_CMNEXT_PRIVATESIZE`).
- The same worktree's `node_modules`: 301,840 files, 3.96 GB logical, 0 GB private.
- Removing 9 such worktrees freed 3.45 GB of `df` free space, about 0.38 GB each. The difference from private data is filesystem metadata for the files.
- A worktree that ran the dev server adds about 2.6 GB of unique `.next` output.

**Fix tracked in:** `docs/slices/12-disk-at-scale.md`.

**Status on 2026-12-05 (v0.1.15):**
- Ports: partly fixed in 0.1.13. When the range is full, ports are reclaimed from long-idle stopped runs. A stopped run still keeps its lease otherwise, and optional-process ports are still leased up front.
- Dependencies: still kept. A `deps` disk item has no clean policy. `setu up` now installs a missing tree before it starts the run.
- Auto-removal: the policy is configurable and never-run worktrees now get an age from when Setu first sees them (`state::stamp_unknown_ages`), so they can become candidates. Approved removal (`setu autoremove --plan`, then `--apply <id>`) shipped in 0.1.14, and adoption of worktrees made outside Setu in 0.1.15. The machine in this entry has run hourly removal since 2 Dec. See the 2026-12-05 entry for what that showed.
- Low disk: `setu new` refuses below `[worktree] min_free` (default 2 GiB). There is still no early warning in `setu ls`, the app or MCP.
- A second data point for space per removed worktree: the 25 Oct cleanup on the same Mac freed about 19.6 GB of `df` for about 185 worktrees, about 0.11 GB each, against 0.38 GB measured here. Measure again with `df` around a large sweep before using either figure for planning.

## 2026-11-18: `setu rm` answers "already removed" for a recreated worktree

**What happened:** a worktree removed earlier was created again for the same branch and run name. `setu rm` then answered "was already removed" and did nothing, although the folder existed, `git worktree list` showed it at a live HEAD, and `setu ls` showed the run.

**Likely cause:** the removal record from the first `rm` is matched by run name, without checking whether the worktree on disk is the same one (path, creation time, HEAD). A recreated worktree inherits the old record.

**Fix tracked in:** not yet planned; slice 12 approved removal (C) must key removal state to the worktree instance, not only the run name.

**Status on 2026-12-05:** confirmed in code. `worktree::rm` returns `already` for any finished record of the run key, and only `restore` deletes that record. Under hourly auto-removal it is worse: the sweep would log the recreated worktree as removed and count it against the daily cap while removing nothing. Fixed in 0.1.16 (#55): a finished record whose path holds a live checkout again is treated as a new removal, with the full guards; a refusal leaves the old record untouched.

## 2026-11-18: "merged" by ancestry removes brand-new worktrees

**What happened:** a cleanup that called a worktree merged when its HEAD was contained in the base branch removed worktrees a lane had created minutes earlier: a fresh branch with no commits is always contained in its base.

**Rule for any Setu auto-removal (slice 12, C):** a worktree is merged only when its branch has its own merged pull request and no open one, and it is never a candidate while its folder or HEAD commit is younger than 6 hours.

**Status on 2026-12-05:** only the age half of this rule shipped.
- Setu's auto-removal does accept ancestry ("merged (ancestor)"), and also merge-tree, cherry and `gh` proofs.
- A worktree becomes a candidate only after `merged_after` of recorded idle time, and is removed only after a further `grace`. Both count from Setu's own events, never from file times. The defaults are 24h and 24h; the machine in these entries has used 2h and 6h since 2 Dec.
- So a fresh, untouched branch can be removed after `merged_after + grace`. It is clean and pushed (the guards ensure that), so no checkout work is lost, but a lane that has not committed yet loses its folder.
- Open decision: require the branch to have commits of its own (or its own merged PR) for an ancestry proof.

## 2026-12-05: the daily cap starves candidates late in the alphabet

**What happened (the same Mac, one project):**
- Hourly auto-removal with `daily_cap = 100` removed exactly 100 worktrees on each of two days, in the first sweeps after local midnight (when the counter resets), while 106 to 143 new worktrees were created a day (`setu history`, UTC days).
- On 4 Dec the removals ran through run names in alphabetical order and stopped partway through the `c` names.
- Candidates whose names sort later (`fix-*`, `perf-*`, and other projects' runs) that had passed their grace on 3 Dec were still waiting on 5 Dec, about 165 in all.

**Cause in Setu:** `autoremove::sweep` walked runs in run-name order (the state's `BTreeMap`) and removed each eligible past-grace candidate until the cap was reached. With more candidates than the cap every day, the same early names always won.

**Cause in Setu, second part:** a candidate kept because the cap was reached was not audited (and quiet skips never are), so `setu history` gave no reason why it stayed.

**Fixed in 0.1.16** (#54, which took over #55's ordering). Sweeps still visit runs in name order, but a saved cursor makes each sweep start after the last run the previous one visited, so the cap no longer always lands on the same early names. Reaching the cap is audited once a day as `autoremove-capped`, with the count of candidates past grace, and a dry run counts its own would-removes against the cap. The cap itself is configuration: on this machine it was raised to 300 on 5 Dec.

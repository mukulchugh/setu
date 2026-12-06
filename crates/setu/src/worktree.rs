//! Worktree lifecycle (slice 7): `new`, `adopt`, `rm` (a persisted, resumable operation) and
//! `restore`. Plan: docs/slices/07-worktrees.md. Everything here is blocking and runs on the
//! blocking pool; git always has a timeout, and an unknown git outcome is never turned into a
//! known one (V1-REVIEW invariants 7-19). The daemon owns state, stops and port leases and
//! plugs into `rm` through `RmHost`, so the state machine is testable without a daemon.
#![allow(dead_code)]

use crate::db::Db;
use crate::disk;
use crate::model::{DiskItem, ProjectConfig, SetupStep, WorktreeCfg};
use crate::{naming, paths, presets, procinfo};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GIT_QUICK: Duration = Duration::from_secs(30);
const GIT_SLOW: Duration = Duration::from_secs(120);
/// `git worktree remove` deletes every file in place; a JS checkout has about 300k of them.
const GIT_REMOVE: Duration = Duration::from_secs(900);
const TAR_TIMEOUT: Duration = Duration::from_secs(600);
const STEP_TIMEOUT: Duration = Duration::from_secs(1800);
/// After a command exits, how long its output pipes may stay open (a background child can hold them).
const DRAIN_GRACE: Duration = Duration::from_secs(3);
/// Ignored data above this is refused rather than archived (override per call with `RmCtx.archive_cap`).
pub const ARCHIVE_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// `new` refuses below this much free space unless `[worktree] min_free` says otherwise.
pub const DEFAULT_MIN_FREE: u64 = 2 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------- running commands

// ---------------------------------------------------------------- names and refs

// ---------------------------------------------------------------- new

/// Where the main worktree lives: `<project dir>/main`.
pub use crate::repository::main_dir;

/// `[worktree] adopt`/`scratch` patterns: absolute (or `~/`), no `..` or empty segments, `*` and
/// `?` only within a segment (never `**`), a literal first segment, and two literal segments before
/// any bare `*` segment, so no pattern can sweep up a whole home, volume or temp folder.
#[cfg(test)]
pub use crate::repository::validate_path_pattern;

mod exec;
mod names;
mod create;
mod guards;
mod archive;
mod rm;
mod restore;
#[cfg(test)]
pub(crate) mod tests;
#[allow(unused_imports)]
pub use self::{exec::*, names::*, create::*, guards::*, archive::*, rm::*, restore::*};

// ---------------------------------------------------------------- guards

// ---------------------------------------------------------------- archive selection

// ---------------------------------------------------------------- rm: persisted operation

// ---------------------------------------------------------------- archive helpers

static TMP_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// ---------------------------------------------------------------- removed list

// ---------------------------------------------------------------- restore

// ---------------------------------------------------------------- audit

/// Record a worktree event (`autoremove-*` ops are kind `autoremove`). Failures are reported, never raised.
pub fn audit(actor: &str, client: Option<&str>, op: &str, run: &str, extra: serde_json::Value) {
    let kind = if op.starts_with("autoremove-") { "autoremove" } else { "worktree" };
    crate::db::record(crate::db::Event {
        ts: crate::db::now_secs(),
        actor: Some(actor.into()),
        client: client.map(String::from),
        kind,
        op: op.into(),
        run_key: Some(run.to_string()).filter(|r| !r.is_empty()),
        scope: None,
        name: None,
        detail: extra,
    });
}

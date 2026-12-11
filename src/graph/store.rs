//! The published graph of one worktree: `<root>/.grovekeeper/graph.bin`.

use super::{ENGINE_VERSION, Graph};
use crate::state;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DIR: &str = ".grovekeeper";
const GRAPH: &str = "graph.bin";
const LOCK_POLL: Duration = Duration::from_millis(20);
const MAX_GRAPH_BYTES: u64 = 512 << 20;

/// One source file as it was when the graph was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub rel: String,
    pub size: u64,
    pub mtime_ns: i128,
    pub ino: u64,
    /// blake3 of the content.
    pub hash: [u8; 32],
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Community {
    pub id: u32,
    pub label: String,
    pub size: u32,
}

/// Whole-graph results of `analyze::analyze`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Analysis {
    pub communities: Vec<Community>,
    pub god_nodes: Vec<String>,
    pub import_cycles: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub engine_version: u32,
    /// Milliseconds the build spent after scanning (assemble, analyze, re-stat).
    pub finish_ms: u64,
    /// Wall clock (ns since the epoch) when the build, or the last index refresh, started.
    pub build_started_ns: i128,
    /// RFC 3339, UTC.
    pub built_at: String,
    /// Recorded for display only; freshness is file set and content.
    pub head: Option<String>,
    pub branch: Option<String>,
    /// Sorted by path.
    pub index: Vec<IndexEntry>,
    pub graph: Graph,
    pub analysis: Analysis,
}

fn dir(root: &Path) -> PathBuf {
    root.join(DIR)
}

/// Refuse a `.grovekeeper/` that the repository tracks: its content would come
/// from whoever wrote the commit.
pub fn check_untracked(root: &Path) -> Result<()> {
    // `icase`: on a case-insensitive file system `.GROVEKEEPER/` is this directory.
    let pathspec = format!(":(icase){DIR}");
    let output = crate::git::run(root, &["ls-files", "-z", "--", &pathspec])?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    if !output.stdout.is_empty() {
        bail!(
            "{} contains files tracked by Git; grovekeeper will not use it until they are removed from the repository (git rm -r --cached {DIR})",
            dir(root).display()
        );
    }
    Ok(())
}

/// `<root>/.grovekeeper/` as a real directory (`0700`) with a `.gitignore` of
/// `*`, so nothing in it is tracked. Nothing in it is reached through a link.
fn ensure_dir(root: &Path) -> Result<PathBuf> {
    let dir = dir(root);
    state::private_real_dir(&dir)?;
    let ignore = dir.join(".gitignore");
    if state::read_regular(&ignore, 16).ok().flatten().as_deref() != Some(b"*\n") {
        state::write_atomic_nofollow(&ignore, b"*\n", false)?;
    }
    Ok(dir)
}

/// The stored graph; `None` when absent, not a regular file in a real
/// directory, larger than 512 MiB, undecodable or from another engine version.
pub fn load(root: &Path) -> Option<Stored> {
    let dir = dir(root);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    let bytes = state::read_regular(&dir.join(GRAPH), MAX_GRAPH_BYTES).ok()??;
    match postcard::take_from_bytes::<Stored>(&bytes) {
        Ok((stored, rest)) if rest.is_empty() && stored.engine_version == ENGINE_VERSION => {
            Some(stored)
        }
        _ => None,
    }
}

/// Publish atomically and durably. Callers hold the lock.
pub fn save(root: &Path, stored: &Stored) -> Result<()> {
    let dir = ensure_dir(root)?;
    let bytes = postcard::to_stdvec(stored).context("cannot encode the graph")?;
    state::write_atomic_nofollow(&dir.join(GRAPH), &bytes, true)
}

/// The per-worktree writer lock, held until dropped.
pub struct Lock {
    _file: File,
}

fn open_lock(root: &Path) -> Result<File> {
    check_untracked(root)?;
    let path = ensure_dir(root)?.join("lock");
    state::open_regular(&path, true).with_context(|| format!("cannot open {}", path.display()))
}
/// Take the lock, polling every 20 ms until `deadline` (`None` when it passed),
/// or blocking without one.
pub fn lock(root: &Path, deadline: Option<Instant>) -> Result<Option<Lock>> {
    let file = open_lock(root)?;
    let Some(deadline) = deadline else {
        file.lock().context("cannot lock the graph")?;
        return Ok(Some(Lock { _file: file }));
    };
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(Lock { _file: file })),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(error).context("cannot lock the graph");
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep(LOCK_POLL.min(deadline - now));
    }
}

/// Take the lock only if it is free now.
pub fn try_lock(root: &Path) -> Result<Option<Lock>> {
    lock(root, Some(Instant::now()))
}

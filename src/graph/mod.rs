//! Per-worktree code graphs, assembled from cached per-file facts.

pub mod analyze;
pub mod facts;
pub mod files;
pub mod lang;
pub mod query;
pub mod resolve;
pub mod store;

use crate::clock::now_ns;
use anyhow::{Context, Result};
use facts::{Cache, FileFacts, Hash, SymbolKind};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use store::{IndexEntry, Stored};

/// Version of the facts and graph formats; a mismatch means rebuild.
pub const ENGINE_VERSION: u32 = 5;

/// A build gave up because the sources kept changing (queries report it as withheld).
#[derive(Debug)]
pub struct SourcesChanged;

impl std::fmt::Display for SourcesChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sources changed during the build; the previous graph was kept")
    }
}

impl std::error::Error for SourcesChanged {}

/// Git's racy-timestamp window: a file modified this close to (or after) the
/// start of the build that indexed it is hashed on every check.
const RACY_NS: i128 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NodeKind {
    File,
    Module,
    Class,
    Interface,
    Enum,
    Struct,
    Trait,
    Function,
    Method,
    Field,
    Constant,
}

impl From<SymbolKind> for NodeKind {
    fn from(kind: SymbolKind) -> Self {
        match kind {
            SymbolKind::Module => NodeKind::Module,
            SymbolKind::Class => NodeKind::Class,
            SymbolKind::Interface => NodeKind::Interface,
            SymbolKind::Enum => NodeKind::Enum,
            SymbolKind::Struct => NodeKind::Struct,
            SymbolKind::Trait => NodeKind::Trait,
            SymbolKind::Function => NodeKind::Function,
            SymbolKind::Method => NodeKind::Method,
            SymbolKind::Field => NodeKind::Field,
            SymbolKind::Constant => NodeKind::Constant,
        }
    }
}

/// A file (`id` = its path) or a symbol (`id` = `<path>::<qualified name>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub kind: NodeKind,
    pub name: String,
    pub file: String,
    pub line_start: u32,
    pub line_end: u32,
    pub community: Option<u32>,
    /// `too_large`, `timeout`, `parse_error` or `unreadable` on a file node.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EdgeKind {
    Contains,
    Imports,
    Calls,
    Inherits,
    Uses,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
}

/// Nodes sorted by id, edges sorted and unique; `unresolved` counts references
/// that point at nothing in the repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub unresolved: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Fresh,
    Stale,
    Missing,
}

impl State {
    /// Exit code of `status` and `ensure`.
    pub fn exit_code(self) -> u8 {
        match self {
            State::Fresh => 0,
            State::Stale => 3,
            State::Missing => 4,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: State,
    pub reason: String,
    pub changed: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnsureReport {
    pub state: State,
    pub nodes: usize,
    pub edges: usize,
    pub files: usize,
    pub parsed: usize,
    pub cache_hits: usize,
    pub unresolved: u32,
    pub elapsed_ms: u64,
    pub reason: String,
}

/// The index hash of a file that could not be read.
const UNREADABLE: [u8; 32] = [0; 32];

fn entry_of(rel: &str, meta: &std::fs::Metadata, hash: [u8; 32]) -> IndexEntry {
    let (size, mtime_ns, ino) = crate::state::stat_key(meta);
    IndexEntry {
        rel: rel.to_string(),
        size,
        mtime_ns,
        ino,
        hash,
    }
}

/// A file's content hash and line count, read in chunks; `bytes` holds the
/// content only when `keep` and it is at most `MAX_SOURCE_BYTES` long.
struct Content {
    hash: Hash,
    len: u64,
    lines: u32,
    bytes: Option<Vec<u8>>,
}

fn read_content(path: &Path, keep: bool) -> std::io::Result<Content> {
    use std::io::Read;
    let mut file = crate::state::open_regular(path, false)?;
    let mut hasher = blake3::Hasher::new();
    let mut kept = keep.then(Vec::new);
    let (mut len, mut lines, mut last) = (0u64, 0u32, b'\n');
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let chunk = &buffer[..n];
        hasher.update(chunk);
        lines += chunk.iter().filter(|b| **b == b'\n').count() as u32;
        last = chunk[n - 1];
        len += n as u64;
        if let Some(bytes) = &mut kept {
            if len > lang::MAX_SOURCE_BYTES as u64 {
                kept = None;
            } else {
                bytes.extend_from_slice(chunk);
            }
        }
    }
    Ok(Content {
        hash: hasher.finalize(),
        len,
        lines: lines + u32::from(last != b'\n'),
        bytes: kept,
    })
}

fn same_stat(a: &IndexEntry, b: &IndexEntry) -> bool {
    (a.size, a.mtime_ns, a.ino) == (b.size, b.mtime_ns, b.ino)
}

/// What a freshness check found, plus the index it would record if nothing changed.
struct Inspection {
    status: Status,
    /// `Some((check start, index))` when the sources match and rewriting the
    /// index spares later checks from hashing again.
    refreshed: Option<(i128, Vec<IndexEntry>)>,
}

/// `None` when `deadline` passed before the check finished.
fn inspect(root: &Path, stored: &Stored, deadline: Option<Instant>) -> Result<Option<Inspection>> {
    let started = now_ns();
    let current = files::enumerate(root)?;
    let mut known: HashMap<&str, &IndexEntry> =
        stored.index.iter().map(|e| (e.rel.as_str(), e)).collect();
    let (mut changed, mut added) = (Vec::new(), Vec::new());
    let mut index = Vec::with_capacity(current.len());
    let mut worth_rewriting = false;
    for file in &current {
        if passed(deadline) {
            return Ok(None);
        }
        let Some(old) = known.remove(file.rel.as_str()) else {
            added.push(file.rel.clone());
            continue;
        };
        let path = root.join(&file.rel);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            changed.push(file.rel.clone());
            continue;
        };
        let entry = entry_of(&file.rel, &meta, old.hash);
        let stat_changed = !same_stat(&entry, old);
        // An unreadable file is retried every time, so it is seen once readable.
        let racy = old.mtime_ns >= stored.build_started_ns - RACY_NS || old.hash == UNREADABLE;
        if stat_changed || racy {
            let (same, read) = match read_content(&path, false) {
                Ok(content) => (content.hash == old.hash, true),
                Err(error) => (
                    old.hash == UNREADABLE
                        && !stat_changed
                        && error.kind() != std::io::ErrorKind::NotFound,
                    false,
                ),
            };
            if !same {
                changed.push(file.rel.clone());
                continue;
            }
            // A still-unreadable file is re-read on every check anyway: it is
            // no reason to rewrite the index.
            if read {
                worth_rewriting |= stat_changed || entry.mtime_ns < started - RACY_NS;
            }
        }
        index.push(entry);
    }
    let mut removed: Vec<String> = known.into_keys().map(str::to_string).collect();
    removed.sort();
    let fresh = changed.is_empty() && added.is_empty() && removed.is_empty();
    let reason = if fresh {
        "sources match the graph".to_string()
    } else {
        format!(
            "{} changed, {} added, {} removed",
            changed.len(),
            added.len(),
            removed.len()
        )
    };
    Ok(Some(Inspection {
        status: Status {
            state: if fresh { State::Fresh } else { State::Stale },
            reason,
            changed,
            added,
            removed,
        },
        refreshed: (fresh && worth_rewriting).then_some((started, index)),
    }))
}

fn passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

/// Whether `stored` still describes the sources of the worktree at `root`.
/// Files whose stat data differs, and files modified within a second of the
/// build (racy timestamps, as Git does), are hashed. When they all still match,
/// the index is rewritten with their current stat data and a new build start
/// (graph unchanged) so later checks need not hash them again; that is skipped
/// when another process holds the lock.
pub fn compare(root: &Path, stored: &Stored) -> Result<Status> {
    let inspection = inspect(root, stored, None)?.expect("no deadline");
    if let Some((started, index)) = inspection.refreshed
        && let Ok(Some(_lock)) = store::try_lock(root)
        && let Some(mut latest) = store::load(root)
        && latest.build_started_ns == stored.build_started_ns
        && latest.index == stored.index
    {
        latest.build_started_ns = started;
        latest.index = index;
        // Best effort: the graph itself is unchanged either way.
        let _ = store::save(root, &latest);
    }
    Ok(inspection.status)
}

/// Freshness of the stored graph of the worktree at `root`.
pub fn status(root: &Path) -> Result<Status> {
    status_with(root, true)
}

/// `status` that never rewrites the stored index (for hooks).
pub fn status_readonly(root: &Path) -> Result<Status> {
    status_with(root, false)
}

fn status_with(root: &Path, refresh: bool) -> Result<Status> {
    store::check_untracked(root)?;
    match store::load(root) {
        Some(stored) if !refresh => Ok(inspect(root, &stored, None)?.expect("no deadline").status),
        Some(stored) => compare(root, &stored),
        None => Ok(Status {
            state: State::Missing,
            reason: "no graph for this engine version".to_string(),
            changed: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
        }),
    }
}

enum Attempt {
    Built {
        stored: Box<Stored>,
        parsed: usize,
        cache_hits: usize,
    },
    Deadline,
    /// A file changed or vanished while it was read.
    Changed,
}

/// One file read and hashed with its stat data, and its facts.
struct Scanned {
    entry: IndexEntry,
    lines: u32,
    facts: FileFacts,
    origin: Origin,
}

enum Origin {
    Parsed,
    Cached,
    Unreadable,
}

/// `None` when the file changed or vanished while it was read. A file that
/// cannot be read is a node with error `unreadable` (not cached).
fn scan_file(root: &Path, file: &files::SourceFile, cache: &Cache) -> Result<Option<Scanned>> {
    let path = root.join(&file.rel);
    let Ok(before) = std::fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    let content = match read_content(&path, true) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Ok(Some(Scanned {
                entry: entry_of(&file.rel, &before, UNREADABLE),
                lines: 0,
                facts: FileFacts::failed(file.lang, "unreadable"),
                origin: Origin::Unreadable,
            }));
        }
    };
    let Ok(after) = std::fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    let hash = *content.hash.as_bytes();
    let entry = entry_of(&file.rel, &before, hash);
    if !same_stat(&entry, &entry_of(&file.rel, &after, hash)) || entry.size != content.len {
        return Ok(None);
    }
    let (facts, origin) = match cache.get(&content.hash, file.lang) {
        Some(facts) => (facts, Origin::Cached),
        None => {
            let facts = match &content.bytes {
                Some(bytes) => lang::extract(file.lang, bytes),
                None => FileFacts::failed(file.lang, "too_large"),
            };
            // A timeout may not repeat on a less busy machine.
            if facts.error.as_deref() != Some("timeout") {
                cache.put(&content.hash, &facts)?;
            }
            (facts, Origin::Parsed)
        }
    };
    Ok(Some(Scanned {
        entry,
        lines: content.lines,
        facts,
        origin,
    }))
}

/// First line of a Git command's output; `None` when it fails (unborn or detached HEAD).
fn git_line(root: &Path, args: &[&str]) -> Option<String> {
    let output = crate::git::run(root, args).ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// Slack factor on the last recorded post-scan time (assemble, analyze, re-stat;
/// the save is not in the record) when deciding whether those phases fit.
const FINISH_MARGIN: f64 = 1.5;

/// `budget` is the time `ensure` had at its start, `last_finish_ms` the post-scan
/// time of the stored graph. With a deadline, the post-scan phases (which cannot
/// be interrupted) run only if `FINISH_MARGIN` times the last recorded time
/// remains; with no stored graph, if half of `budget` remains.
fn build_once(
    root: &Path,
    cache: &Cache,
    deadline: Option<Instant>,
    budget: Duration,
    last_finish_ms: Option<u64>,
) -> Result<Attempt> {
    let build_started_ns = now_ns();
    let sources = files::enumerate(root)?;
    if passed(deadline) {
        return Ok(Attempt::Deadline);
    }
    let expired = AtomicBool::new(false);
    let scanned: Vec<Result<Option<Scanned>>> = sources
        .par_iter()
        .map(|file| {
            if expired.load(Ordering::Relaxed) || passed(deadline) {
                expired.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            scan_file(root, file, cache)
        })
        .collect();
    if expired.load(Ordering::Relaxed) {
        return Ok(Attempt::Deadline);
    }
    if let Some(deadline) = deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let needed = match last_finish_ms {
            Some(ms) => Duration::from_millis(ms).mul_f64(FINISH_MARGIN),
            None => budget / 2,
        };
        if remaining.is_zero() || remaining < needed {
            return Ok(Attempt::Deadline);
        }
    }
    let finishing = Instant::now();
    let mut inputs = Vec::with_capacity(sources.len());
    let mut index = Vec::with_capacity(sources.len());
    let (mut parsed, mut cache_hits) = (0, 0);
    for result in scanned {
        let Some(file) = result? else {
            return Ok(Attempt::Changed);
        };
        match file.origin {
            Origin::Parsed => parsed += 1,
            Origin::Cached => cache_hits += 1,
            Origin::Unreadable => {}
        }
        inputs.push(resolve::SourceFacts {
            rel: file.entry.rel.clone(),
            lines: file.lines,
            facts: file.facts,
        });
        index.push(file.entry);
    }
    let mut graph = resolve::assemble(&inputs);
    let analysis = analyze::analyze(&mut graph);

    // Re-stat: anything that moved since it was read may have torn the graph.
    let again = files::enumerate(root)?;
    let moved = again.len() != index.len()
        || again.iter().zip(&index).any(|(file, entry)| {
            file.rel != entry.rel
                || !std::fs::symlink_metadata(root.join(&file.rel))
                    .is_ok_and(|meta| same_stat(&entry_of(&file.rel, &meta, entry.hash), entry))
        });
    if moved {
        return Ok(Attempt::Changed);
    }
    let finish_ms = finishing.elapsed().as_millis() as u64;
    let built_at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .context("cannot format the build time")?;
    Ok(Attempt::Built {
        stored: Box::new(Stored {
            engine_version: ENGINE_VERSION,
            finish_ms,
            build_started_ns,
            built_at,
            head: git_line(root, &["rev-parse", "--verify", "-q", "HEAD"]),
            branch: git_line(root, &["symbolic-ref", "--short", "-q", "HEAD"]),
            index,
            graph,
            analysis,
        }),
        parsed,
        cache_hits,
    })
}

fn report(stored: Option<&Stored>, state: State, reason: &str, started: Instant) -> EnsureReport {
    EnsureReport {
        state,
        nodes: stored.map_or(0, |s| s.graph.nodes.len()),
        edges: stored.map_or(0, |s| s.graph.edges.len()),
        files: stored.map_or(0, |s| s.index.len()),
        parsed: 0,
        cache_hits: 0,
        unresolved: stored.map_or(0, |s| s.graph.unresolved),
        elapsed_ms: started.elapsed().as_millis() as u64,
        reason: reason.to_string(),
    }
}

/// Bring the graph of the worktree at `root` up to date: reuse it when fresh,
/// else rebuild from cached facts, parsing only content not seen before.
/// With a `deadline`, work left when it passes is abandoned (state `stale`,
/// reason `deadline`): nothing is published, parsed facts stay cached.
/// A build whose sources change under it is retried once, then fails; a failed
/// build never replaces the last good graph.
pub fn ensure(root: &Path, deadline: Option<Instant>) -> Result<EnsureReport> {
    let started = Instant::now();
    let Some(_lock) = store::lock(root, deadline)? else {
        // The deadline has passed: the graph is not decoded just to count it.
        return Ok(report(None, State::Stale, "deadline", started));
    };
    let previous = store::load(root);
    let stale = |previous: &Option<Stored>| {
        Ok(report(previous.as_ref(), State::Stale, "deadline", started))
    };
    if passed(deadline) {
        return stale(&previous);
    }
    if let Some(stored) = &previous {
        let Some(inspection) = inspect(root, stored, deadline)? else {
            return stale(&previous);
        };
        if passed(deadline) {
            return stale(&previous);
        }
        if inspection.status.state == State::Fresh {
            if let Some((build_started_ns, index)) = inspection.refreshed {
                let mut stored = stored.clone();
                stored.build_started_ns = build_started_ns;
                stored.index = index;
                // Best effort: the graph itself is unchanged either way.
                let _ = store::save_with(root, &stored, deadline.is_none());
            }
            return Ok(report(previous.as_ref(), State::Fresh, "fresh", started));
        }
    }
    let cache = Cache::open(&crate::git::common_dir(root)?)?;
    for _ in 0..2 {
        let budget = deadline.map_or(Duration::ZERO, |d| d.saturating_duration_since(started));
        match build_once(
            root,
            &cache,
            deadline,
            budget,
            previous.as_ref().map(|p| p.finish_ms),
        )? {
            Attempt::Deadline => {
                return Ok(report(previous.as_ref(), State::Stale, "deadline", started));
            }
            Attempt::Changed => continue,
            Attempt::Built {
                stored,
                parsed,
                cache_hits,
            } => {
                // Best effort: the graph does not need the registry. With a
                // deadline, a busy registry is skipped when it passes.
                let _ = match deadline {
                    Some(deadline) => crate::registry::touch_within(
                        root,
                        deadline.saturating_duration_since(Instant::now()),
                    ),
                    None => crate::registry::touch(root),
                };
                store::save_with(root, &stored, deadline.is_none())?;
                if deadline.is_none() {
                    let keep: HashSet<Hash> = stored
                        .index
                        .iter()
                        .map(|e| Hash::from_bytes(e.hash))
                        .collect();
                    // Best effort: the graph is already published.
                    let _ = cache.prune(&keep);
                }
                let mut report = report(Some(&stored), State::Fresh, "rebuilt", started);
                report.parsed = parsed;
                report.cache_hits = cache_hits;
                return Ok(report);
            }
        }
    }
    Err(SourcesChanged.into())
}

//! Session metrics: parse the harnesses' own session files, keep counts for
//! session parts in enabled repositories, and never anything else.
//!
//! A part is attributed by its working directory: an existing `cwd` through
//! Git; a removed one through the registry of enabled worktree paths (unless the
//! file recorded that `cwd` as unconsented while it existed, as for a nested
//! repository). A part counts only when its repository's mode is `graph` or
//! `memory`, and a session counts not at all when it opted out.

pub mod checks;
pub mod claude;
pub mod codex;
pub mod omp;
pub mod optout;
pub mod report;
pub mod setup;
pub mod store;
pub mod workitems;

use crate::policy::{self, Mode, SessionMode};
use crate::{config, git, harness, registry, state};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use store::{Hash, Seen, Session, Store};

/// Files larger than this are left for `enable` or a full collect when a budget is set.
pub const LARGE_FILE: u64 = 20 * 1024 * 1024;
const PROGRESS_EVERY: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCall {
    pub tool: String,
    /// The shell command, used in memory to classify checks; never stored.
    pub command: Option<String>,
    pub failed: bool,
    /// The command's output goes through a pipe, so its exit status is unknown.
    pub piped: bool,
    /// Unix seconds of the record that made the call (0 when unknown).
    pub at: i64,
}

/// The records of one session that share one working directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPart {
    pub id: String,
    pub harness: &'static str,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub branch: Option<String>,
    /// Unix seconds.
    pub started: i64,
    pub ended: i64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_cache: u64,
    pub turns: u64,
    pub tool_calls: Vec<ToolCall>,
    pub edited_exts: BTreeSet<String>,
    pub opted_out: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ParseResult {
    /// The session id to store: an identifier from the records, never a file name.
    pub id: String,
    pub parts: Vec<SessionPart>,
    pub lines_skipped: u64,
}

/// A session: its id and all its files.
pub type SessionFiles = (String, Vec<PathBuf>);

/// What collection needs from a harness's session format.
pub struct Parser {
    pub harness: &'static str,
    /// Stored per file; a change re-reads every file.
    pub version: u32,
    /// Every session under one of the harness's session roots: (id, files).
    pub discover: fn(&Path) -> Vec<SessionFiles>,
    /// The session a file belongs to: (id, all its files).
    pub session_files: fn(&Path) -> Option<SessionFiles>,
    /// Whether a file outside the session roots is in this format.
    pub recognises: fn(&Path) -> bool,
    pub parse: fn(&str, &[PathBuf]) -> Result<ParseResult>,
}

pub fn parsers() -> Vec<Parser> {
    vec![
        Parser {
            harness: claude::HARNESS,
            version: claude::PARSER_VERSION,
            discover: claude::discover,
            session_files: claude::session_files,
            recognises: claude::recognises,
            parse: claude::parse,
        },
        Parser {
            harness: codex::HARNESS,
            version: codex::PARSER_VERSION,
            discover: codex::discover,
            session_files: codex::session_files,
            recognises: codex::recognises,
            parse: codex::parse,
        },
        Parser {
            harness: omp::HARNESS,
            version: omp::PARSER_VERSION,
            discover: omp::discover,
            session_files: omp::session_files,
            recognises: omp::recognises,
            parse: omp::parse,
        },
    ]
}

/// A session id in its usual text form (a UUID, v4 or v7).
pub(crate) fn is_session_id(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// The id stored for a session whose records name none: a hash of `name` (the
/// file's name), so a file name chosen by a user is never stored.
pub(crate) fn hashed_id(name: &str) -> String {
    format!("h{}", &blake3::hash(name.as_bytes()).to_hex()[..32])
}

/// An id made by `hashed_id`.
fn is_hashed_id(text: &str) -> bool {
    text.len() == 33
        && text.starts_with('h')
        && text[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether Git accepts `branch` as a branch name. (`check-ref-format` takes
/// no `--end-of-options`; the `refs/heads/` prefix keeps the name from being
/// read as an option.)
fn valid_branch(root: &Path, branch: &str) -> bool {
    git::run(root, &["check-ref-format", &format!("refs/heads/{branch}")])
        .is_ok_and(|output| output.status.success())
}

pub(crate) use crate::clock::rfc3339_seconds as timestamp;

/// A file extension safe to store: short, alphanumeric, lower-cased.
pub(crate) fn extension(path: &str) -> Option<String> {
    let ext = Path::new(path).extension()?.to_str()?;
    (!ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

fn most_common(counts: HashMap<String, u64>) -> Option<String> {
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(name, _)| name)
}

pub(crate) fn is_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

/// Every regular file under `dir` (symlinks are not followed) with the
/// extension `jsonl` and for which `keep` holds, sorted.
pub(crate) fn jsonl_files(dir: &Path, keep: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind)
                    if kind.is_file()
                        && path.extension().is_some_and(|ext| ext == "jsonl")
                        && keep(&path) =>
                {
                    found.push(path)
                }
                _ => {}
            }
        }
    }
    found.sort();
    found
}

/// Run `each` on every non-blank line of a session file.
pub(crate) fn for_each_line(file: &Path, harness: &str, mut each: impl FnMut(&[u8])) -> Result<()> {
    let handle = state::open_regular(file, false)
        .with_context(|| format!("cannot read a {harness} session file"))?;
    for line in std::io::BufRead::split(std::io::BufReader::new(handle), b'\n') {
        let line = line.context("cannot read a session file")?;
        if !line.iter().all(u8::is_ascii_whitespace) {
            each(&line);
        }
    }
    Ok(())
}

/// Whether one of the first lines of `file` is a JSON object for which `test` holds.
pub(crate) fn first_lines_match(
    file: &Path,
    test: impl Fn(&serde_json::Map<String, serde_json::Value>) -> bool,
) -> bool {
    let Ok(handle) = state::open_regular(file, false) else {
        return false;
    };
    std::io::BufRead::split(std::io::BufReader::new(handle), b'\n')
        .take(5)
        .map_while(Result::ok)
        .any(|line| {
            serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&line)
                .is_ok_and(|object| test(&object))
        })
}

/// A list of blocks that reads a plain string or `null` as empty
/// (`message.content` is a list of blocks or a string).
pub(crate) struct Blocks<T>(pub Vec<T>);

impl<T> Default for Blocks<T> {
    fn default() -> Self {
        Blocks(Vec::new())
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Blocks<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Blocks<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string or a list of content blocks")
            }
            fn visit_str<E>(self, _: &str) -> Result<Blocks<T>, E> {
                Ok(Blocks::default())
            }
            fn visit_unit<E>(self) -> Result<Blocks<T>, E> {
                Ok(Blocks::default())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Blocks<T>, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element()? {
                    blocks.push(block);
                }
                Ok(Blocks(blocks))
            }
        }
        d.deserialize_any(Visitor(std::marker::PhantomData))
    }
}

/// A session part being built, with the votes for its model and effort.
#[derive(Default)]
pub(crate) struct Tally {
    pub part: SessionPart,
    models: HashMap<String, u64>,
    efforts: HashMap<String, u64>,
}

impl Tally {
    pub fn touch(&mut self, time: Option<i64>) {
        if let Some(time) = time {
            self.part.started = self.part.started.min(time);
            self.part.ended = self.part.ended.max(time);
        }
    }
    pub fn vote_model(&mut self, model: String) {
        *self.models.entry(model).or_default() += 1;
    }
    pub fn vote_effort(&mut self, effort: String) {
        *self.efforts.entry(effort).or_default() += 1;
    }
}

/// The parts of one session, one per working directory, in order of first use.
pub(crate) struct Tallies {
    harness: &'static str,
    list: Vec<Tally>,
    by_cwd: HashMap<String, usize>,
    /// Tool call id -> (part, call index), for failures reported later.
    calls: HashMap<String, (usize, usize)>,
    failed: HashSet<String>,
}

impl Tallies {
    pub fn new(harness: &'static str) -> Self {
        Tallies {
            harness,
            list: Vec::new(),
            by_cwd: HashMap::new(),
            calls: HashMap::new(),
            failed: HashSet::new(),
        }
    }

    /// Whether a call with this id was already added.
    pub fn has_call(&self, id: &str) -> bool {
        self.calls.contains_key(id)
    }

    /// Add a tool call to part `index`, remembered under `id` when given.
    pub fn add_call(&mut self, index: usize, call: ToolCall, id: Option<String>) {
        let calls = &mut self.list[index].part.tool_calls;
        if let Some(id) = id {
            self.calls.insert(id, (index, calls.len()));
        }
        calls.push(call);
    }

    /// The call with this id failed (its result may come before or after it).
    pub fn mark_failed(&mut self, id: String) {
        self.failed.insert(id);
    }

    /// The index of the part for `cwd`, made on first use.
    pub fn index(&mut self, cwd: &str) -> usize {
        *self.by_cwd.entry(cwd.to_string()).or_insert_with(|| {
            self.list.push(Tally {
                part: SessionPart {
                    harness: self.harness,
                    cwd: PathBuf::from(cwd),
                    started: i64::MAX,
                    ended: i64::MIN,
                    ..SessionPart::default()
                },
                ..Tally::default()
            });
            self.list.len() - 1
        })
    }

    pub fn get(&mut self, index: usize) -> &mut Tally {
        &mut self.list[index]
    }

    pub fn get_by_cwd(&mut self, cwd: &str) -> &mut Tally {
        let index = self.index(cwd);
        self.get(index)
    }

    /// The finished parts, each carrying the session `id` and opt-out.
    pub fn finish(mut self, id: &str, opted_out: bool) -> Vec<SessionPart> {
        for failed in &self.failed {
            if let Some(&(part, call)) = self.calls.get(failed) {
                self.list[part].part.tool_calls[call].failed = true;
            }
        }
        self.list
            .into_iter()
            .map(|mut tally| {
                tally.part.id = id.to_string();
                tally.part.model = most_common(tally.models);
                tally.part.effort = most_common(tally.efforts);
                tally.part.opted_out = opted_out;
                if tally.part.started > tally.part.ended {
                    (tally.part.started, tally.part.ended) = (0, 0);
                }
                tally.part
            })
            .collect()
    }
}

pub fn hash_path(path: &Path) -> Hash {
    *blake3::hash(path.as_os_str().as_encoded_bytes()).as_bytes()
}

#[derive(Default)]
pub struct CollectOpts {
    /// A hook's absolute deadline, taken at its entry: discovery, reading and
    /// the steps after it stop here (what is left waits for the next run), and
    /// files over 20 MiB are left. A run with a deadline takes no setup snapshot.
    pub deadline: Option<Instant>,
    /// Leave sessions with a file modified this recently.
    pub skip_recent: Option<Duration>,
    /// Only these files (and the other files of their sessions).
    pub paths: Option<Vec<PathBuf>>,
    /// Also re-read files that had unrecorded parts in these worktree roots.
    pub only_roots: Option<Vec<Hash>>,
    /// Called with (files done, files to read) every 500 files.
    pub progress: Option<fn(usize, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CollectReport {
    pub files_scanned: usize,
    pub sessions_recorded: usize,
    pub sessions_deleted: usize,
    pub parts_skipped_no_consent: usize,
    pub unattributed: usize,
    pub lines_skipped: u64,
    /// Detected harnesses whose sessions cannot be read.
    pub unsupported: Vec<String>,
    /// Files left for a later collect (budget or size).
    pub pending: usize,
    /// Session files that could not be read; tried again next time.
    pub unreadable: usize,
    /// Setup files that could not be read; their previous hash is kept.
    pub setup_files_skipped: usize,
    /// Opt-out marker files that could not be read (skipped).
    pub markers_unreadable: usize,
    /// `unattributed` and `lines_skipped` of each harness that had any.
    pub by_harness: BTreeMap<String, HarnessCounts>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HarnessCounts {
    pub unattributed: usize,
    pub lines_skipped: u64,
}

struct FileState {
    path: PathBuf,
    hash: Hash,
    size: u64,
    mtime_ns: i64,
    seen: Option<Seen>,
}

struct Job<'a> {
    parser: &'a Parser,
    /// The name the session's files carry (passed to the parser, never stored).
    name: String,
    files: Vec<FileState>,
    newest: i64,
}

/// Where a part belongs.
enum Target {
    /// A repository: its common directory, the worktree root, whether it
    /// consents, and whether the `cwd` exists (so Git resolved it).
    Repo {
        repo_key: PathBuf,
        root: PathBuf,
        consented: bool,
        existed: bool,
    },
    /// An existing directory outside any repository.
    Elsewhere,
    /// A removed `cwd` that was recorded, while it existed, under this root,
    /// which is not the registered worktree containing it now (a nested or
    /// submodule repository).
    Gone(Hash),
    /// Removed and not under a registered worktree, or not a clean absolute path.
    Unattributed,
}

/// Resolves part directories to repositories, caching Git answers for one collect.
struct Resolver<'a> {
    registry: &'a registry::Registry,
    roots: HashMap<PathBuf, Option<(PathBuf, PathBuf)>>,
    modes: HashMap<PathBuf, bool>,
}

/// An absolute path without `.` or `..` components (records are untrusted).
fn clean_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .as_os_str()
            .as_encoded_bytes()
            .split(|b| *b == b'/')
            .all(|part| part != b"." && part != b"..")
}

impl Resolver<'_> {
    /// Whether the clone consents; an unreadable or invalid mode is no consent.
    fn consented(&mut self, common: &Path) -> bool {
        *self.modes.entry(common.to_path_buf()).or_insert_with(|| {
            matches!(
                policy::saved_mode(common),
                Ok(Some(Mode::Graph | Mode::Memory))
            )
        })
    }

    fn attribute(&mut self, cwd: &Path, cwd_roots: &[(Hash, Hash)]) -> Target {
        if !clean_absolute(cwd) {
            return Target::Unattributed;
        }
        if cwd.is_dir() {
            let found = match self.roots.get(cwd) {
                Some(found) => found.clone(),
                None => {
                    let found = git::root(cwd)
                        .and_then(|root| Ok((git::common_dir(&root)?, root)))
                        .ok();
                    self.roots.insert(cwd.to_path_buf(), found.clone());
                    found
                }
            };
            return match found {
                Some((repo_key, root)) => Target::Repo {
                    consented: self.consented(&repo_key),
                    repo_key,
                    root,
                    existed: true,
                },
                None => Target::Elsewhere,
            };
        }
        let cwd_hash = hash_path(cwd);
        let recorded = cwd_roots
            .iter()
            .find(|(c, _)| *c == cwd_hash)
            .map(|(_, root)| *root);
        let best = self
            .registry
            .repos
            .iter()
            .flat_map(|repo| repo.worktrees.iter().map(move |w| (repo, w)))
            .filter(|(_, worktree)| cwd.starts_with(worktree))
            .max_by_key(|(_, worktree)| worktree.components().count())
            .filter(|(repo, _)| repo.common_dir.is_dir())
            .map(|(repo, worktree)| (repo.common_dir.clone(), worktree.clone()));
        match (best, recorded) {
            (Some((repo_key, root)), recorded)
                if recorded.is_none_or(|r| r == hash_path(&root)) =>
            {
                Target::Repo {
                    consented: self.consented(&repo_key),
                    repo_key,
                    root,
                    existed: false,
                }
            }
            (_, Some(root)) => Target::Gone(root),
            _ => Target::Unattributed,
        }
    }
}

fn past(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

fn stat(path: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let (size, mtime_ns, _) = state::stat_key(&meta);
    Some((size, mtime_ns as i64))
}

/// The sessions to look at: those of the given paths, or every session of
/// every harness with a parser.
fn sessions<'a>(
    parsers: &'a [Parser],
    paths: Option<&[PathBuf]>,
    deadline: Option<Instant>,
) -> Result<Vec<(&'a Parser, String, Vec<PathBuf>)>> {
    let harnesses = harness::all()?;
    let roots_of = |name: &str| -> Vec<PathBuf> {
        harnesses
            .iter()
            .filter(|h| h.name == name)
            .flat_map(|h| h.session_roots.iter())
            .filter_map(|root| root.canonicalize().ok())
            .collect()
    };
    let mut found = Vec::new();
    match paths {
        None => {
            for parser in parsers {
                for root in roots_of(parser.harness) {
                    if past(deadline) {
                        return Ok(found);
                    }
                    for (id, files) in (parser.discover)(&root) {
                        found.push((parser, id, files));
                    }
                }
            }
        }
        Some(paths) => {
            let mut taken = BTreeSet::new();
            for path in paths {
                let path = path
                    .canonicalize()
                    .with_context(|| format!("cannot find {}", path.display()))?;
                let parser = parsers
                    .iter()
                    .find(|p| roots_of(p.harness).iter().any(|r| path.starts_with(r)))
                    .or_else(|| parsers.iter().find(|p| (p.recognises)(&path)))
                    .with_context(|| {
                        format!(
                            "{} is not a session file grovekeeper can read",
                            path.display()
                        )
                    })?;
                let (id, files) = (parser.session_files)(&path).with_context(|| {
                    format!(
                        "{} is not a session file grovekeeper can read",
                        path.display()
                    )
                })?;
                if taken.insert((parser.harness, files.clone())) {
                    found.push((parser, id, files));
                }
            }
        }
    }
    Ok(found)
}

/// Metrics are session data: nothing is collected or read while the session
/// is off (the environment's `GROVEKEEPER_SESSION=off` included).
pub fn require_session_on(session: SessionMode) -> Result<()> {
    if session == SessionMode::Off || SessionMode::from_environment()? == SessionMode::Off {
        return Err(policy::Denied("grovekeeper is disabled for this session".into()).into());
    }
    Ok(())
}

/// Why a metrics operation did nothing.
pub const DISABLED: &str = "metrics are disabled ([metrics] enabled = false)";

/// `[metrics] enabled`: whether anything may be collected, recorded, refreshed
/// or reported. Every recording path asks this; reading and deleting do not.
pub fn enabled() -> Result<bool> {
    Ok(config::load()?.metrics_enabled)
}

pub fn collect(store: &mut Store, opts: CollectOpts) -> Result<CollectReport> {
    let mut report = CollectReport::default();
    if !enabled()? {
        return Ok(report);
    }
    let parsers = parsers();
    report.unsupported = harness::all()?
        .into_iter()
        .filter(|h| h.home_marker.exists() && !parsers.iter().any(|p| p.harness == h.name))
        .map(|h| h.name.to_string())
        .collect();
    let (markers, markers_unreadable) = optout::load()?;
    report.markers_unreadable = markers_unreadable;
    let registry = registry::load()?;
    if opts.deadline.is_none() {
        report.setup_files_skipped = setup::snapshot(store, &registry.repos)?.1;
    }
    let recent_ns = opts
        .skip_recent
        .map(|d| (crate::clock::now_ns() as i64).saturating_sub(d.as_nanos() as i64));

    let mut jobs = Vec::new();
    'discover: for (parser, name, paths) in
        sessions(&parsers, opts.paths.as_deref(), opts.deadline)?
    {
        let mut files = Vec::new();
        for path in paths {
            if past(opts.deadline) {
                break 'discover;
            }
            let Some((size, mtime_ns)) = stat(&path) else {
                continue;
            };
            let path = path.canonicalize().unwrap_or(path);
            let hash = hash_path(&path);
            let seen = store.seen(&hash)?;
            files.push(FileState {
                path,
                hash,
                size,
                mtime_ns,
                seen,
            });
        }
        let wanted = files.iter().any(|file| match &file.seen {
            None => true,
            Some(seen) => {
                seen.size != file.size
                    || seen.mtime_ns != file.mtime_ns
                    || seen.parser_version != parser.version
                    || opts.only_roots.as_ref().is_some_and(|roots| {
                        seen.unconsented_roots.iter().any(|r| roots.contains(r))
                    })
            }
        });
        let newest = files.iter().map(|f| f.mtime_ns).max().unwrap_or(0);
        if !wanted || recent_ns.is_some_and(|limit| newest > limit) {
            continue;
        }
        jobs.push(Job {
            parser,
            name,
            files,
            newest,
        });
    }
    jobs.sort_by_key(|job| job.newest);

    let total: usize = jobs.iter().map(|job| job.files.len()).sum();
    let mut resolver = Resolver {
        registry: &registry,
        roots: HashMap::new(),
        modes: HashMap::new(),
    };
    let mut done = 0;
    let mut next_progress = PROGRESS_EVERY;
    for (index, job) in jobs.iter().enumerate() {
        if past(opts.deadline) {
            report.pending += jobs[index..].iter().map(|j| j.files.len()).sum::<usize>();
            break;
        }
        if opts.deadline.is_some() && job.files.iter().map(|f| f.size).sum::<u64>() > LARGE_FILE {
            report.pending += job.files.len();
            continue;
        }
        let paths: Vec<PathBuf> = job.files.iter().map(|f| f.path.clone()).collect();
        let Ok(parsed) = (job.parser.parse)(&job.name, &paths) else {
            // Unreadable now (removed or replaced mid-collect): try again next time.
            report.unreadable += job.files.len();
            continue;
        };
        report.files_scanned += job.files.len();
        report.lines_skipped += parsed.lines_skipped;
        if parsed.lines_skipped > 0 {
            let counts = report.by_harness.entry(job.parser.harness.into());
            counts.or_default().lines_skipped += parsed.lines_skipped;
        }
        record(store, job, parsed, &mut resolver, &markers, &mut report)?;
        done += job.files.len();
        if let Some(progress) = opts.progress
            && done >= next_progress
        {
            progress(done, total);
            next_progress = (done / PROGRESS_EVERY + 1) * PROGRESS_EVERY;
        }
    }

    if past(opts.deadline) {
        // The steps below wait for the next run.
        return Ok(report);
    }
    store.assign_setup_snapshots()?;
    // Markers written after a session was recorded delete it now.
    let sessions = store.sessions()?;
    report.sessions_deleted += store.transaction(|store| {
        let mut deleted = 0;
        for session in &sessions {
            if markers.iter().any(|m| {
                m.matches(
                    &session.id,
                    &session.root_hashes,
                    session.started,
                    session.ended,
                )
            }) {
                deleted += store.delete_session(&session.harness, &session.id)?;
            }
        }
        Ok(deleted)
    })?;
    let mut last = serde_json::to_value(&report)?;
    last["at"] = optout::now().into();
    store.set_meta("last_collect", &last.to_string())?;
    Ok(report)
}

/// One line on stderr when opt-out markers could not be read.
pub fn warn_unreadable_markers(report: &CollectReport) {
    if report.markers_unreadable > 0 {
        eprintln!(
            "warning: {} opt-out marker file(s) could not be read and were ignored",
            report.markers_unreadable
        );
    }
}

/// Every ancestor of a clean absolute path, itself included.
fn ancestors(path: &Path) -> impl Iterator<Item = Hash> + '_ {
    path.ancestors().map(hash_path)
}

/// Merge one parsed session's parts per repository and store what may be stored.
fn record(
    store: &mut Store,
    job: &Job,
    parsed: ParseResult,
    resolver: &mut Resolver,
    markers: &[optout::Marker],
    report: &mut CollectReport,
) -> Result<()> {
    let mut old_roots = Vec::new();
    let mut old_cwd_roots: Vec<(Hash, Hash)> = Vec::new();
    for seen in job.files.iter().filter_map(|f| f.seen.as_ref()) {
        old_roots.extend_from_slice(&seen.unconsented_roots);
        old_cwd_roots.extend_from_slice(&seen.cwd_roots);
    }

    let mut merged: BTreeMap<PathBuf, (Session, u64, Vec<ToolCall>)> = BTreeMap::new();
    let mut all_roots = Vec::new();
    let mut recorded_roots = Vec::new();
    let mut unconsented_roots = Vec::new();
    let mut observed: Vec<(Hash, Hash)> = Vec::new();
    let opted_out = parsed.parts.iter().any(|p| p.opted_out);
    let span = (
        parsed.parts.iter().map(|p| p.started).min().unwrap_or(0),
        parsed.parts.iter().map(|p| p.ended).max().unwrap_or(0),
    );
    for part in &parsed.parts {
        let cwd_hash = hash_path(&part.cwd);
        match resolver.attribute(&part.cwd, &old_cwd_roots) {
            Target::Repo {
                repo_key,
                root,
                consented,
                existed,
            } => {
                let root_hash = hash_path(&root);
                all_roots.push(root_hash);
                if existed {
                    observed.push((cwd_hash, root_hash));
                }
                if !consented {
                    report.parts_skipped_no_consent += 1;
                    unconsented_roots.push(root_hash);
                    continue;
                }
                recorded_roots.push(root_hash);
                let entry = merged.entry(repo_key.clone()).or_insert_with(|| {
                    (
                        Session {
                            harness: part.harness.to_string(),
                            id: parsed.id.clone(),
                            repo_key: repo_key.to_string_lossy().into_owned(),
                            worktree: root.to_string_lossy().into_owned(),
                            started: part.started,
                            ended: part.ended,
                            before_tracking: true,
                            ..Session::default()
                        },
                        0,
                        Vec::new(),
                    )
                });
                merge(entry, part, root_hash);
            }
            Target::Elsewhere => {
                report.parts_skipped_no_consent += 1;
                all_roots.push(cwd_hash);
                unconsented_roots.push(cwd_hash);
                observed.push((cwd_hash, cwd_hash));
            }
            Target::Gone(root) => {
                report.parts_skipped_no_consent += 1;
                all_roots.push(root);
                unconsented_roots.push(root);
            }
            Target::Unattributed => {
                report.unattributed += 1;
                let counts = report.by_harness.entry(part.harness.into());
                counts.or_default().unattributed += 1;
                if clean_absolute(&part.cwd) {
                    // Enabling any worktree that contains it reads the file again.
                    all_roots.extend(ancestors(&part.cwd));
                    unconsented_roots.extend(ancestors(&part.cwd));
                }
            }
        }
    }
    let opted_out = opted_out
        || markers
            .iter()
            .any(|m| m.matches(&parsed.id, &all_roots, span.0, span.1));

    let mut roots = old_roots;
    roots.extend(unconsented_roots);
    roots.retain(|r| !recorded_roots.contains(r));
    dedup(&mut roots);
    // The latest observation of each `cwd` wins.
    let mut cwd_roots = observed;
    for pair in old_cwd_roots {
        if !cwd_roots.iter().any(|(c, _)| *c == pair.0) {
            cwd_roots.push(pair);
        }
    }

    let harness = job.parser.harness;
    let file_hashes: Vec<Hash> = job.files.iter().map(|f| f.hash).collect();
    store.transaction(|store| {
        for file in &job.files {
            store.set_seen(
                &file.hash,
                &Seen {
                    size: file.size,
                    mtime_ns: file.mtime_ns,
                    parser_version: job.parser.version,
                    unconsented_roots: roots.clone(),
                    cwd_roots: cwd_roots.clone(),
                },
            )?;
        }
        // Rows these files produced under an id the parser no longer gives them
        // go first, so an opt-out also removes them.
        store.delete_other_ids(harness, &parsed.id, &file_hashes)?;
        if opted_out {
            report.sessions_deleted += store.delete_session(harness, &parsed.id)?;
            return Ok(());
        }
        for (session, _, calls) in merged.values_mut() {
            // Across parts, calls are read in the order they were made.
            calls.sort_by_key(|call| call.at);
            session.tool_errors_corrected = u64::from(checks::count_corrected(calls));
            session.checks = checks::runs(calls);
            store.upsert_session(session, &file_hashes)?;
            report.sessions_recorded += 1;
        }
        Ok(())
    })
}

fn dedup(list: &mut Vec<Hash>) {
    let mut seen = BTreeSet::new();
    list.retain(|item| seen.insert(*item));
}

/// Add a part to its repository's session; the part with most turns names the
/// model and effort, the latest part the branch.
fn merge(
    (session, best_turns, calls): &mut (Session, u64, Vec<ToolCall>),
    part: &SessionPart,
    root_hash: Hash,
) {
    session.started = session.started.min(part.started);
    session.ended = session.ended.max(part.ended);
    session.tokens_in += part.tokens_in;
    session.tokens_out += part.tokens_out;
    session.tokens_cache += part.tokens_cache;
    session.turns += part.turns;
    session.tool_calls += part.tool_calls.len() as u64;
    session.tool_errors += part.tool_calls.iter().filter(|c| c.failed).count() as u64;
    calls.extend(part.tool_calls.iter().cloned());
    if part.turns >= *best_turns && part.model.is_some() {
        *best_turns = part.turns;
        session.model = part.model.clone();
        session.effort = part.effort.clone();
    }
    if part.branch.is_some() {
        session.branch = part.branch.clone();
    }
    let mut exts: BTreeSet<String> = session.edited_exts.drain(..).collect();
    exts.extend(part.edited_exts.iter().cloned());
    session.edited_exts = exts.into_iter().collect();
    if !session.root_hashes.contains(&root_hash) {
        session.root_hashes.push(root_hash);
    }
}

/// The repository key for a user-given path: its common Git directory when the
/// path is in a repository, else a recorded worktree or repository path equal to it.
fn repo_key_for(store: &Store, path: &Path) -> Result<Option<String>> {
    if let Ok(root) = git::root(path) {
        return Ok(Some(git::common_dir(&root)?.to_string_lossy().into_owned()));
    }
    let absolute = std::path::absolute(path)?;
    let wanted = absolute.to_string_lossy();
    Ok(store
        .worktrees()?
        .into_iter()
        .find(|(key, worktree)| *key == wanted || *worktree == wanted)
        .map(|(key, _)| key))
}

/// Record an event for a branch or session of an enabled repository (consent
/// as for graph work, never a one-operation permission).
pub fn record_event(
    store: &mut Store,
    kind: &str,
    path: &Path,
    branch: Option<String>,
    session: Option<String>,
    payload: &serde_json::Value,
    mode: SessionMode,
) -> Result<serde_json::Value> {
    if !enabled()? {
        return Ok(serde_json::json!({
            "recorded": null,
            "reason": format!("{DISABLED}; nothing was recorded"),
        }));
    }
    let policy = policy::require_graph(path, mode, false)?;
    let repo = crate::memory::Repo::of(&policy.worktree_root)?;
    let branch = match (&branch, &session) {
        (Some(branch), _) => Some(branch.clone()),
        (None, Some(_)) => None,
        (None, None) => Some(
            repo.branch
                .clone()
                .ok_or_else(|| anyhow::anyhow!("detached HEAD: give a branch or a session"))?,
        ),
    };
    if let Some(session) = &session
        && !is_session_id(session)
        && !is_hashed_id(session)
    {
        bail!("session must be a session id (a UUID, or h and 32 hex digits)");
    }
    if let Some(branch) = &branch
        && (branch.len() > 255 || !valid_branch(&policy.worktree_root, branch))
    {
        bail!("branch must be a valid Git branch name of at most 255 bytes");
    }
    store.record_event(
        kind,
        &repo.common_git_dir,
        branch.as_deref(),
        session.as_deref(),
        payload,
    )?;
    Ok(serde_json::json!({ "recorded": kind, "branch": branch, "session": session }))
}

/// Delete what was recorded for one repository, or for all. Returns the session rows deleted.
pub fn forget(store: &mut Store, repo: Option<&Path>) -> Result<usize> {
    let keys = match repo {
        Some(path) => match repo_key_for(store, path)? {
            Some(key) => vec![key],
            None => bail!("nothing is recorded for {}", path.display()),
        },
        None => store.repo_keys()?,
    };
    store.transaction(|store| {
        let mut deleted = 0;
        for key in &keys {
            deleted += store.delete_repo(key)?;
        }
        Ok(deleted)
    })
}

/// Sessions listed by `summary` unless asked for another number.
pub const SUMMARY_LIMIT: usize = 50;
/// The most sessions `summary` lists; totals and medians cover all of them.
pub const SUMMARY_MAX_LIMIT: usize = 200;

pub struct SummaryFilter {
    pub repo: Option<PathBuf>,
    pub harness: Option<String>,
    /// Unix seconds; sessions that started earlier are left out.
    pub since: Option<i64>,
    /// How many of the newest sessions to list (clamped to 1..=`SUMMARY_MAX_LIMIT`).
    pub limit: usize,
}

impl Default for SummaryFilter {
    fn default() -> Self {
        SummaryFilter {
            repo: None,
            harness: None,
            since: None,
            limit: SUMMARY_LIMIT,
        }
    }
}

/// Parse `YYYY-MM-DD` as midnight UTC in Unix seconds.
pub fn parse_date(text: &str) -> Result<i64> {
    let date = crate::memory::note::parse_date(text)
        .with_context(|| format!("{text}: expected a date like 2026-12-31"))?;
    Ok(date.midnight().assume_utc().unix_timestamp())
}

fn median(mut values: Vec<u64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid] as f64
    } else {
        (values[mid - 1] + values[mid]) as f64 / 2.0
    }
}

pub fn summary(store: &Store, filter: &SummaryFilter) -> Result<serde_json::Value> {
    let repo_key = match &filter.repo {
        Some(path) => Some(
            repo_key_for(store, path)?
                .with_context(|| format!("nothing is recorded for {}", path.display()))?,
        ),
        None => None,
    };
    let sessions: Vec<Session> = store
        .sessions()?
        .into_iter()
        .filter(|s| repo_key.as_ref().is_none_or(|key| s.repo_key == *key))
        .filter(|s| filter.harness.as_ref().is_none_or(|h| s.harness == *h))
        .filter(|s| filter.since.is_none_or(|since| s.started >= since))
        .collect();
    let mut by_harness: BTreeMap<&str, Vec<&Session>> = BTreeMap::new();
    for session in &sessions {
        by_harness
            .entry(&session.harness)
            .or_default()
            .push(session);
    }
    type Metric = fn(&Session) -> u64;
    let metrics: [(&str, Metric); 8] = [
        ("tokens_in", |s| s.tokens_in),
        ("tokens_out", |s| s.tokens_out),
        ("tokens_cache", |s| s.tokens_cache),
        ("tokens", |s| s.tokens_in + s.tokens_out + s.tokens_cache),
        ("turns", |s| s.turns),
        ("tool_calls", |s| s.tool_calls),
        ("tool_errors", |s| s.tool_errors),
        ("tool_errors_corrected", |s| s.tool_errors_corrected),
    ];
    let mut harnesses = serde_json::Map::new();
    for (name, list) in by_harness {
        let mut totals = serde_json::Map::new();
        let mut medians = serde_json::Map::new();
        for (metric, get) in metrics {
            totals.insert(
                metric.into(),
                list.iter().map(|s| get(s)).sum::<u64>().into(),
            );
            medians.insert(
                metric.into(),
                median(list.iter().map(|s| get(s)).collect()).into(),
            );
        }
        // Sessions with at least one check run whose result is known.
        let outcomes: Vec<bool> = list
            .iter()
            .filter_map(|s| checks::first_try_pass(&s.checks))
            .collect();
        let passed = outcomes.iter().filter(|p| **p).count();
        let first_try = serde_json::json!({
            "sessions": outcomes.len(),
            "passed": passed,
            "rate": (!outcomes.is_empty()).then(|| passed as f64 / outcomes.len() as f64),
        });
        harnesses.insert(
            name.into(),
            serde_json::json!({
                "sessions": list.len(),
                "totals": totals,
                "medians": medians,
                "first_try_pass": first_try,
            }),
        );
    }
    let last_collect = match store.meta("last_collect")? {
        Some(text) => serde_json::from_str(&text).unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    };
    let limit = filter.limit.clamp(1, SUMMARY_MAX_LIMIT);
    // Newest first; the store returns them oldest first.
    let list: Vec<&Session> = sessions.iter().rev().take(limit).collect();
    Ok(serde_json::json!({
        "sessions": sessions.len(),
        "harnesses": harnesses,
        "last_collect": last_collect,
        "list_total": sessions.len(),
        "list_truncated": sessions.len() > list.len(),
        "list": list,
    }))
}

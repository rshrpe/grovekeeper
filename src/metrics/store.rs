//! The metrics database: `<state>/metrics/metrics.sqlite` (`0600` in a `0700`
//! directory). It holds counts, fixed tags, identifiers, branch names, file
//! extensions and the paths of enabled repositories only. Session files are
//! known by a hash of their path; locations that were not recorded only as hashes.

use super::checks::CheckRun;
use crate::state;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The schema this binary writes. Migrations only move forward; a newer
/// database is refused rather than modified.
pub const SCHEMA_VERSION: i32 = 1;

pub type Hash = [u8; 32];

/// One session's parts in one repository, merged.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Session {
    pub harness: String,
    pub id: String,
    /// The repository's common Git directory.
    pub repo_key: String,
    pub worktree: String,
    pub branch: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Unix seconds.
    pub started: i64,
    pub ended: i64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_cache: u64,
    pub turns: u64,
    pub tool_calls: u64,
    pub tool_errors: u64,
    pub tool_errors_corrected: u64,
    /// The recognised check runs, in order (program labels and results only).
    pub checks: Vec<CheckRun>,
    pub edited_exts: Vec<String>,
    /// Hashes of the worktree roots the parts were attributed to.
    #[serde(skip)]
    pub root_hashes: Vec<Hash>,
    pub setup_snapshot: Option<i64>,
    pub before_tracking: bool,
}

/// What is remembered about a session file between collects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub size: u64,
    pub mtime_ns: i64,
    pub parser_version: u32,
    /// Roots of parts that were not recorded (for a part that could not be
    /// attributed: every ancestor of its `cwd`), so enabling one re-reads the file.
    pub unconsented_roots: Vec<Hash>,
    /// `(cwd, root)` for each `cwd` seen while it existed: the worktree root Git
    /// gave for it, or the `cwd` itself outside any repository. A removed `cwd`
    /// is attributed through the registry only to the root recorded here.
    pub cwd_roots: Vec<(Hash, Hash)>,
}

/// A snapshot's id and its sorted `(path, hash)` rows.
type SetupSnapshot = (i64, Vec<(String, Hash)>);

pub struct Store {
    conn: Connection,
}

const DIR: &str = "metrics";
const FILE: &str = "metrics.sqlite";

pub fn path() -> Result<PathBuf> {
    Ok(state::private_dir(state::state_dir()?.join(DIR))?.join(FILE))
}

/// Whether the database exists; creates nothing.
pub fn exists() -> bool {
    state::state_path().is_ok_and(|state| state.join(DIR).join(FILE).exists())
}

fn join_hashes(hashes: &[Hash]) -> Vec<u8> {
    hashes.concat()
}

fn split_hashes(bytes: &[u8]) -> Vec<Hash> {
    bytes
        .chunks_exact(32)
        .map(|chunk| chunk.try_into().expect("32-byte chunk"))
        .collect()
}

fn join_pairs(pairs: &[(Hash, Hash)]) -> Vec<u8> {
    pairs
        .iter()
        .flat_map(|(a, b)| a.iter().chain(b))
        .copied()
        .collect()
}

fn split_pairs(bytes: &[u8]) -> Vec<(Hash, Hash)> {
    bytes
        .chunks_exact(64)
        .map(|chunk| {
            let (a, b) = chunk.split_at(32);
            (
                a.try_into().expect("32 bytes"),
                b.try_into().expect("32 bytes"),
            )
        })
        .collect()
}

const SCHEMA: &str = "
    CREATE TABLE sessions (
        harness TEXT NOT NULL,
        id TEXT NOT NULL,
        repo_key TEXT NOT NULL,
        worktree TEXT NOT NULL,
        branch TEXT,
        model TEXT,
        effort TEXT,
        started INTEGER NOT NULL,
        ended INTEGER NOT NULL,
        tokens_in INTEGER NOT NULL,
        tokens_out INTEGER NOT NULL,
        tokens_cache INTEGER NOT NULL,
        turns INTEGER NOT NULL,
        tool_calls INTEGER NOT NULL,
        tool_errors INTEGER NOT NULL,
        tool_errors_corrected INTEGER NOT NULL,
        checks TEXT NOT NULL,
        edited_exts TEXT NOT NULL,
        root_hashes BLOB NOT NULL,
        setup_snapshot INTEGER,
        before_tracking INTEGER NOT NULL,
        PRIMARY KEY (harness, id, repo_key)
    );
    CREATE TABLE session_files (
        harness TEXT NOT NULL,
        id TEXT NOT NULL,
        repo_key TEXT NOT NULL,
        path_hash BLOB NOT NULL,
        PRIMARY KEY (harness, id, repo_key, path_hash)
    );
    CREATE INDEX session_files_by_path ON session_files (path_hash);
    CREATE TABLE files (
        path_hash BLOB PRIMARY KEY,
        size INTEGER NOT NULL,
        mtime_ns INTEGER NOT NULL,
        parser_version INTEGER NOT NULL,
        unconsented_roots BLOB NOT NULL,
        cwd_roots BLOB NOT NULL
    );
    CREATE TABLE setup_snapshots (id INTEGER PRIMARY KEY, taken INTEGER NOT NULL);
    CREATE TABLE setup_files (
        snapshot_id INTEGER NOT NULL REFERENCES setup_snapshots (id),
        path TEXT NOT NULL,
        hash BLOB NOT NULL,
        repo_key TEXT,
        PRIMARY KEY (snapshot_id, path)
    );
    CREATE INDEX setup_files_by_repo ON setup_files (repo_key);
    CREATE TABLE work_items (
        repo_key TEXT NOT NULL,
        branch TEXT NOT NULL,
        state TEXT NOT NULL,
        merge_commit TEXT,
        reverted INTEGER NOT NULL,
        pr_number INTEGER,
        handoff INTEGER,
        merged_at INTEGER,
        checks_latest TEXT,
        review_findings INTEGER,
        rework_commits INTEGER,
        rework_sessions INTEGER,
        refreshed INTEGER NOT NULL,
        PRIMARY KEY (repo_key, branch)
    );
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        kind TEXT NOT NULL,
        repo_key TEXT NOT NULL,
        branch TEXT,
        session_id TEXT,
        payload TEXT NOT NULL
    );
    CREATE INDEX events_by_repo ON events (repo_key, kind);
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);";

/// A branch with sessions: what Git and, when available, GitHub say about it.
/// The pull request fields are `None` without PR data.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct WorkItem {
    pub repo_key: String,
    pub branch: String,
    /// `merged`, `open` or `gone`.
    pub state: String,
    pub merge_commit: Option<String>,
    pub reverted: bool,
    pub pr_number: Option<u64>,
    /// Unix seconds: when the pull request was created.
    pub handoff: Option<i64>,
    pub merged_at: Option<i64>,
    /// The pull request's check rollup now, not at hand-off.
    pub checks_latest: Option<String>,
    pub review_findings: Option<u64>,
    pub rework_commits: Option<u64>,
    pub rework_sessions: Option<u64>,
    pub refreshed: i64,
}

/// A recorded event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: i64,
    pub kind: String,
    pub branch: Option<String>,
    pub session_id: Option<String>,
    pub payload: serde_json::Value,
}

fn version(conn: &Connection) -> Result<i32> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        bail!(
            "the metrics database has version {version}, newer than this grovekeeper knows \
             ({SCHEMA_VERSION}); upgrade grovekeeper"
        );
    }
    Ok(version)
}

fn add_unique(list: &mut Vec<Hash>, items: impl IntoIterator<Item = Hash>) {
    for item in items {
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

/// Whether `error` is SQLite reporting a database another process holds.
pub fn is_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(failure, _))
                if matches!(
                    failure.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
        )
    })
}

/// An existing database's schema version and the last collect's report (JSON).
pub type Found = (i32, Option<String>);

/// For `doctor`, without creating or migrating anything: the database path, and
/// what it holds when it exists.
pub fn inspect() -> Result<(PathBuf, Option<Found>)> {
    let path = state::state_path()?.join("metrics").join("metrics.sqlite");
    if !path.is_file() {
        return Ok((path, None));
    }
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("cannot open the metrics database {}", path.display()))?;
    // A collect holding the write lock is waited for briefly; then `is_busy`.
    conn.busy_timeout(Duration::from_millis(250))?;
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let last = if version >= 1 {
        conn.query_row(
            "SELECT value FROM meta WHERE key = 'last_collect'",
            [],
            |row| row.get(0),
        )
        .optional()?
    } else {
        None
    };
    Ok((path, Some((version, last))))
}

impl Store {
    pub fn open() -> Result<Store> {
        Store::open_at(&path()?)
    }

    /// For hooks: waits at most `busy` for another process; a busy database is
    /// an error `is_busy` recognises.
    pub fn open_within(busy: Duration) -> Result<Store> {
        Store::open_with(&path()?, busy)
    }

    pub fn open_at(path: &Path) -> Result<Store> {
        Store::open_with(path, Duration::from_secs(5))
    }

    fn open_with(path: &Path, busy: Duration) -> Result<Store> {
        // Create the file `0600` (no symlink followed) before SQLite opens it;
        // SQLite gives its journal the database file's permissions.
        drop(
            state::open_regular(path, true)
                .with_context(|| format!("cannot open {}", path.display()))?,
        );
        let conn = Connection::open(path)
            .with_context(|| format!("cannot open the metrics database {}", path.display()))?;
        conn.busy_timeout(busy)?;
        // Deleted rows (opt-outs, forget) are overwritten, not left in free pages.
        conn.pragma_update(None, "secure_delete", "ON")?;
        let mut store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        if version(&self.conn)? == SCHEMA_VERSION {
            return Ok(());
        }
        self.transaction(|store| {
            // Read again under the write lock: another process may have migrated.
            let version = version(&store.conn)?;
            // Later schema versions add their forward-only steps here.
            if version < 1 {
                store.conn.execute_batch(SCHEMA)?;
            }
            store
                .conn
                .pragma_update(None, "user_version", SCHEMA_VERSION)?;
            Ok(())
        })
    }

    /// Run `work` in one write transaction.
    pub fn transaction<T>(&mut self, work: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match work(self) {
            Ok(value) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Insert or replace the row keyed `(harness, id, repo_key)` and the hashes
    /// of the files it came from.
    pub fn upsert_session(&self, session: &Session, files: &[Hash]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO sessions VALUES
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
            params![
                session.harness,
                session.id,
                session.repo_key,
                session.worktree,
                session.branch,
                session.model,
                session.effort,
                session.started,
                session.ended,
                session.tokens_in as i64,
                session.tokens_out as i64,
                session.tokens_cache as i64,
                session.turns as i64,
                session.tool_calls as i64,
                session.tool_errors as i64,
                session.tool_errors_corrected as i64,
                serde_json::to_string(&session.checks)?,
                session.edited_exts.join(","),
                join_hashes(&session.root_hashes),
                session.setup_snapshot,
                session.before_tracking,
            ],
        )?;
        self.conn.execute(
            "DELETE FROM session_files WHERE harness = ?1 AND id = ?2 AND repo_key = ?3",
            params![session.harness, session.id, session.repo_key],
        )?;
        for file in files {
            self.conn.execute(
                "INSERT OR IGNORE INTO session_files VALUES (?1, ?2, ?3, ?4)",
                params![session.harness, session.id, session.repo_key, &file[..]],
            )?;
        }
        Ok(())
    }

    pub fn sessions(&self) -> Result<Vec<Session>> {
        let mut statement = self.conn.prepare(
            "SELECT harness, id, repo_key, worktree, branch, model, effort, started, ended,
                    tokens_in, tokens_out, tokens_cache, turns, tool_calls, tool_errors,
                    tool_errors_corrected, checks, edited_exts, root_hashes, setup_snapshot,
                    before_tracking
             FROM sessions ORDER BY started, harness, id, repo_key",
        )?;
        let rows = statement.query_map([], |row| {
            let checks: String = row.get(16)?;
            let exts: String = row.get(17)?;
            let roots: Vec<u8> = row.get(18)?;
            Ok(Session {
                harness: row.get(0)?,
                id: row.get(1)?,
                repo_key: row.get(2)?,
                worktree: row.get(3)?,
                branch: row.get(4)?,
                model: row.get(5)?,
                effort: row.get(6)?,
                started: row.get(7)?,
                ended: row.get(8)?,
                tokens_in: row.get::<_, i64>(9)? as u64,
                tokens_out: row.get::<_, i64>(10)? as u64,
                tokens_cache: row.get::<_, i64>(11)? as u64,
                turns: row.get::<_, i64>(12)? as u64,
                tool_calls: row.get::<_, i64>(13)? as u64,
                tool_errors: row.get::<_, i64>(14)? as u64,
                tool_errors_corrected: row.get::<_, i64>(15)? as u64,
                checks: serde_json::from_str(&checks).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        16,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
                edited_exts: exts
                    .split(',')
                    .filter(|e| !e.is_empty())
                    .map(str::to_string)
                    .collect(),
                root_hashes: split_hashes(&roots),
                setup_snapshot: row.get(19)?,
                before_tracking: row.get(20)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Delete the rows matching `filter` (an SQL condition on `sessions`) and
    /// move their root hashes into their files' `unconsented_roots`, so a later
    /// enable of that repository imports them again.
    fn delete_where(&self, filter: &str, values: &[&dyn rusqlite::ToSql]) -> Result<usize> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT s.root_hashes, f.path_hash FROM sessions s
             JOIN session_files f USING (harness, id, repo_key) WHERE {filter}"
        ))?;
        let pairs = statement
            .query_map(values, |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (roots, file) in pairs {
            let Ok(file) = Hash::try_from(file.as_slice()) else {
                continue;
            };
            if let Some(mut seen) = self.seen(&file)? {
                add_unique(&mut seen.unconsented_roots, split_hashes(&roots));
                self.set_seen(&file, &seen)?;
            }
        }
        self.conn.execute(
            &format!(
                "DELETE FROM session_files WHERE (harness, id, repo_key) IN
                 (SELECT harness, id, repo_key FROM sessions s WHERE {filter})"
            ),
            values,
        )?;
        Ok(self
            .conn
            .execute(&format!("DELETE FROM sessions AS s WHERE {filter}"), values)?)
    }

    /// Delete every row of a session (all repositories). Returns the rows deleted.
    pub fn delete_session(&self, harness: &str, id: &str) -> Result<usize> {
        self.conn
            .execute("DELETE FROM events WHERE session_id = ?1", [id])?;
        self.delete_where("s.harness = ?1 AND s.id = ?2", &[&harness, &id])
    }

    /// Delete everything recorded for one repository: its sessions and its rows
    /// in setup snapshots (harness-level setup files stay), its
    /// work items and its events.
    pub fn delete_repo(&self, repo_key: &str) -> Result<usize> {
        for table in ["setup_files", "work_items", "events"] {
            self.conn.execute(
                &format!("DELETE FROM {table} WHERE repo_key = ?1"),
                [repo_key],
            )?;
        }
        self.delete_where("s.repo_key = ?1", &[&repo_key])
    }

    /// The repositories with recorded sessions or setup rows.
    pub fn repo_keys(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT repo_key FROM sessions UNION
                 SELECT repo_key FROM setup_files WHERE repo_key IS NOT NULL UNION
                 SELECT repo_key FROM work_items UNION
                 SELECT repo_key FROM events
                 ORDER BY repo_key",
        )?;
        let keys = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// The recorded `(repo_key, worktree)` pairs.
    pub fn worktrees(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT DISTINCT repo_key, worktree FROM sessions")?;
        let pairs = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(pairs)
    }

    pub fn seen(&self, path_hash: &Hash) -> Result<Option<Seen>> {
        Ok(self
            .conn
            .query_row(
                "SELECT size, mtime_ns, parser_version, unconsented_roots, cwd_roots
                 FROM files WHERE path_hash = ?1",
                [&path_hash[..]],
                |row| {
                    Ok(Seen {
                        size: row.get::<_, i64>(0)? as u64,
                        mtime_ns: row.get(1)?,
                        parser_version: row.get(2)?,
                        unconsented_roots: split_hashes(&row.get::<_, Vec<u8>>(3)?),
                        cwd_roots: split_pairs(&row.get::<_, Vec<u8>>(4)?),
                    })
                },
            )
            .optional()?)
    }

    pub fn set_seen(&self, path_hash: &Hash, seen: &Seen) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                &path_hash[..],
                seen.size as i64,
                seen.mtime_ns,
                seen.parser_version,
                join_hashes(&seen.unconsented_roots),
                join_pairs(&seen.cwd_roots),
            ],
        )?;
        Ok(())
    }

    /// Delete the rows of this harness's sessions that came from `files` under
    /// another id (an id the parser no longer gives them).
    pub fn delete_other_ids(&self, harness: &str, id: &str, files: &[Hash]) -> Result<()> {
        for file in files {
            let keys: Vec<(String, String)> = self
                .conn
                .prepare(
                    "SELECT DISTINCT id, repo_key FROM session_files
                     WHERE harness = ?1 AND path_hash = ?2 AND id != ?3",
                )?
                .query_map(params![harness, &file[..], id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for (other, repo_key) in keys {
                for table in ["sessions", "session_files"] {
                    self.conn.execute(
                        &format!(
                            "DELETE FROM {table} WHERE harness = ?1 AND id = ?2 AND repo_key = ?3"
                        ),
                        params![harness, other, repo_key],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Replace the repository's work items.
    pub fn replace_work_items(&self, repo_key: &str, items: &[WorkItem]) -> Result<()> {
        self.conn
            .execute("DELETE FROM work_items WHERE repo_key = ?1", [repo_key])?;
        for item in items {
            self.conn.execute(
                "INSERT INTO work_items VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    item.repo_key,
                    item.branch,
                    item.state,
                    item.merge_commit,
                    item.reverted,
                    item.pr_number.map(|n| n as i64),
                    item.handoff,
                    item.merged_at,
                    item.checks_latest,
                    item.review_findings.map(|n| n as i64),
                    item.rework_commits.map(|n| n as i64),
                    item.rework_sessions.map(|n| n as i64),
                    item.refreshed,
                ],
            )?;
        }
        Ok(())
    }

    pub fn work_items(&self) -> Result<Vec<WorkItem>> {
        let mut statement = self.conn.prepare(
            "SELECT repo_key, branch, state, merge_commit, reverted, pr_number, handoff,
                    merged_at, checks_latest, review_findings, rework_commits, rework_sessions,
                    refreshed
             FROM work_items ORDER BY repo_key, branch",
        )?;
        let count = |row: &rusqlite::Row, i| -> rusqlite::Result<Option<u64>> {
            Ok(row.get::<_, Option<i64>>(i)?.map(|n| n as u64))
        };
        let rows = statement.query_map([], |row| {
            Ok(WorkItem {
                repo_key: row.get(0)?,
                branch: row.get(1)?,
                state: row.get(2)?,
                merge_commit: row.get(3)?,
                reverted: row.get(4)?,
                pr_number: count(row, 5)?,
                handoff: row.get(6)?,
                merged_at: row.get(7)?,
                checks_latest: row.get(8)?,
                review_findings: count(row, 9)?,
                rework_commits: count(row, 10)?,
                rework_sessions: count(row, 11)?,
                refreshed: row.get(12)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Store an event whose payload the caller has validated.
    pub fn insert_event(
        &self,
        at: i64,
        kind: &str,
        repo_key: &str,
        branch: Option<&str>,
        session_id: Option<&str>,
        payload: &serde_json::Value,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO events (at, kind, repo_key, branch, session_id, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![at, kind, repo_key, branch, session_id, payload.to_string()],
        )?;
        Ok(())
    }

    /// The repository's events of `kind`, oldest first.
    pub fn events(&self, repo_key: &str, kind: &str) -> Result<Vec<Event>> {
        let mut statement = self.conn.prepare(
            "SELECT id, kind, branch, session_id, payload FROM events
             WHERE repo_key = ?1 AND kind = ?2 ORDER BY id",
        )?;
        let rows = statement
            .query_map(params![repo_key, kind], |row| {
                let payload: String = row.get(4)?;
                Ok(Event {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    branch: row.get(2)?,
                    session_id: row.get(3)?,
                    payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    /// The latest snapshot's `(path, hash)` rows, sorted, and its id.
    pub fn latest_setup(&self) -> Result<Option<SetupSnapshot>> {
        let Some(id) = self
            .conn
            .query_row(
                "SELECT id FROM setup_snapshots ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let mut statement = self
            .conn
            .prepare("SELECT path, hash FROM setup_files WHERE snapshot_id = ?1 ORDER BY path")?;
        let rows = statement
            .query_map([id], |row| {
                let hash: Vec<u8> = row.get(1)?;
                Ok((row.get(0)?, hash))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let files = rows
            .into_iter()
            .map(|(path, hash)| {
                let hash = Hash::try_from(hash.as_slice()).map_err(|_| {
                    anyhow::anyhow!("the metrics database holds a malformed setup hash")
                })?;
                Ok((path, hash))
            })
            .collect::<Result<_>>()?;
        Ok(Some((id, files)))
    }

    /// Record `files` (`path`, `hash`, owning repository) as a new snapshot taken
    /// at `taken`, unless the latest snapshot holds exactly these. Returns the
    /// snapshot's id.
    pub fn add_setup_snapshot(
        &self,
        taken: i64,
        files: &[(String, Hash, Option<String>)],
    ) -> Result<i64> {
        let mut key: Vec<(String, Hash)> = files.iter().map(|(p, h, _)| (p.clone(), *h)).collect();
        key.sort();
        if let Some((id, latest)) = self.latest_setup()?
            && latest == key
        {
            return Ok(id);
        }
        self.conn
            .execute("INSERT INTO setup_snapshots (taken) VALUES (?1)", [taken])?;
        let id = self.conn.last_insert_rowid();
        for (path, hash, repo_key) in files {
            self.conn.execute(
                "INSERT OR REPLACE INTO setup_files VALUES (?1, ?2, ?3, ?4)",
                params![id, path, &hash[..], repo_key],
            )?;
        }
        Ok(id)
    }

    /// Point every session at the latest snapshot taken at or before its start;
    /// a session with none is `before_tracking`.
    pub fn assign_setup_snapshots(&self) -> Result<()> {
        self.conn.execute_batch(
            "UPDATE sessions SET
                 setup_snapshot = (SELECT id FROM setup_snapshots
                                   WHERE taken <= sessions.started ORDER BY id DESC LIMIT 1),
                 before_tracking = NOT EXISTS
                                   (SELECT 1 FROM setup_snapshots WHERE taken <= sessions.started)",
        )?;
        Ok(())
    }
}

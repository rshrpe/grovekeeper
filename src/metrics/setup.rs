//! Setup snapshots: hashes of the instruction and skill files that shape a
//! session, so sessions can be compared across setup versions. Only paths and
//! hashes are kept; these are setup files, not session data.

use super::store::{Hash, Store};
use crate::{config, harness, registry};
use anyhow::Result;
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Setup files are small text; anything bigger is not hashed.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

enum Read {
    Hash(Hash),
    /// Not there: the file was removed.
    Missing,
    /// There but unreadable or too large.
    Skipped,
}

fn hash_file(path: &Path) -> Read {
    // Follows symlinks: skills are often linked into a harness's directory.
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(_) => return Read::Skipped,
    };
    let Ok(meta) = file.metadata() else {
        return Read::Skipped;
    };
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Read::Skipped;
    }
    let mut bytes = Vec::new();
    match file.take(MAX_BYTES).read_to_end(&mut bytes) {
        Ok(_) => Read::Hash(*blake3::hash(&bytes).as_bytes()),
        Err(_) => Read::Skipped,
    }
}

/// The setup files of the installed harnesses, the configured extra paths and
/// the enabled repositories' root instruction files, with their hashes.
type SetupFile = (String, Hash, Option<String>);

fn files(
    repos: &[registry::Repo],
    previous: &HashMap<String, Hash>,
) -> Result<(Vec<SetupFile>, usize)> {
    let mut paths: Vec<(PathBuf, Option<String>)> = Vec::new();
    for harness in harness::all()?.iter().filter(|h| h.home_marker.exists()) {
        paths.push((harness.rules_file.clone(), None));
        for dir in &harness.skill_dirs {
            let mut skills: Vec<PathBuf> = std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path().join("SKILL.md"))
                .collect();
            skills.sort();
            paths.extend(skills.into_iter().map(|p| (p, None)));
        }
    }
    paths.extend(
        config::load()?
            .extra_setup_paths
            .into_iter()
            .map(|p| (p, None)),
    );
    for repo in repos {
        let key = repo.common_dir.to_string_lossy().into_owned();
        for worktree in &repo.worktrees {
            for name in ["CLAUDE.md", "AGENTS.md"] {
                paths.push((worktree.join(name), Some(key.clone())));
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    let mut skipped = 0;
    for (path, key) in paths {
        let text = path.to_string_lossy().into_owned();
        if !seen.insert(text.clone()) {
            continue;
        }
        match hash_file(&path) {
            Read::Hash(hash) => files.push((text, hash, key)),
            Read::Missing => {}
            Read::Skipped => {
                skipped += 1;
                // Keep what the last snapshot knew, so a transient failure is no change.
                if let Some(hash) = previous.get(&text) {
                    files.push((text, *hash, key));
                }
            }
        }
    }
    Ok((files, skipped))
}

/// Record the current setup as a new snapshot if any hash changed since the
/// latest one. Returns the latest snapshot's id and the number of setup files
/// that could not be read (they keep their previous hash).
pub fn snapshot(store: &mut Store, repos: &[registry::Repo]) -> Result<(i64, usize)> {
    let previous: HashMap<String, Hash> = store
        .latest_setup()?
        .map(|(_, files)| files.into_iter().collect())
        .unwrap_or_default();
    let (files, skipped) = files(repos, &previous)?;
    let taken = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let id = store.transaction(|store| store.add_setup_snapshot(taken, &files))?;
    Ok((id, skipped))
}

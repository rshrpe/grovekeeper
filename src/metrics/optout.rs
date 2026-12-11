//! Opt-out markers: `<state>/metrics/optout/<random>.json`. A marker names a
//! session id, or a worktree root (by hash) and a time interval. Collection
//! deletes every recorded session a marker matches and never records one again.

use crate::metrics::store::Hash;
use crate::state;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, with = "hex_hash", skip_serializing_if = "Option::is_none")]
    pub root_hash: Option<Hash>,
    /// Unix seconds, inclusive.
    pub from: i64,
    pub to: i64,
}

impl Marker {
    /// Whether a session with this id, these root hashes and this time span is opted out.
    pub fn matches(&self, id: &str, roots: &[Hash], started: i64, ended: i64) -> bool {
        if self.session_id.as_deref() == Some(id) {
            return true;
        }
        self.root_hash.is_some_and(|root| roots.contains(&root))
            && self.from <= ended
            && started <= self.to
    }
}

mod hex_hash {
    use super::Hash;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(hash: &Option<Hash>, s: S) -> Result<S::Ok, S::Error> {
        match hash {
            Some(hash) => s.serialize_str(&blake3::Hash::from_bytes(*hash).to_hex()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Hash>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|text| {
                blake3::Hash::from_hex(text)
                    .map(|hash| *hash.as_bytes())
                    .map_err(|_| serde::de::Error::custom("root_hash must be 64 hex digits"))
            })
            .transpose()
    }
}

pub fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn dir() -> Result<PathBuf> {
    let metrics = state::private_dir(state::state_dir()?.join("metrics"))?;
    state::private_dir(metrics.join("optout"))
}

fn write(path: &Path, marker: &Marker) -> Result<()> {
    state::write_atomic_nofollow(path, &serde_json::to_vec(marker)?, true)
}

fn new_path() -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seed = format!("{}-{nanos}-{:p}", std::process::id(), &nanos);
    let name = blake3::hash(seed.as_bytes()).to_hex();
    Ok(dir()?.join(format!("{}.json", &name[..32])))
}

/// Opt one session out by id.
pub fn write_session(id: &str) -> Result<()> {
    let now = now();
    write(
        &new_path()?,
        &Marker {
            session_id: Some(id.to_string()),
            root_hash: None,
            from: now,
            to: now,
        },
    )
}

/// An opt-out interval for one worktree root that grows while a session runs.
pub struct Interval {
    path: PathBuf,
    marker: Marker,
}

impl Interval {
    pub fn start(root: &Path) -> Result<Interval> {
        let now = now();
        let interval = Interval {
            path: new_path()?,
            marker: Marker {
                session_id: None,
                root_hash: Some(crate::metrics::hash_path(root)),
                from: now,
                to: now,
            },
        };
        write(&interval.path, &interval.marker)?;
        Ok(interval)
    }

    /// Move the end of the interval to now.
    pub fn extend(&mut self) -> Result<()> {
        self.marker.to = now();
        write(&self.path, &self.marker)
    }
}

/// Every readable marker, and how many marker files could not be read
/// (those are skipped, so the caller can warn).
pub fn load() -> Result<(Vec<Marker>, usize)> {
    let dir = dir()?;
    let mut markers = Vec::new();
    let mut unreadable = 0;
    for entry in
        std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?
    {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        match state::read_regular(&path, 64 * 1024)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            Some(marker) => markers.push(marker),
            None => unreadable += 1,
        }
    }
    Ok((markers, unreadable))
}

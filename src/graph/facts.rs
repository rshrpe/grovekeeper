//! Per-file facts and the content-addressed cache that holds them.

use super::{ENGINE_VERSION, lang::Lang};
use crate::state::{private_dir, write_atomic};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

pub use blake3::Hash;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SymbolKind {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub qualified: String,
    pub kind: SymbolKind,
    pub line_start: u32,
    pub line_end: u32,
    /// Index into `FileFacts::symbols`.
    pub parent: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
    Import,
    Call,
    Inherit,
    TypeUse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ref {
    pub kind: RefKind,
    /// Index into `FileFacts::symbols` of the enclosing symbol; `None` at file level.
    pub from: Option<u32>,
    pub target: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFacts {
    pub lang: Lang,
    pub symbols: Vec<Symbol>,
    pub refs: Vec<Ref>,
    /// `too_large`, `timeout` or `parse_error` (`unreadable` is set by the build, never cached).
    pub error: Option<String>,
}

impl FileFacts {
    pub fn empty(lang: Lang) -> Self {
        Self {
            lang,
            symbols: Vec::new(),
            refs: Vec::new(),
            error: None,
        }
    }

    /// Every parent and `from` index points at a symbol.
    fn consistent(&self) -> bool {
        let count = self.symbols.len() as u32;
        self.symbols
            .iter()
            .all(|s| s.parent.is_none_or(|p| p < count))
            && self.refs.iter().all(|r| r.from.is_none_or(|f| f < count))
    }

    pub fn failed(lang: Lang, error: &str) -> Self {
        Self {
            error: Some(error.to_string()),
            ..Self::empty(lang)
        }
    }
}

const PRUNE_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
const PRUNE_INTERVAL: Duration = Duration::from_secs(24 * 3600);
const STAMP: &str = ".pruned";

/// Facts keyed by content hash and language, shared by every worktree of a clone.
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    pub fn open(common_dir: &std::path::Path) -> Result<Self> {
        let mut dir = common_dir.to_path_buf();
        for part in [
            "grovekeeper".to_string(),
            "facts".to_string(),
            format!("v{ENGINE_VERSION}"),
        ] {
            dir = private_dir(dir.join(part))?;
        }
        Ok(Self { dir })
    }

    fn path(&self, hash: &Hash, lang: Lang) -> PathBuf {
        self.dir.join(format!("{}.{lang:?}", hash.to_hex()))
    }

    /// A file that does not decode is a miss and is deleted.
    pub fn get(&self, hash: &Hash, lang: Lang) -> Option<FileFacts> {
        let path = self.path(hash, lang);
        let bytes = fs::read(&path).ok()?;
        match postcard::take_from_bytes::<FileFacts>(&bytes) {
            Ok((facts, rest)) if rest.is_empty() && facts.lang == lang && facts.consistent() => {
                Some(facts)
            }
            _ => {
                let _ = fs::remove_file(&path);
                None
            }
        }
    }

    pub fn put(&self, hash: &Hash, facts: &FileFacts) -> Result<()> {
        let bytes = postcard::to_stdvec(facts)?;
        write_atomic(&self.path(hash, facts.lang), &bytes, false)
    }

    /// At most once a day: delete fact files older than 30 days whose hash is not in `keep`.
    pub fn prune(&self, keep: &HashSet<Hash>) -> Result<()> {
        let stamp = self.dir.join(STAMP);
        let now = SystemTime::now();
        let recent = |time: SystemTime, limit: Duration| {
            now.duration_since(time).is_ok_and(|age| age < limit)
        };
        if fs::metadata(&stamp)
            .and_then(|m| m.modified())
            .is_ok_and(|t| recent(t, PRUNE_INTERVAL))
        {
            return Ok(());
        }
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let old = || {
                entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| !recent(t, PRUNE_AGE))
            };
            if name.starts_with('.') && name.contains(".tmp-") {
                if old() {
                    let _ = fs::remove_file(entry.path());
                }
                continue;
            }
            let Some((hex, _)) = name.split_once('.') else {
                continue;
            };
            let Ok(hash) = Hash::from_hex(hex) else {
                continue;
            };
            if keep.contains(&hash) {
                continue;
            }
            if old() {
                let _ = fs::remove_file(entry.path());
            }
        }
        write_atomic(&stamp, b"", false)
    }
}

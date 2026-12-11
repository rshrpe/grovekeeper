//! The memory vault: Markdown notes with JSON-quoted frontmatter under
//! `<vault>/Projects/<name>-<id>/Memory/` (and `<vault>/General/Memory/` when a
//! repository allows general memory). The note format is the one the earlier
//! Python tool wrote, so existing vaults keep working.

pub mod dashboard;
pub mod note;
pub mod service;

use crate::git;
use anyhow::{Result, bail};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub use service::{ACTIONS, handle, schema};

/// An invalid memory request, note, transition or storage problem; reported
/// with error kind `invalid_memory_request`. A refused save of a near-duplicate
/// title carries the current notes it resembles.
#[derive(Debug)]
pub struct RequestError {
    pub reason: String,
    pub duplicates: Vec<Value>,
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for RequestError {}

pub(crate) fn fail(reason: impl Into<String>) -> anyhow::Error {
    RequestError {
        reason: reason.into(),
        duplicates: Vec::new(),
    }
    .into()
}

/// The repository a memory operation runs in: identity shared by every
/// worktree of one clone, plus the current worktree's checkout.
#[derive(Clone, Debug, Serialize)]
pub struct Repo {
    /// sha256 of the absolute common Git directory.
    pub id: String,
    /// Path-safe label of the clone.
    pub name: String,
    pub common_git_dir: String,
    pub worktree: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
}

impl Repo {
    pub fn of(root: &Path) -> Result<Repo> {
        let common = git::common_dir(root)?;
        let file_name = |p: &Path| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let own = file_name(&common);
        let raw = if own == ".git" {
            common.parent().map(file_name).unwrap_or_default()
        } else {
            own.strip_suffix(".git").unwrap_or(&own).to_string()
        };
        Ok(Repo {
            id: hex(&Sha256::digest(common.as_os_str().as_bytes())),
            name: safe_name(&raw),
            common_git_dir: common.to_string_lossy().into_owned(),
            worktree: root.to_string_lossy().into_owned(),
            branch: checkout(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?,
            commit: checkout(root, &["rev-parse", "--verify", "HEAD"])?,
        })
    }
}

/// Output of a checkout query; `None` when HEAD is detached or unborn (exit 1 or 128).
fn checkout(root: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = git::run(root, args)?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout)
                .trim_end_matches('\n')
                .to_string(),
        )),
        Some(1 | 128) => Ok(None),
        _ => {
            let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if reason.is_empty() {
                bail!("git {} failed", args[0]);
            }
            bail!("{reason}")
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Runs of anything but word characters, `.` and `-` become `-`; leading and
/// trailing `.`/`-` are dropped; an empty result is `repository`.
fn safe_name(raw: &str) -> String {
    let mut name = String::new();
    let mut in_run = false;
    for c in raw.chars() {
        if is_word(c) || c == '.' || c == '-' {
            name.push(c);
            in_run = false;
        } else if !in_run {
            name.push('-');
            in_run = true;
        }
    }
    let name = name.trim_matches(|c| c == '.' || c == '-');
    if name.is_empty() {
        "repository".to_string()
    } else {
        name.to_string()
    }
}

/// A word character, as Python's Unicode `\w`: General Category L or N, or `_`.
/// (`char::is_alphanumeric` would also take combining marks such as Devanagari
/// vowel signs, changing repository names and search words.)
pub(crate) fn is_word(c: char) -> bool {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}_]$").expect("valid pattern"));
    WORD.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Whitespace, as Python's `str.isspace` (which also counts the separators U+001C–U+001F).
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// The configured vault; it must be absolute and free of `..`.
pub fn vault() -> Result<PathBuf> {
    let vault = crate::config::load()?.memory_vault.value;
    if !vault.is_absolute() || vault.components().any(|c| c == Component::ParentDir) {
        return Err(fail(
            "vault must be an absolute path without parent traversal",
        ));
    }
    Ok(vault)
}

/// `Projects/<name>-<id>/Memory`, relative to the vault.
pub fn memory_subdir(repo: &Repo) -> PathBuf {
    Path::new("Projects")
        .join(format!("{}-{}", repo.name, repo.id))
        .join("Memory")
}

/// `General/Memory`, relative to the vault: accepted lessons shared by
/// repositories that allow general memory.
pub const GENERAL_SUBDIR: &str = "General/Memory";

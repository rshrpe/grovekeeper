//! Which files of a worktree belong in its graph.

use super::lang::{self, Lang};
use crate::git;
use anyhow::{Result, bail};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::BTreeSet;
use std::path::Path;

const IGNORE_FILE: &str = ".grovekeeperignore";
const IGNORE_LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceFile {
    pub rel: String,
    pub lang: Lang,
}

/// Tracked and untracked-but-not-ignored regular files in supported languages,
/// minus `.grovekeeperignore` matches, sorted by path.
pub fn enumerate(root: &Path) -> Result<Vec<SourceFile>> {
    let output = git::run(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let (ignore, _) = ignore_rules(root);
    let mut found = BTreeSet::new();
    for raw in output.stdout.split(|b| *b == 0) {
        let Ok(rel) = std::str::from_utf8(raw) else {
            continue;
        };
        let Some(lang) = lang::from_path(rel) else {
            continue;
        };
        // A conflicted path is listed once per stage; the set deduplicates.
        if found.contains(&SourceFile {
            rel: rel.to_string(),
            lang,
        }) {
            continue;
        }
        let path = root.join(rel);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
            continue;
        }
        if ignore.matched_path_or_any_parents(rel, false).is_ignore() {
            continue;
        }
        found.insert(SourceFile {
            rel: rel.to_string(),
            lang,
        });
    }
    Ok(found.into_iter().collect())
}

/// The `.grovekeeperignore` patterns of the worktree at `root`, and a note when
/// the file was not used or lines of it were skipped. Repository content is
/// untrusted: the file is read only as a regular file of at most 64 KiB in the
/// worktree root (a symlink is never followed), and a line that is not a valid
/// pattern is skipped and reported by its number only, never by its text.
pub fn ignore_rules(root: &Path) -> (Gitignore, Option<String>) {
    let path = root.join(IGNORE_FILE);
    let bytes = match crate::state::read_regular(&path, IGNORE_LIMIT) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return (
                Gitignore::empty(),
                Some(format!(
                    "{IGNORE_FILE} is larger than 64 KiB and was ignored"
                )),
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Gitignore::empty(), None);
        }
        Err(_) => {
            return (
                Gitignore::empty(),
                Some(format!(
                    "{IGNORE_FILE} is not a regular file (a symbolic link is never followed) and was ignored"
                )),
            );
        }
    };
    let mut builder = GitignoreBuilder::new(root);
    let mut invalid = Vec::new();
    for (index, line) in bytes.split(|b| *b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let line = if index == 0 {
            line.strip_prefix("\u{feff}".as_bytes()).unwrap_or(line)
        } else {
            line
        };
        let valid =
            std::str::from_utf8(line).is_ok_and(|line| builder.add_line(None, line).is_ok());
        if !valid {
            invalid.push(index + 1);
        }
    }
    let Ok(ignore) = builder.build() else {
        return (
            Gitignore::empty(),
            Some(format!("{IGNORE_FILE} could not be used and was ignored")),
        );
    };
    let note = (!invalid.is_empty()).then(|| {
        let mut shown: Vec<String> = invalid.iter().take(10).map(usize::to_string).collect();
        if invalid.len() > shown.len() {
            shown.push(format!("and {} more", invalid.len() - shown.len()));
        }
        format!(
            "{IGNORE_FILE}: {} invalid line(s) skipped (line {})",
            invalid.len(),
            shown.join(", ")
        )
    });
    (ignore, note)
}

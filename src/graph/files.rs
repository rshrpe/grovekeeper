//! Which files of a worktree belong in its graph.

use super::lang::{self, Lang};
use crate::git;
use anyhow::{Result, bail};
use ignore::gitignore::GitignoreBuilder;
use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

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
    let mut builder = GitignoreBuilder::new(root);
    let ignore_file = root.join(".grovekeeperignore");
    if ignore_file.is_file()
        && let Some(error) = builder.add(&ignore_file)
    {
        bail!("cannot read .grovekeeperignore: {error}");
    }
    let ignore = builder.build()?;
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
        let path = root.join(Path::new(std::ffi::OsStr::from_bytes(raw)));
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

//! The one way grovekeeper runs Git.

use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Run `git -C dir args` with every `GIT_*` variable removed (hooks export
/// `GIT_DIR` and a relative `GIT_INDEX_FILE`). The caller interprets the exit status.
pub fn run(dir: &Path, args: &[&str]) -> Result<Output> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command.output().context("cannot run git")
}

fn stdout_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = run(dir, args)?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        let reason = reason.trim();
        if reason.is_empty() {
            bail!("git {} failed", args.first().copied().unwrap_or(""));
        }
        bail!("{reason}");
    }
    let mut bytes = output.stdout;
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    Ok(bytes)
}

fn stdout(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&stdout_bytes(dir, args)?).into_owned())
}

fn path_output(dir: &Path, args: &[&str]) -> Result<PathBuf> {
    Ok(PathBuf::from(OsStr::from_bytes(&stdout_bytes(dir, args)?)).canonicalize()?)
}

/// Canonical top level of the worktree containing `path`.
pub fn root(path: &Path) -> Result<PathBuf> {
    let path = path.canonicalize().with_context(|| format!("{}", path.display()))?;
    path_output(&path, &["rev-parse", "--show-toplevel"])
}

/// Canonical common Git directory, shared by every worktree of one clone.
pub fn common_dir(root: &Path) -> Result<PathBuf> {
    path_output(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
}

/// Full commit id for a user-supplied revision.
pub fn verify_commit(root: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    stdout(root, &["rev-parse", "--verify", "--end-of-options", &spec])
}

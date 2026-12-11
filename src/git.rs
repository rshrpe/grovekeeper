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
    let path = path
        .canonicalize()
        .with_context(|| format!("{}", path.display()))?;
    path_output(&path, &["rev-parse", "--show-toplevel"])
}

/// Canonical common Git directory, shared by every worktree of one clone.
pub fn common_dir(root: &Path) -> Result<PathBuf> {
    path_output(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
}

/// Full commit id for a user-supplied revision.
pub fn verify_commit(root: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    stdout(root, &["rev-parse", "--verify", "--end-of-options", &spec])
}

/// Paths of every worktree of the clone containing `root`, from `git worktree list --porcelain`.
/// Entries whose directory is gone are returned as Git printed them; paths Git
/// C-quotes (unusual characters) are skipped.
pub fn worktrees(root: &Path) -> Result<Vec<PathBuf>> {
    let output = run(root, &["worktree", "list", "--porcelain"])?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"worktree "))
        .filter(|path| !path.starts_with(b"\""))
        .map(|path| {
            let path = PathBuf::from(OsStr::from_bytes(path));
            path.canonicalize().unwrap_or(path)
        })
        .collect())
}

/// Read every `key` matching `pattern` from the common config file only, includes ignored.
/// Returns (lowercased key, value) pairs; a key written without a value has `None`.
pub fn config_entries(common: &Path, pattern: &str) -> Result<Vec<(String, Option<String>)>> {
    let file = common.join("config");
    let file = file.to_string_lossy();
    let output = run(
        common,
        &[
            "config",
            "--file",
            &file,
            "--no-includes",
            "--null",
            "--get-regexp",
            pattern,
        ],
    )?;
    match output.status.code() {
        Some(0) => {}
        Some(1) => return Ok(Vec::new()),
        _ => bail!("{}", String::from_utf8_lossy(&output.stderr).trim()),
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| match entry.split_once('\n') {
            Some((key, value)) => (key.to_string(), Some(value.to_string())),
            None => (entry.to_string(), None),
        })
        .collect())
}

/// Set (`Some`) or remove (`None`) a key in the common config file, includes ignored.
pub fn config_write(common: &Path, key: &str, value: Option<&str>) -> Result<()> {
    let file = common.join("config");
    let file = file.to_string_lossy();
    let args: Vec<&str> = match value {
        Some(value) => vec![
            "config",
            "--file",
            &file,
            "--no-includes",
            "--replace-all",
            key,
            value,
        ],
        None => vec![
            "config",
            "--file",
            &file,
            "--no-includes",
            "--unset-all",
            key,
        ],
    };
    let output = run(common, &args)?;
    // Exit 5: nothing to unset.
    if !output.status.success() && output.status.code() != Some(5) {
        bail!(
            "cannot write {key}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

//! Grovekeeper's own directories and atomic file writes.

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// An XDG base directory: the variable when it is absolute (relative values are
/// ignored, as the specification requires), else `$HOME/<default>`.
pub fn base(variable: &str, default: &str) -> Result<PathBuf> {
    match std::env::var_os(variable).map(PathBuf::from) {
        Some(path) if path.is_absolute() => Ok(path),
        _ => Ok(home()?.join(default)),
    }
}

pub fn home() -> Result<PathBuf> {
    std::env::home_dir()
        .filter(|p| p.is_absolute())
        .context("cannot determine the home directory")
}

/// Create `path` (parents with default mode) and make the final directory `0700`,
/// even when it already existed.
pub fn private_dir(path: PathBuf) -> Result<PathBuf> {
    let made = || -> std::io::Result<()> {
        fs::create_dir_all(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
    };
    made().with_context(|| format!("cannot create {}", path.display()))?;
    Ok(path)
}

pub fn config_dir() -> Result<PathBuf> {
    private_dir(base("XDG_CONFIG_HOME", ".config")?.join("grovekeeper"))
}

pub fn state_dir() -> Result<PathBuf> {
    private_dir(base("XDG_STATE_HOME", ".local/state")?.join("grovekeeper"))
}

pub fn data_dir() -> Result<PathBuf> {
    private_dir(base("XDG_DATA_HOME", ".local/share")?.join("grovekeeper"))
}

/// Replace `path` atomically with `bytes` (temp file `0600` beside it, then rename).
/// A symlink is followed so links managed by a dotfile manager survive.
/// `durable` also syncs the file and its directory.
pub fn write_atomic(path: &Path, bytes: &[u8], durable: bool) -> Result<()> {
    let target = if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        path.canonicalize()
            .with_context(|| format!("cannot resolve link {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    let dir = target.parent().context("path has no parent directory")?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = target
        .file_name()
        .context("path has no file name")?
        .to_string_lossy();
    let temp = dir.join(format!(".{name}.tmp-{}-{nanos}", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        fs::rename(&temp, &target)?;
        if durable {
            fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.with_context(|| format!("cannot write {}", target.display()))
}

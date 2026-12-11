//! Grovekeeper's own directories and atomic file writes.

use anyhow::{Context, Result, bail};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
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
    replace(&target, bytes, durable)
}

/// Like `write_atomic`, but a symlink at `path` is replaced, never followed.
pub fn write_atomic_nofollow(path: &Path, bytes: &[u8], durable: bool) -> Result<()> {
    replace(path, bytes, durable)
}

fn replace(target: &Path, bytes: &[u8], durable: bool) -> Result<()> {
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
        fs::rename(&temp, target)?;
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

/// `path` as a real directory (`0700`), created if missing (its parent must
/// exist). A symlink or anything else in its place is refused.
pub fn private_real_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => bail!(
            "{} is not a directory (a link or file is in its place)",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .with_context(|| format!("cannot create {}", path.display()))?;
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()));
        }
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("cannot protect {}", path.display()))
}

/// Open a regular file without following a final symlink and without blocking
/// on a FIFO; `create` makes it (`0600`) when missing, for writing.
pub fn open_regular(path: &Path, create: bool) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    if create {
        options.write(true).create(true).truncate(false).mode(0o600);
    } else {
        options.read(true);
    }
    let file = options
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(file)
}

/// The whole of a regular file (no symlink followed), or `None` past `limit` bytes.
pub fn read_regular(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let file = open_regular(path, false)?;
    if file.metadata()?.len() > limit {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    std::io::Read::take(file, limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// Create the symbolic link `link` pointing at `target`.
pub fn symlink(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)
        .with_context(|| format!("cannot create link {}", link.display()))
}

/// Size, modification time (ns since the epoch) and inode: what a freshness check compares.
pub fn stat_key(meta: &fs::Metadata) -> (u64, i128, u64) {
    (
        meta.len(),
        meta.mtime() as i128 * 1_000_000_000 + meta.mtime_nsec() as i128,
        meta.ino(),
    )
}

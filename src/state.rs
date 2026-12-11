//! Grovekeeper's own directories and atomic file writes.

use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

pub fn state_dir() -> Result<PathBuf> {
    private_dir(state_path()?)
}

pub fn data_dir() -> Result<PathBuf> {
    private_dir(data_path()?)
}

/// `<state>` without creating it (for reading and purging).
pub fn state_path() -> Result<PathBuf> {
    Ok(base(STATE.0, STATE.1)?.join(OWN))
}

/// `<data>` without creating it (for reading and purging).
pub fn data_path() -> Result<PathBuf> {
    Ok(base(DATA.0, DATA.1)?.join(OWN))
}

const OWN: &str = "grovekeeper";
const STATE: (&str, &str) = ("XDG_STATE_HOME", ".local/state");
const DATA: (&str, &str) = ("XDG_DATA_HOME", ".local/share");

/// A top-level entry of `<state>` or `<data>` that this version writes: its
/// name, and for a directory shared by name with other writers, the test each
/// of its entries' names must pass to count as ours.
pub type Owned = (&'static str, Option<fn(&str) -> bool>);

/// What `purge` did with one path, reported as it happens.
pub enum Purged<'a> {
    Deleted(&'a Path),
    /// A vault, or a path inside one: never deleted.
    Vault(&'a Path),
    /// Not written by this version and holding a vault deeper inside: left
    /// whole, with no advice to delete it.
    HoldsVault(&'a Path),
    /// Not written by this version: left for the user.
    Kept(&'a Path),
}

/// Delete what this version wrote in `<state>` and `<data>` (`uninstall
/// --purge`): the entries named in `state_own` and `data_own`, except each of
/// `keep` (vaults) and the directories leading to it. Every other entry is
/// kept. A directory is removed itself only when nothing is left in it. Both
/// paths are checked before anything is deleted; `report` hears of each path
/// as it is handled; a directory that was already empty is removed silently.
pub fn purge(
    state_own: &[Owned],
    data_own: &[Owned],
    keep: &[PathBuf],
    mut report: impl FnMut(Purged),
) -> Result<()> {
    let dirs = [(own_dir(STATE)?, state_own), (own_dir(DATA)?, data_own)];
    let keep = Keep::new(keep);
    for (dir, owned) in dirs {
        let Some(dir) = dir else { continue };
        if keep.covers(&dir) {
            report(Purged::Vault(&dir));
            continue;
        }
        let top = entries(&dir)?;
        for path in &top {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match owned.iter().find(|(own, _)| *own == name) {
                None => left(path, &keep, &mut report),
                Some((_, None)) => remove(path, &keep, &mut report)?,
                Some((_, Some(ours))) => {
                    if !fs::symlink_metadata(path)?.is_dir() {
                        left(path, &keep, &mut report);
                        continue;
                    }
                    let inner = entries(path)?;
                    for inner in &inner {
                        let name = inner.file_name().unwrap_or_default().to_string_lossy();
                        if ours(&name) {
                            remove(inner, &keep, &mut report)?;
                        } else {
                            left(inner, &keep, &mut report);
                        }
                    }
                    if fs::remove_dir(path).is_ok() && !inner.is_empty() {
                        report(Purged::Deleted(path));
                    }
                }
            }
        }
        if fs::remove_dir(&dir).is_ok() && !top.is_empty() {
            report(Purged::Deleted(&dir));
        }
    }
    Ok(())
}

/// The vaults to keep, by the location of the path itself (a link to a vault
/// is kept as a link) and by where it leads.
struct Keep(Vec<PathBuf>);

impl Keep {
    fn new(paths: &[PathBuf]) -> Keep {
        let mut all = Vec::new();
        for path in paths {
            all.extend(located(path));
            all.extend(path.canonicalize());
        }
        Keep(all)
    }

    /// `path` is a vault.
    fn matches(&self, path: &Path) -> bool {
        located(path).is_some_and(|at| self.0.contains(&at))
    }

    /// `path` is a vault or lies inside one.
    fn covers(&self, path: &Path) -> bool {
        path.canonicalize()
            .is_ok_and(|real| self.0.iter().any(|k| real.starts_with(k)))
    }

    /// `path` is a real directory with a vault somewhere inside.
    fn inside(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
            && located(path).is_some_and(|at| self.0.iter().any(|k| k.starts_with(&at)))
    }
}

/// Report a path purge does not delete: a vault, a directory holding one, or
/// someone else's entry.
fn left(path: &Path, keep: &Keep, report: &mut impl FnMut(Purged)) {
    report(if keep.matches(path) {
        Purged::Vault(path)
    } else if keep.inside(path) {
        Purged::HoldsVault(path)
    } else {
        Purged::Kept(path)
    });
}

/// Where `path` itself is: its parent resolved, its last link not followed.
fn located(path: &Path) -> Option<PathBuf> {
    Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(dir)
        .with_context(|| format!("cannot read {}", dir.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

/// Remove `path` (a link is removed, never followed), keeping vaults and the
/// directories leading to them.
fn remove(path: &Path, keep: &Keep, report: &mut impl FnMut(Purged)) -> Result<()> {
    if keep.matches(path) {
        report(Purged::Vault(path));
        return Ok(());
    }
    if keep.inside(path) {
        for inner in entries(path)? {
            remove(&inner, keep, report)?;
        }
        return Ok(());
    }
    let removed = if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.with_context(|| format!("cannot remove {}", path.display()))?;
    report(Purged::Deleted(path));
    Ok(())
}

/// Fail now when `purge` would refuse, before anything else changes.
pub fn purge_check() -> Result<()> {
    own_dir(STATE)?;
    own_dir(DATA)?;
    Ok(())
}

/// Grovekeeper's own directory under an XDG base, `None` when missing. Refused
/// unless it is a real directory named `grovekeeper` directly under an
/// absolute, normal base that is not `/`, and neither the home directory nor
/// one of its parents.
fn own_dir((variable, default): (&str, &str)) -> Result<Option<PathBuf>> {
    let base = base(variable, default)?;
    let normal = base
        .components()
        .skip(1)
        .all(|part| matches!(part, std::path::Component::Normal(_)));
    let dir = base.join(OWN);
    if !base.is_absolute() || base.parent().is_none() || !normal {
        bail!(
            "refusing to delete {}: {variable} must be an absolute path other than /",
            dir.display()
        );
    }
    if home()?.starts_with(&dir) {
        bail!(
            "refusing to delete {}: it holds the home directory",
            dir.display()
        );
    }
    match fs::symlink_metadata(&dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", dir.display())),
        Ok(meta) if !meta.file_type().is_dir() => bail!(
            "refusing to delete {}: it is not a directory (a link or file is in its place); remove it by hand",
            dir.display()
        ),
        Ok(_) => Ok(Some(dir)),
    }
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
    regular(options, path)
}

/// `open_regular` for reading and writing, created (`0600`) when missing.
pub fn open_regular_rw(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600);
    regular(options, path)
}

fn regular(mut options: OpenOptions, path: &Path) -> std::io::Result<fs::File> {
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

/// Open `path` for reading without following a final symlink and without
/// blocking on a FIFO; the caller checks what it opened.
pub fn open_nofollow(path: &Path) -> std::io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Open the directory `path` (never through a final symlink), to lock it or
/// compare its identity.
pub fn open_dir_nofollow(path: &Path) -> std::io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)
}

/// Create the directory `path` with mode `0700` (and, with `recursive`, its
/// missing parents with the same mode).
pub fn create_private_dir(path: &Path, recursive: bool) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .recursive(recursive)
        .mode(0o700)
        .create(path)
}

/// The device and inode a file's metadata names.
pub fn dev_ino(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

/// The raw bytes of an OS string.
pub fn os_bytes(text: &OsStr) -> &[u8] {
    text.as_bytes()
}

/// Wait up to `wait` for standard input to be readable, then read what is
/// there into `buffer`, bypassing Rust's buffered stdin. `Ok(None)` when
/// nothing arrived in time or a signal interrupted the wait; `Ok(Some(0))` at
/// the end of input.
pub fn read_stdin_within(buffer: &mut [u8], wait: Duration) -> std::io::Result<Option<usize>> {
    let interrupted = |error: &std::io::Error| error.kind() == std::io::ErrorKind::Interrupted;
    let mut poll = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = wait.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: one valid pollfd for the duration of the call.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
    if ready < 0 {
        let error = std::io::Error::last_os_error();
        return if interrupted(&error) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    if ready == 0 {
        return Ok(None);
    }
    // SAFETY: `buffer` is a valid writable buffer of the given length.
    let read = unsafe { libc::read(0, buffer.as_mut_ptr().cast(), buffer.len()) };
    if read < 0 {
        let error = std::io::Error::last_os_error();
        return if interrupted(&error) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(read as usize))
}

/// SIGTERM deliveries, for a server running in a Tokio runtime.
pub fn sigterm() -> std::io::Result<tokio::signal::unix::Signal> {
    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
}

/// `text` as one POSIX shell word: unchanged when it holds only characters
/// that are safe unquoted, else in single quotes.
pub fn shell_quote(text: &str) -> String {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"@%+=:,./_-".contains(&b);
    if !text.is_empty() && text.bytes().all(safe) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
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

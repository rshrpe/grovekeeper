//! Optional Git hook shims: chain to the repository's original hooks and tell
//! grovekeeper about checkout, merge and rewrite events.
//!
//! State lives in `<common>/grovekeeper/`: the shims in `hooks/`, the manifest
//! in `hooks.json`. `core.hooksPath` is pointed at the shims; the original
//! value is saved in the manifest and restored exactly by `uninstall`.

use crate::{git, registry, state};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Graph work ends this long after process start. The ceiling is 2 s; the 0.5 s
/// margin covers parses already in flight when the deadline passes (up to about
/// 0.2 s each), the save (not synced in a hook, see `store::save_with`) and
/// slower machines than the one it was measured on.
const HOOK_BUDGET: Duration = Duration::from_millis(1500);
const EVENTS: [&str; 3] = ["post-checkout", "post-merge", "post-rewrite"];
const HOOKS: [&str; 28] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "post-index-change",
    "reference-transaction",
];
const SCHEMA: u32 = 2;
const SHIM: &str = include_str!("../assets/hook-shim.sh");

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    common_dir: PathBuf,
    hooks_path: PathBuf,
    /// Values of `core.hooksPath` in the common config before install (at most one).
    original_local: Vec<String>,
    /// The effective hooks directory before install.
    original_directory: String,
    bin: PathBuf,
    hooks: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct HookState {
    pub installed: bool,
    pub previous_hooks_path: Option<String>,
    pub shim_bin: Option<PathBuf>,
    pub bin_exists: bool,
    /// Hooks the original directory has gained since install; they have no shim.
    /// Re-run `grovekeeper enable <mode> --hooks` to forward them.
    pub unforwarded: Vec<String>,
    /// Why the shims are not working as installed (hooksPath reset, moved repository, edited shims).
    pub conflict: Option<String>,
}

fn state_dir(common: &Path) -> PathBuf {
    common.join("grovekeeper")
}

fn manifest_path(state: &Path) -> PathBuf {
    state.join("hooks.json")
}

fn shim_script(state: &Path, hook: &str, manifest: &Manifest) -> String {
    let original = Path::new(&manifest.original_directory).join(hook);
    SHIM.replace(
        "@BIN@",
        &state::shell_quote(&manifest.bin.to_string_lossy()),
    )
    .replace("@STATE@", &state::shell_quote(&state.to_string_lossy()))
    .replace("@HOOK@", &state::shell_quote(hook))
    .replace(
        "@ORIGINAL@",
        &state::shell_quote(&original.to_string_lossy()),
    )
}

fn plain(path: &Path, directory: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| path.display().to_string())?;
    let ok = if directory {
        meta.file_type().is_dir()
    } else {
        meta.file_type().is_file()
    };
    if !ok {
        bail!("refusing non-regular owned hook path: {}", path.display());
    }
    Ok(())
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

// Git configuration ------------------------------------------------------------

fn config(dir: &Path, args: &[&str], allowed: &[i32]) -> Result<String> {
    let mut full = vec!["config"];
    full.extend_from_slice(args);
    let output = git::run(dir, &full)?;
    let code = output.status.code().unwrap_or(-1);
    if !allowed.contains(&code) {
        let reason = String::from_utf8_lossy(&output.stderr);
        bail!(
            "{}",
            if reason.trim().is_empty() {
                "Git hook configuration failed".into()
            } else {
                reason.trim().to_string()
            }
        );
    }
    Ok(if code == 0 {
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        String::new()
    })
}

/// Every `core.hooksPath` value in one config file, includes ignored.
fn values(dir: &Path, file: &Path) -> Result<Vec<String>> {
    let file = file.to_string_lossy();
    let text = config(
        dir,
        &[
            "--file",
            &file,
            "--no-includes",
            "--null",
            "--get-all",
            "core.hooksPath",
        ],
        &[0, 1],
    )?;
    Ok(text
        .split('\0')
        .filter(|value| !value.is_empty())
        .map(String::from)
        .collect())
}

/// The effective `core.hooksPath` (all config levels), `~` expanded.
fn effective(dir: &Path) -> Result<Option<String>> {
    let text = config(
        dir,
        &["--path", "--null", "--get", "core.hooksPath"],
        &[0, 1],
    )?;
    Ok(text.strip_suffix('\0').map(String::from))
}

/// Refuse repositories where a per-worktree config could override `core.hooksPath`.
fn supported(dir: &Path, common: &Path) -> Result<()> {
    let on = config(
        dir,
        &["--bool", "--get", "extensions.worktreeConfig"],
        &[0, 1],
    )?;
    if on.trim() != "true" {
        return Ok(());
    }
    let mut configs = vec![common.join("config.worktree")];
    let worktrees = common.join("worktrees");
    if exists(&worktrees) {
        plain(&worktrees, true)?;
        for entry in fs::read_dir(&worktrees)? {
            let entry = entry?.path();
            plain(&entry, true)?;
            configs.push(entry.join("config.worktree"));
        }
    }
    for file in configs {
        if !exists(&file) {
            continue;
        }
        plain(&file, false)?;
        let overrides = values(dir, &file)?;
        let name = file.to_string_lossy();
        let includes = config(
            dir,
            &[
                "--file",
                &name,
                "--no-includes",
                "--get-regexp",
                r"^include(if\..*)?\.path$",
            ],
            &[0, 1],
        )?;
        if !overrides.is_empty() || !includes.is_empty() {
            bail!(
                "per-worktree hooksPath override or ambiguous included configuration in {}; no configuration changed",
                file.display()
            );
        }
    }
    Ok(())
}

/// Git's lock convention on the common config, so comparison and replacement
/// cannot lose a concurrent edit. Dropping without `publish` removes the lock.
struct ConfigLock {
    lock: PathBuf,
    config: PathBuf,
    published: bool,
}

impl ConfigLock {
    fn acquire(common: &Path) -> Result<Self> {
        let config = common.join("config");
        plain(&config, false)?;
        let mode = fs::metadata(&config)?.permissions().mode() & 0o777;
        let lock = common.join("config.lock");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&lock)
            .with_context(|| format!("cannot lock {} (is Git using it?)", config.display()))?;
        let guard = ConfigLock {
            lock,
            config: config.clone(),
            published: false,
        };
        file.write_all(&fs::read(&config)?)?;
        Ok(guard)
    }

    /// Set or unset `core.hooksPath` in the locked copy.
    fn set(&self, dir: &Path, value: Option<&str>) -> Result<()> {
        let lock = self.lock.to_string_lossy();
        match value {
            Some(value) => config(
                dir,
                &[
                    "--file",
                    &lock,
                    "--no-includes",
                    "--replace-all",
                    "core.hooksPath",
                    value,
                ],
                &[0],
            ),
            None => config(
                dir,
                &[
                    "--file",
                    &lock,
                    "--no-includes",
                    "--unset-all",
                    "core.hooksPath",
                ],
                &[0, 5],
            ),
        }
        .map(drop)
    }

    /// An included file must not override the value just written.
    fn check_includes(&self, dir: &Path, expected: &Path) -> Result<()> {
        let lock = self.lock.to_string_lossy();
        let found = config(
            dir,
            &[
                "--file",
                &lock,
                "--includes",
                "--path",
                "--null",
                "--get",
                "core.hooksPath",
            ],
            &[0, 1],
        )?;
        if found.strip_suffix('\0') != Some(&*expected.to_string_lossy()) {
            bail!("included configuration overrides local hooksPath; no configuration changed");
        }
        Ok(())
    }

    fn publish(mut self) -> Result<()> {
        fs::rename(&self.lock, &self.config)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

// Manifest and shims -------------------------------------------------------------

fn wanted(root: &Path, manifest: &Manifest) -> Vec<String> {
    let directory = Path::new(&manifest.original_directory);
    let directory = if directory.is_absolute() {
        directory.to_path_buf()
    } else {
        root.join(directory)
    };
    HOOKS
        .iter()
        .filter(|hook| EVENTS.contains(hook) || directory.join(hook).is_file())
        .map(|hook| hook.to_string())
        .collect()
}

fn ordered(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let names: Vec<String> = names.into_iter().collect();
    HOOKS
        .iter()
        .filter(|hook| names.iter().any(|name| name == *hook))
        .map(|hook| hook.to_string())
        .collect()
}

/// The common directory a manifest was written in, if the repository moved since.
fn moved_from(state: &Path, manifest: &Manifest) -> Option<PathBuf> {
    let previous = &manifest.common_dir;
    let here = state.parent()?;
    (previous != here
        && previous.is_absolute()
        && manifest.hooks_path == state_dir(previous).join("hooks"))
    .then(|| previous.clone())
}

fn rehome(value: &str, previous: &Path, common: &Path) -> String {
    match Path::new(value).strip_prefix(previous) {
        Ok(rest) if Path::new(value).is_absolute() => common.join(rest).to_string_lossy().into(),
        _ => value.into(),
    }
}

/// The manifest, and the common directory it was written in if the repository moved since.
fn load(state: &Path) -> Result<(Manifest, Option<PathBuf>)> {
    plain(&state.join("hooks"), true)?;
    let file = manifest_path(state);
    plain(&file, false)?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(&file)?)
        .map_err(|error| anyhow::anyhow!("invalid owned hook manifest: {error}"))?;
    let previous = moved_from(state, &manifest);
    let written = match &previous {
        Some(previous) => state_dir(previous),
        None => state.to_path_buf(),
    };
    if manifest.schema != SCHEMA
        || written.parent() != Some(&manifest.common_dir)
        || manifest.hooks_path != written.join("hooks")
        || manifest.original_local.len() > 1
        || !manifest
            .hooks
            .iter()
            .all(|hook| HOOKS.contains(&hook.as_str()))
    {
        bail!("invalid owned hook manifest");
    }
    Ok((manifest, previous))
}

/// The shims are exactly as written, for the state path they were written for.
fn intact(state: &Path, manifest: &Manifest, previous: Option<&Path>) -> Result<()> {
    let written = previous.map_or_else(|| state.to_path_buf(), state_dir);
    let mut found: Vec<String> = fs::read_dir(state.join("hooks"))?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    found.sort();
    let mut expected = manifest.hooks.clone();
    expected.sort();
    if found != expected {
        bail!("owned hook directory has unexpected or missing files; refusing to modify it");
    }
    for hook in &manifest.hooks {
        let path = state.join("hooks").join(hook);
        plain(&path, false)?;
        let executable = fs::metadata(&path)?.permissions().mode() & 0o100 != 0;
        if !executable || fs::read_to_string(&path)? != shim_script(&written, hook, manifest) {
            bail!("owned hook shim was modified: {}", path.display());
        }
    }
    Ok(())
}

fn write_shims(state: &Path, manifest: &Manifest, names: &[String]) -> Result<()> {
    for hook in names {
        let target = state.join("hooks").join(hook);
        fs::write(&target, shim_script(state, hook, manifest))?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_manifest(state: &Path, manifest: &Manifest) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(manifest)?;
    bytes.push(b'\n');
    state::write_atomic(&manifest_path(state), &bytes, false)
}

/// Whether `core.hooksPath` still points at the shims (strict: an error if it was changed).
fn points_here(dir: &Path, common: &Path, manifest: &Manifest) -> Result<bool> {
    supported(dir, common)?;
    let want = manifest.hooks_path.to_string_lossy();
    Ok(values(dir, &common.join("config"))? == [want.as_ref()]
        && effective(dir)?.as_deref() == Some(&*want))
}

/// The running executable's canonical absolute path.
pub fn current_bin() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.canonicalize()?)
}

fn mark_registry(common: &Path, hooks: bool) -> Result<()> {
    registry::update(|registry| {
        if hooks {
            registry.entry(common).hooks = true;
        } else if let Some(repo) = registry
            .repos
            .iter_mut()
            .find(|repo| repo.common_dir == common)
        {
            repo.hooks = false;
        }
    })
}

/// Whether hook shims are installed for the repository with this common directory.
pub fn is_installed(common: &Path) -> bool {
    exists(&manifest_path(&state_dir(common)))
}

// Commands -----------------------------------------------------------------------

/// Install (or repair after a move, or extend) the shims. Returns a message.
pub fn install(root: &Path) -> Result<String> {
    let common = git::common_dir(root)?;
    let state = state_dir(&common);
    let lock = ConfigLock::acquire(&common)?;
    supported(root, &common)?;
    if exists(&manifest_path(&state)) {
        let (mut manifest, previous) = load(&state)?;
        if !points_here(root, &common, &manifest)? {
            bail!("core.hooksPath changed outside this integration; refusing to overwrite it");
        }
        intact(&state, &manifest, previous.as_deref())?;
        if let Some(previous) = previous {
            repair(root, &state, lock, manifest, &previous)?;
            mark_registry(&common, true)?;
            return Ok(format!(
                "Git hooks repaired after the repository moved from {}.",
                previous.display()
            ));
        }
        let added: Vec<String> = wanted(root, &manifest)
            .into_iter()
            .filter(|hook| !manifest.hooks.contains(hook))
            .collect();
        if !added.is_empty() {
            manifest.hooks = ordered(manifest.hooks.iter().cloned().chain(added.clone()));
            write_shims(&state, &manifest, &added)?;
            write_manifest(&state, &manifest)?;
        }
        mark_registry(&common, true)?;
        return Ok("Git hooks are installed.".into());
    }
    let original = values(root, &common.join("config"))?;
    if original.len() > 1 {
        bail!("multiple local core.hooksPath values are unsupported; no configuration changed");
    }
    let directory = match effective(root)? {
        Some(directory) => directory,
        None => common.join("hooks").to_string_lossy().into_owned(),
    };
    let candidate = Path::new(&directory);
    let candidate = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    if candidate
        .canonicalize()
        .unwrap_or(candidate)
        .starts_with(&state)
    {
        bail!("original hooksPath points into integration state; refusing recursive delegation");
    }
    let mut manifest = Manifest {
        schema: SCHEMA,
        common_dir: common.clone(),
        hooks_path: state.join("hooks"),
        original_local: original,
        original_directory: directory,
        bin: current_bin()?,
        hooks: Vec::new(),
    };
    manifest.hooks = wanted(root, &manifest);
    // Prepare the owned directory before switching hooksPath. The original
    // directory (shared, global, Husky-managed) is never touched.
    let made_state = !state.exists();
    fs::create_dir_all(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    if let Err(error) = fs::create_dir(state.join("hooks")) {
        if made_state {
            let _ = fs::remove_dir(&state);
        }
        return Err(error).context("cannot create the hook shim directory");
    }
    let result = (|| -> Result<()> {
        fs::set_permissions(state.join("hooks"), fs::Permissions::from_mode(0o700))?;
        write_shims(&state, &manifest, &manifest.hooks)?;
        write_manifest(&state, &manifest)?;
        lock.set(root, Some(&manifest.hooks_path.to_string_lossy()))?;
        lock.check_includes(root, &manifest.hooks_path)?;
        lock.publish()
    })();
    if let Err(error) = result {
        // Only files created above are removed.
        for hook in HOOKS {
            let _ = fs::remove_file(state.join("hooks").join(hook));
        }
        let _ = fs::remove_file(manifest_path(&state));
        let _ = fs::remove_dir(state.join("hooks"));
        if made_state {
            let _ = fs::remove_dir(&state);
        }
        return Err(error);
    }
    mark_registry(&common, true)?;
    Ok(format!(
        "Git hooks installed; the original hooks in {} keep running.",
        manifest.original_directory
    ))
}

/// Re-home a moved repository: shims, manifest and `core.hooksPath` for its new
/// location. Until this runs Git finds no hooks at the old absolute path.
fn repair(
    root: &Path,
    state: &Path,
    lock: ConfigLock,
    saved: Manifest,
    previous: &Path,
) -> Result<()> {
    let common = state.parent().context("state has no parent")?;
    let mut moved = Manifest {
        common_dir: common.to_path_buf(),
        hooks_path: state.join("hooks"),
        original_local: saved
            .original_local
            .iter()
            .map(|value| rehome(value, previous, common))
            .collect(),
        original_directory: rehome(&saved.original_directory, previous, common),
        ..saved.clone()
    };
    moved.hooks = ordered(saved.hooks.iter().cloned().chain(wanted(root, &moved)));
    lock.set(root, Some(&moved.hooks_path.to_string_lossy()))?;
    lock.check_includes(root, &moved.hooks_path)?;
    let result = write_shims(state, &moved, &moved.hooks)
        .and_then(|()| write_manifest(state, &moved))
        .and_then(|()| lock.publish());
    if result.is_err() {
        // Put back exactly what was there, so the next attempt recognises it again.
        let written = state_dir(previous);
        for hook in moved
            .hooks
            .iter()
            .filter(|hook| !saved.hooks.contains(hook))
        {
            let _ = fs::remove_file(state.join("hooks").join(hook));
        }
        for hook in &saved.hooks {
            let _ = fs::write(
                state.join("hooks").join(hook),
                shim_script(&written, hook, &saved),
            );
        }
        let _ = write_manifest(state, &saved);
    }
    result
}

/// Restore the saved `core.hooksPath` exactly and remove the shims. Returns
/// whether anything was installed. If `core.hooksPath` no longer points at the
/// shims (reset by another tool), it is left alone and only the shims go.
/// `dir` may be any directory of the repository, including its common directory.
pub fn uninstall(dir: &Path) -> Result<bool> {
    let common = git::common_dir(dir)?;
    let state = state_dir(&common);
    if !exists(&manifest_path(&state)) {
        return Ok(false);
    }
    uninstall_checked(dir, &common, &state).with_context(|| {
        format!(
            "cannot remove the Git hooks automatically; to remove them by hand, {}",
            removal_hint(&state)
        )
    })?;
    Ok(true)
}

/// How to remove the shims by hand: put back the `core.hooksPath` saved in
/// the manifest (or unset it when there was none; when the manifest cannot be
/// read, the user's own earlier value), then delete every file the shims
/// consist of, so nothing is left that looks installed.
fn removal_hint(state: &Path) -> String {
    let common = state.parent().unwrap_or(state);
    let config = state::shell_quote(&common.join("config").to_string_lossy());
    let saved = fs::read(manifest_path(state))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok());
    let restore = match saved {
        Some(manifest) => {
            let previous = moved_from(state, &manifest);
            match manifest.original_local.first() {
                Some(value) => format!(
                    "set core.hooksPath back to its earlier value (`git config --file {config} core.hooksPath {}`)",
                    state::shell_quote(&rehome(
                        value,
                        previous.as_deref().unwrap_or(common),
                        common
                    ))
                ),
                None => format!(
                    "unset core.hooksPath, which was not set before (`git config --file {config} --unset core.hooksPath`)"
                ),
            }
        }
        None => format!(
            "set core.hooksPath in {config} back to the value it had before `--hooks`, or unset it if it had none"
        ),
    };
    format!(
        "{restore}, then delete the shims and their manifest (`rm -r {} {}`)",
        state::shell_quote(&state.join("hooks").to_string_lossy()),
        state::shell_quote(&manifest_path(state).to_string_lossy())
    )
}

fn uninstall_checked(dir: &Path, common: &Path, state: &Path) -> Result<()> {
    let (common, state) = (common.to_path_buf(), state.to_path_buf());
    let lock = ConfigLock::acquire(&common)?;
    let (manifest, previous) = load(&state)?;
    supported(dir, &common)?;
    // The local value is ours to restore whenever it is the shim path, even if
    // an include overrides the effective value.
    let want = manifest.hooks_path.to_string_lossy();
    let ours = values(dir, &common.join("config"))? == [want.as_ref()];
    intact(&state, &manifest, previous.as_deref())?;
    if ours {
        let original = manifest
            .original_local
            .first()
            .map(|value| rehome(value, previous.as_deref().unwrap_or(&common), &common));
        lock.set(dir, original.as_deref())?;
        lock.publish()?;
    } else {
        drop(lock);
    }
    for hook in &manifest.hooks {
        fs::remove_file(state.join("hooks").join(hook))?;
    }
    fs::remove_dir(state.join("hooks"))?;
    fs::remove_file(manifest_path(&state))?;
    let _ = fs::remove_dir(&state);
    mark_registry(&common, false)
}

pub fn status(root: &Path) -> Result<HookState> {
    let common = git::common_dir(root)?;
    let state = state_dir(&common);
    let mut result = HookState {
        installed: false,
        previous_hooks_path: None,
        shim_bin: None,
        bin_exists: false,
        unforwarded: Vec::new(),
        conflict: None,
    };
    if !exists(&manifest_path(&state)) {
        return Ok(result);
    }
    result.installed = true;
    let check = || -> Result<(Manifest, Option<String>)> {
        let (manifest, previous) = load(&state)?;
        let reason = if let Some(previous) = &previous {
            Some(format!(
                "the repository moved from {} since hooks were installed, so Git runs none of its hooks; run `grovekeeper enable <mode> --hooks` to repair or `grovekeeper enable off` to remove them",
                previous.display()
            ))
        } else if !points_here(root, &common, &manifest)? {
            Some("core.hooksPath no longer points at the grovekeeper shims".into())
        } else {
            intact(&state, &manifest, None)?;
            None
        };
        Ok((manifest, reason))
    };
    match check() {
        Ok((manifest, reason)) => {
            result.previous_hooks_path = Some(manifest.original_directory.clone());
            result.bin_exists = is_executable(&manifest.bin);
            result.unforwarded = wanted(root, &manifest)
                .into_iter()
                .filter(|hook| !manifest.hooks.contains(hook))
                .collect();
            result.shim_bin = Some(manifest.bin);
            result.conflict = reason;
        }
        Err(error) => result.conflict = Some(format!("{error:#}")),
    }
    Ok(result)
}

/// A regular file with an execute bit (links followed).
pub fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Rewrite the shims of every registered repository with hooks to the current binary path.
pub fn refresh_all() -> Result<()> {
    let bin = current_bin()?;
    let mut failures = Vec::new();
    for repo in registry::load()?.repos.iter().filter(|repo| repo.hooks) {
        let result = (|| -> Result<()> {
            let state = state_dir(&repo.common_dir);
            if !exists(&manifest_path(&state)) {
                return Ok(());
            }
            let (mut manifest, previous) = load(&state)?;
            if previous.is_some() {
                bail!("the repository moved; run `grovekeeper enable <mode> --hooks` in it");
            }
            if manifest.bin == bin {
                return Ok(());
            }
            intact(&state, &manifest, None)?;
            manifest.bin = bin.clone();
            write_shims(&state, &manifest, &manifest.hooks)?;
            write_manifest(&state, &manifest)
        })();
        if let Err(error) = result {
            failures.push(format!("{}: {error:#}", repo.common_dir.display()));
        }
    }
    if !failures.is_empty() {
        bail!("could not refresh hooks: {}", failures.join("; "));
    }
    Ok(())
}

// Dispatch -----------------------------------------------------------------------

/// Bring the worktree's graph up to date after a Git event when its policy
/// allows graph work. Never fails Git; all grovekeeper work, lock waits
/// included, ends `HOOK_BUDGET` after process start. A build that misses the
/// deadline leaves its parsed facts cached for the next `ensure`.
fn graph_event(root: &Path, started: Instant) {
    if crate::policy::require_graph(root, crate::policy::SessionMode::Default, false).is_ok() {
        let _ = crate::graph::ensure(root, Some(started + HOOK_BUDGET));
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// Run the original hook with the same arguments; it inherits standard input
/// (never read here: `proc-receive` is an interactive protocol).
fn run_original(original: &Path, args: &[OsString]) -> std::io::Result<i32> {
    let spawn = |shell: bool| {
        let mut command = if shell {
            let mut command = Command::new("/bin/sh");
            command.arg(original);
            command
        } else {
            Command::new(original)
        };
        command.args(args);
        command.spawn()?.wait().map(exit_code)
    };
    match spawn(false) {
        // Git itself runs an executable hook without a shebang through sh.
        Err(error) if error.raw_os_error() == Some(8) => spawn(true),
        other => other,
    }
}

/// The hook entry point the shim runs. Returns the exit code for Git: the
/// original hook's, or 1 when the shim state is damaged (an original hook must
/// never be skipped silently). A grovekeeper failure never changes the code.
pub fn dispatch(state: &Path, hook: &str, args: &[OsString], started: Instant) -> i32 {
    if !HOOKS.contains(&hook) {
        return 1;
    }
    let prepared = (|| -> Result<PathBuf> {
        if !state.is_absolute() {
            bail!("invalid owned hook state path");
        }
        // The manifest records canonical paths; a caller may reach the same
        // directory through a symlink (macOS temp dirs live under /private).
        let state = &state.canonicalize()?;
        let (manifest, previous) = load(state)?;
        if previous.is_some() {
            bail!(
                "the repository moved since hooks were installed; run `grovekeeper enable <mode> --hooks`"
            );
        }
        let original = Path::new(&manifest.original_directory).join(hook);
        let original = std::path::absolute(original)?;
        if original
            .canonicalize()
            .is_ok_and(|real| real.starts_with(state))
        {
            bail!("refusing recursive original hook");
        }
        Ok(original)
    })();
    let original = match prepared {
        Ok(original) => original,
        Err(error) => {
            eprintln!(
                "grovekeeper hooks: {error:#}. To recover, run `grovekeeper enable off <path>`; or by hand, {}.",
                removal_hint(state)
            );
            return 1;
        }
    };
    if EVENTS.contains(&hook)
        && let Ok(root) = git::root(Path::new("."))
    {
        // A grovekeeper panic must not stop the original hook or change the exit
        // code; its message is suppressed too.
        let noisy = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let _ =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| graph_event(&root, started)));
        std::panic::set_hook(noisy);
    }
    if !is_executable(&original) {
        return 0;
    }
    match run_original(&original, args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!(
                "grovekeeper original hook {}: {error}",
                String::from_utf8_lossy(original.as_os_str().as_bytes())
            );
            1
        }
    }
}

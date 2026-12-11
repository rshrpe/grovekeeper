//! Enabled repositories and their worktree paths, so uninstall finds everything
//! and metrics can attribute sessions in worktrees that were removed.

use crate::{git, state};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Repo {
    pub common_dir: PathBuf,
    pub worktrees: BTreeSet<PathBuf>,
    pub hooks: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Registry {
    pub repos: Vec<Repo>,
}

impl Repo {
    /// A recorded worktree that still exists and still belongs to this repository.
    pub fn live_worktree(&self) -> Option<&Path> {
        self.worktrees
            .iter()
            .find(|worktree| {
                worktree.is_dir()
                    && git::common_dir(worktree).is_ok_and(|found| found == self.common_dir)
            })
            .map(PathBuf::as_path)
    }
}

impl Registry {
    pub fn find(&self, common_dir: &Path) -> Option<&Repo> {
        self.repos.iter().find(|repo| repo.common_dir == common_dir)
    }

    /// The entry for `common_dir`, created if missing.
    pub fn entry(&mut self, common_dir: &Path) -> &mut Repo {
        let index = match self
            .repos
            .iter()
            .position(|repo| repo.common_dir == common_dir)
        {
            Some(index) => index,
            None => {
                self.repos.push(Repo {
                    common_dir: common_dir.to_path_buf(),
                    ..Repo::default()
                });
                self.repos.len() - 1
            }
        };
        &mut self.repos[index]
    }

    pub fn remove(&mut self, common_dir: &Path) {
        self.repos.retain(|repo| repo.common_dir != common_dir);
    }
}

/// `<state>/repos.json`; creates nothing.
fn path() -> Result<PathBuf> {
    Ok(state::state_path()?.join("repos.json"))
}

fn read(path: &Path) -> Result<Registry> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("cannot read {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// The registry as saved; creates nothing (doctor and uninstall read it).
pub fn load() -> Result<Registry> {
    read(&path()?)
}

/// Apply `change` under an exclusive lock and write the result atomically.
/// The file is only rewritten when `change` altered the registry.
pub fn update<T>(change: impl FnOnce(&mut Registry) -> T) -> Result<T> {
    Ok(update_within(None, change)?.expect("waits for the lock"))
}

/// Like `update`, but gives up (`None`) when the lock is still held after `wait`.
pub fn update_within<T>(
    wait: Option<Duration>,
    change: impl FnOnce(&mut Registry) -> T,
) -> Result<Option<T>> {
    state::state_dir()?;
    let path = path()?;
    let lock = state::open_regular(&path.with_file_name("repos.lock"), true)
        .context("cannot open the registry lock")?;
    match wait {
        None => lock.lock().context("cannot lock the registry")?,
        Some(wait) => {
            let deadline = Instant::now() + wait;
            while lock.try_lock().is_err() {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let before = read(&path)?;
    let mut after = before.clone();
    let result = change(&mut after);
    if after != before {
        state::write_atomic(&path, &serde_json::to_vec_pretty(&after)?, true)?;
    }
    Ok(Some(result))
}

/// Add the worktree containing `root` to its repository's entry, if that
/// repository is enabled. Nothing is locked or created when it is not
/// registered or the worktree is already known.
pub fn touch(root: &Path) -> Result<()> {
    touch_within_opt(root, None)
}

/// `touch` for a hook: skipped (not an error) when the registry stays locked for `wait`.
pub fn touch_within(root: &Path, wait: Duration) -> Result<()> {
    touch_within_opt(root, Some(wait))
}

fn touch_within_opt(root: &Path, wait: Option<Duration>) -> Result<()> {
    let common = git::common_dir(root)?;
    let wanted = |registry: &Registry| {
        registry
            .find(&common)
            .is_some_and(|repo| !repo.worktrees.contains(root))
    };
    if !wanted(&load()?) {
        return Ok(());
    }
    update_within(wait, |registry| {
        if wanted(registry) {
            registry.entry(&common).worktrees.insert(root.to_path_buf());
        }
    })?;
    Ok(())
}

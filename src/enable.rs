//! Enabling and disabling a repository.

use crate::metrics::{self, CollectOpts, store::Store};
use crate::policy::{GENERAL_MEMORY_KEY, MODE_KEY, Mode};
use crate::{config, git, hooks, registry};
use anyhow::Result;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub struct EnableReport {
    pub mode: Mode,
    pub worktree_root: PathBuf,
    /// Plain-words disclosure for the user.
    pub message: String,
}

/// Delete grovekeeper's own directories of a repository: `<common>/grovekeeper/`
/// and each worktree's `.grovekeeper/`. Nothing else is touched.
fn remove_files(common: &Path, worktrees: &BTreeSet<PathBuf>) -> Result<()> {
    let own = std::iter::once(common.join("grovekeeper")).chain(
        worktrees
            .iter()
            .map(|worktree| worktree.join(".grovekeeper")),
    );
    for path in own {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path)?,
            Ok(_) => fs::remove_file(&path)?,
            Err(_) => {}
        }
    }
    Ok(())
}

/// Worktrees named by Git (when the clone still exists) and by the registry.
/// A registry path counts only if it still belongs to this repository or no
/// longer resolves to any repository; a path now inside another repository is
/// never touched.
fn known_worktrees(root: Option<&Path>, common: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut all = BTreeSet::new();
    if let Some(root) = root {
        all.extend(
            git::worktrees(root)?
                .into_iter()
                .filter(|path| !belongs_elsewhere(path, common)),
        );
    }
    if let Some(repo) = registry::load()?.find(common) {
        all.extend(
            repo.worktrees
                .iter()
                .filter(|path| !belongs_elsewhere(path, common))
                .cloned(),
        );
    }
    Ok(all)
}

fn belongs_elsewhere(path: &Path, common: &Path) -> bool {
    path.is_dir() && git::common_dir(path).is_ok_and(|found| found != common)
}

/// Remove everything grovekeeper placed for a repository and its registry entry.
fn retire(root: Option<&Path>, common: &Path) -> Result<()> {
    let worktrees = known_worktrees(root, common)?;
    if common.is_dir() && hooks::is_installed(common) {
        hooks::uninstall(root.unwrap_or(common))?;
    }
    remove_files(common, &worktrees)?;
    registry::update(|registry| registry.remove(common))
}

pub fn set(path: &Path, mode: Mode, hooks: bool, backfill: bool) -> Result<EnableReport> {
    if mode == Mode::Unconfigured {
        anyhow::bail!("choose off, graph or memory");
    }
    let root = git::root(path)?;
    let common = git::common_dir(&root)?;
    let mut lines = Vec::new();
    match mode {
        Mode::Off => {
            retire(Some(&root), &common)?;
            git::config_write(&common, MODE_KEY, Some(mode.name()))?;
            lines.push(format!("grovekeeper is off for {}.", root.display()));
            lines.push("Its graphs and hooks were removed. Recorded metrics are kept and no more are recorded;".into());
            lines.push(format!(
                "`grovekeeper metrics forget --repo {}` deletes them.",
                root.display()
            ));
        }
        Mode::Graph | Mode::Memory => {
            let worktrees = git::worktrees(&root)?;
            registry::update(|registry| {
                let repo = registry.entry(&common);
                repo.worktrees.extend(worktrees);
                repo.worktrees.insert(root.clone());
            })?;
            git::config_write(&common, MODE_KEY, Some(mode.name()))?;
            let config = config::load()?;
            lines.push(format!(
                "grovekeeper is on ({}) for {}.",
                mode.name(),
                root.display()
            ));
            lines.push(format!(
                "Code graphs go to .grovekeeper/ in each worktree (self-ignored) and caches to {}.",
                common.join("grovekeeper").display()
            ));
            if mode == Mode::Memory {
                lines.push(format!(
                    "Notes are read from and written to the vault at {}.",
                    config.memory_vault.value.display()
                ));
            }
            if config.metrics_enabled {
                lines.push(
                    "Session metrics for this repository, including past sessions, will be recorded locally \
                     (set [metrics] enabled = false in the config to stop this)."
                        .into(),
                );
            }
            if hooks {
                lines.push(hooks::install(&root)?);
            }
            if backfill && config.metrics_enabled {
                lines.push(backfill_metrics(&common)?);
            }
        }
        Mode::Unconfigured => unreachable!("rejected above"),
    }
    Ok(EnableReport {
        mode,
        worktree_root: root,
        message: lines.join("\n"),
    })
}

/// Import the repository's past sessions: read every session file not read
/// before, and again those that had unrecorded parts in its worktrees.
fn backfill_metrics(common: &Path) -> Result<String> {
    let roots = registry::load()?
        .find(common)
        .map(|repo| {
            repo.worktrees
                .iter()
                .map(|w| metrics::hash_path(w))
                .collect()
        })
        .unwrap_or_default();
    let mut store = Store::open()?;
    let report = metrics::collect(
        &mut store,
        CollectOpts {
            only_roots: Some(roots),
            progress: Some(|done, total| {
                eprintln!("metrics: {done} of {total} session files read")
            }),
            ..CollectOpts::default()
        },
    )?;
    metrics::warn_unreadable_markers(&report);
    Ok(format!(
        "Past sessions imported: {} recorded from {} session files read.",
        report.sessions_recorded, report.files_scanned
    ))
}

pub fn general_memory(path: &Path, on: bool) -> Result<()> {
    let common = git::common_dir(&git::root(path)?)?;
    git::config_write(
        &common,
        GENERAL_MEMORY_KEY,
        Some(if on { "true" } else { "false" }),
    )
}

/// Turn grovekeeper off for every registered repository and unset its
/// `grovekeeper.*` keys (used by `uninstall --purge`).
pub fn disable_all() -> Result<()> {
    let mut failures = Vec::new();
    for repo in registry::load()?.repos {
        let common = repo.common_dir.clone();
        let result = (|| -> Result<()> {
            let root = repo.worktrees.iter().find(|worktree| {
                worktree.is_dir() && git::common_dir(worktree).is_ok_and(|found| found == common)
            });
            retire(root.map(PathBuf::as_path), &common)?;
            if common.join("config").is_file() {
                for (key, _) in git::config_entries(&common, r"^grovekeeper\.")? {
                    git::config_write(&common, &key, None)?;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            failures.push(format!("{}: {error:#}", common.display()));
        }
    }
    if !failures.is_empty() {
        anyhow::bail!("could not disable: {}", failures.join("; "));
    }
    Ok(())
}

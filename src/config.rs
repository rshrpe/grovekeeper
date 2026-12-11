//! Machine-specific settings from `$XDG_CONFIG_HOME/grovekeeper/config.toml`.
//! Settings only choose locations and switch metrics features off; they grant no
//! participation or access. Unknown keys are notices, not errors.

use crate::state;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Default,
    Config,
    Environment,
}

#[derive(Serialize, Clone, Debug)]
pub struct Located<T> {
    pub value: T,
    pub source: Source,
}

#[derive(Serialize, Debug)]
pub struct Config {
    pub memory_vault: Located<PathBuf>,
    pub metrics_enabled: bool,
    pub metrics_gh: bool,
    pub extra_setup_paths: Vec<PathBuf>,
    pub notices: Vec<String>,
}

pub fn path() -> Result<PathBuf> {
    Ok(state::base("XDG_CONFIG_HOME", ".config")?.join("grovekeeper/config.toml"))
}

/// Absolute path, or `~` / `~/…` expanded against the home directory.
fn location(raw: &str, what: &str) -> Result<PathBuf> {
    let expanded = if raw == "~" {
        state::home()?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        state::home()?.join(rest)
    } else {
        PathBuf::from(raw)
    };
    if raw.is_empty() || !expanded.is_absolute() {
        bail!("{what}: must be an absolute path (or start with ~/): {raw}");
    }
    Ok(expanded)
}

fn table<'a>(value: &'a toml::Value, name: &str, file: &Path) -> Result<&'a toml::Table> {
    value
        .as_table()
        .with_context(|| format!("{}: {name}: must be a table", file.display()))
}

pub fn load() -> Result<Config> {
    let file = path()?;
    let mut config = Config {
        memory_vault: Located {
            value: state::base("XDG_DATA_HOME", ".local/share")?.join("grovekeeper/vault"),
            source: Source::Default,
        },
        metrics_enabled: true,
        metrics_gh: true,
        extra_setup_paths: Vec::new(),
        notices: Vec::new(),
    };
    match std::fs::metadata(&file) {
        Ok(meta) if meta.is_file() => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("{}: cannot read config", file.display()))?;
            let data: toml::Table = text
                .parse()
                .with_context(|| format!("{}: invalid TOML", file.display()))?;
            apply(&mut config, &data, &file)?;
        }
        Ok(_) => bail!("{}: config is not a regular file", file.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::symlink_metadata(&file).is_ok() {
                bail!("{}: config is not a regular file", file.display());
            }
        }
        Err(error) => bail!("{}: cannot read config: {error}", file.display()),
    }
    if let Some(raw) = std::env::var_os("GROVEKEEPER_MEMORY_VAULT").filter(|v| !v.is_empty()) {
        let raw = raw.to_string_lossy();
        config.memory_vault = Located {
            value: location(&raw, "GROVEKEEPER_MEMORY_VAULT")?,
            source: Source::Environment,
        };
    }
    Ok(config)
}

fn apply(config: &mut Config, data: &toml::Table, file: &Path) -> Result<()> {
    let at = |key: &str| format!("{}: {key}", file.display());
    for (section, value) in data {
        let entries = match section.as_str() {
            "paths" | "metrics" | "setup" => table(value, section, file)?,
            _ => {
                config.notices.push(format!("unknown key {section}"));
                continue;
            }
        };
        for (key, value) in entries {
            let name = format!("{section}.{key}");
            match name.as_str() {
                "paths.memory_vault" => {
                    let raw = value
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .with_context(|| format!("{}: must be a non-empty string", at(&name)))?;
                    config.memory_vault = Located {
                        value: location(raw, &at(&name))?,
                        source: Source::Config,
                    };
                }
                "metrics.enabled" => {
                    config.metrics_enabled = value
                        .as_bool()
                        .with_context(|| format!("{}: must be true or false", at(&name)))?
                }
                "metrics.gh" => {
                    config.metrics_gh = value
                        .as_bool()
                        .with_context(|| format!("{}: must be true or false", at(&name)))?
                }
                "setup.extra_paths" => {
                    let items = value
                        .as_array()
                        .with_context(|| format!("{}: must be a list of paths", at(&name)))?;
                    for item in items {
                        let raw = item
                            .as_str()
                            .with_context(|| format!("{}: must be a list of paths", at(&name)))?;
                        config.extra_setup_paths.push(location(raw, &at(&name))?);
                    }
                }
                _ => config.notices.push(format!("unknown key {name}")),
            }
        }
    }
    Ok(())
}

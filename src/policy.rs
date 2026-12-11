//! Repository consent. Everything is read from the common Git directory's own
//! config file without includes, so every worktree, harness and process of one
//! clone agrees. No graph or vault artifact is inspected.

use crate::git;
use anyhow::{Result, bail};
use serde::Serialize;
use std::fmt;
use std::path::{Path, PathBuf};

pub const MODE_KEY: &str = "grovekeeper.mode";
pub const GENERAL_MEMORY_KEY: &str = "grovekeeper.generalMemory";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Unconfigured,
    Off,
    Graph,
    Memory,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Mode> {
        match text {
            "off" => Some(Mode::Off),
            "graph" => Some(Mode::Graph),
            "memory" => Some(Mode::Memory),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Unconfigured => "unconfigured",
            Mode::Off => "off",
            Mode::Graph => "graph",
            Mode::Memory => "memory",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionMode {
    Default,
    Off,
}

impl SessionMode {
    /// The session mode from `GROVEKEEPER_SESSION`: `off` beats anything in-process.
    pub fn from_environment() -> Result<SessionMode> {
        match std::env::var("GROVEKEEPER_SESSION").as_deref() {
            Err(_) | Ok("") | Ok("default") => Ok(SessionMode::Default),
            Ok("off") => Ok(SessionMode::Off),
            Ok(_) => bail!("invalid GROVEKEEPER_SESSION; use off or default"),
        }
    }
}

/// A consent refusal; reported with error kind `denied`.
#[derive(Debug)]
pub struct Denied(pub String);

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Denied {}

#[derive(Clone, Debug, Serialize)]
pub struct Policy {
    pub state: Mode,
    pub saved_mode: Option<Mode>,
    pub effective_mode: Mode,
    pub worktree_root: PathBuf,
    pub general_memory: bool,
    pub reason: String,
    pub session: SessionMode,
    pub once: bool,
}

fn mode_of(entries: &[(String, Option<String>)]) -> Result<Option<Mode>> {
    let modes: Vec<Option<&str>> = entries
        .iter()
        .filter(|(key, _)| key == MODE_KEY)
        .map(|(_, value)| value.as_deref())
        .collect();
    Ok(match modes.as_slice() {
        [] => None,
        [first, rest @ ..] => match first.and_then(Mode::parse) {
            Some(mode) if rest.iter().all(|value| *value == *first) => Some(mode),
            _ => bail!("invalid or conflicting grovekeeper.mode; configure off, graph or memory"),
        },
    })
}

/// The saved mode of the clone whose common Git directory is `common`
/// (works when every worktree of it is gone).
pub fn saved_mode(common: &Path) -> Result<Option<Mode>> {
    mode_of(&git::config_entries(common, MODE_KEY_PATTERN)?)
}

const MODE_KEY_PATTERN: &str = r"^grovekeeper\.mode$";

/// The policy of the repository containing `path`. `session` is the in-process
/// session mode; `GROVEKEEPER_SESSION=off` overrides it. `once` records a
/// one-operation permission, honoured by `require_*` and never over a session off.
pub fn get(path: &Path, session: SessionMode, once: bool) -> Result<Policy> {
    let root = git::root(path)?;
    let common = git::common_dir(&root)?;
    let entries = git::config_entries(&common, r"^grovekeeper\.")?;
    let saved = mode_of(&entries)?;
    let general_memory = {
        let values: Vec<&Option<String>> = entries
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(GENERAL_MEMORY_KEY))
            .map(|(_, value)| value)
            .collect();
        match values.as_slice() {
            [] => false,
            [value] => matches!(
                value
                    .as_deref()
                    .unwrap_or("true")
                    .to_ascii_lowercase()
                    .as_str(),
                "true" | "yes" | "on" | "1"
            ),
            _ => false,
        }
    };

    let session = if SessionMode::from_environment()? == SessionMode::Off {
        SessionMode::Off
    } else {
        session
    };
    let (state, mut effective_mode, mut reason) = match saved {
        Some(mode) => (mode, mode, format!("repository mode is {}", mode.name())),
        None => (
            Mode::Unconfigured,
            Mode::Off,
            "grovekeeper is unconfigured; choose off, graph or memory before first use".to_string(),
        ),
    };
    if session == SessionMode::Off {
        effective_mode = Mode::Off;
        reason = "grovekeeper is disabled for this session".to_string();
    }
    Ok(Policy {
        state,
        saved_mode: saved,
        effective_mode,
        worktree_root: root,
        general_memory,
        reason,
        session,
        once,
    })
}

fn require(path: &Path, capability: Mode, session: SessionMode, once: bool) -> Result<Policy> {
    let mut policy = get(path, session, once)?;
    if policy.session == SessionMode::Off {
        return Err(Denied(policy.reason).into());
    }
    if once {
        policy.reason = format!(
            "one-operation permission for {}; saved preference unchanged",
            capability.name()
        );
        return Ok(policy);
    }
    let allowed = match capability {
        Mode::Graph => matches!(policy.effective_mode, Mode::Graph | Mode::Memory),
        _ => policy.effective_mode == Mode::Memory,
    };
    if !allowed {
        let reason = format!(
            "{}; {} requires an enabled repository mode or explicit --once/allow_once",
            policy.reason,
            capability.name()
        );
        return Err(Denied(reason).into());
    }
    Ok(policy)
}

/// Graph work needs mode `graph` or `memory`, or `once`.
pub fn require_graph(path: &Path, session: SessionMode, once: bool) -> Result<Policy> {
    require(path, Mode::Graph, session, once)
}

/// Memory work needs mode `memory`, or `once`.
pub fn require_memory(path: &Path, session: SessionMode, once: bool) -> Result<Policy> {
    require(path, Mode::Memory, session, once)
}

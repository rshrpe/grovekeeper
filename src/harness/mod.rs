//! The coding-agent harnesses grovekeeper knows: where each keeps its home,
//! rules file, skills and session files.

use crate::state;
use anyhow::Result;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Harness {
    pub name: &'static str,
    /// Present when the harness is installed.
    pub home_marker: PathBuf,
    pub rules_file: PathBuf,
    pub skill_dirs: Vec<PathBuf>,
    /// Directories holding the harness's own session files.
    pub session_roots: Vec<PathBuf>,
    /// Where the harness keeps its MCP servers (Claude Code's is written only
    /// through its own CLI).
    pub mcp_config: PathBuf,
    /// The JSON file holding its shell-command hooks, when it runs any.
    pub hook_config: Option<PathBuf>,
    pub has_session_start: bool,
    pub has_session_end: bool,
    /// A pre-tool hook that may add advisory context (the nudge).
    pub has_pre_tool: bool,
}

pub const NAMES: [&str; 4] = ["claude", "codex", "omp", "antigravity"];

pub fn all() -> Result<Vec<Harness>> {
    let home = state::home()?;
    let claude = home.join(".claude");
    let codex = home.join(".codex");
    let omp = home.join(".omp/agent");
    let codex_skills = codex.join("skills");
    Ok(vec![
        Harness {
            name: "claude",
            rules_file: claude.join("CLAUDE.md"),
            skill_dirs: vec![claude.join("skills")],
            session_roots: vec![claude.join("projects")],
            mcp_config: home.join(".claude.json"),
            hook_config: Some(claude.join("settings.json")),
            has_session_start: true,
            has_session_end: true,
            has_pre_tool: true,
            home_marker: claude,
        },
        Harness {
            name: "codex",
            rules_file: codex.join("AGENTS.md"),
            skill_dirs: if codex_skills.is_dir() {
                vec![codex_skills]
            } else {
                Vec::new()
            },
            session_roots: vec![codex.join("sessions")],
            mcp_config: codex.join("config.toml"),
            hook_config: Some(codex.join("hooks.json")),
            has_session_start: true,
            has_session_end: false,
            has_pre_tool: true,
            home_marker: codex,
        },
        Harness {
            name: "omp",
            rules_file: omp.join("RULES.md"),
            // OMP loads only the skill directories configured in its own settings.
            skill_dirs: Vec::new(),
            session_roots: vec![omp.join("sessions")],
            mcp_config: omp.join("mcp.json"),
            // OMP runs no shell-command hooks (only TypeScript extensions).
            hook_config: None,
            has_session_start: false,
            has_session_end: false,
            has_pre_tool: false,
            home_marker: omp,
        },
        Harness {
            name: "antigravity",
            home_marker: home.join(".gemini/antigravity-cli"),
            rules_file: home.join(".gemini/AGENTS.md"),
            skill_dirs: Vec::new(),
            session_roots: Vec::new(),
            mcp_config: home.join(".gemini/config/mcp_config.json"),
            hook_config: Some(home.join(".gemini/config/hooks.json")),
            has_session_start: true,
            has_session_end: false,
            // Its PreToolUse hooks must return a permission decision and cannot
            // add advisory context.
            has_pre_tool: false,
        },
    ])
}

pub mod nudge;
pub mod recall;

use crate::metrics::{self, CollectOpts, optout, store::Store};
use crate::policy::SessionMode;
use crate::{config, git, registry};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

/// What a hook may spend on metrics, from its entry.
const METRICS_BUDGET: Duration = Duration::from_millis(500);
/// Session files touched more recently than this are still being written.
const SKIP_RECENT: Duration = Duration::from_secs(5 * 60);
/// How long a hook waits for a lock held by another process before skipping its work.
pub const LOCK_WAIT: Duration = Duration::from_millis(50);
const STORE_BUSY: Duration = Duration::from_millis(100);
const PAYLOAD_WAIT: Duration = Duration::from_secs(1);
const PAYLOAD_LIMIT: usize = 1 << 20;

/// The hook payload on stdin: read until one JSON value is complete (the pipe
/// may stay open), give up after `PAYLOAD_WAIT`. Anything else is `None`.
pub fn read_payload() -> Option<Value> {
    let deadline = Instant::now() + PAYLOAD_WAIT;
    let mut data = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        if !data.is_empty() {
            match serde_json::Deserializer::from_slice(&data)
                .into_iter::<Value>()
                .next()
            {
                Some(Ok(value)) => return Some(value),
                // Incomplete so far: wait for more. Any other error is final.
                Some(Err(error)) if !error.is_eof() => return None,
                _ => {}
            }
        }
        let left = deadline.checked_duration_since(Instant::now())?;
        let mut poll = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis().min(1000) as i32) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if ready == 0 {
            continue;
        }
        // SAFETY: `chunk` is a valid writable buffer of the given length.
        let read = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
        if read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if read <= 0 || data.len() + read as usize > PAYLOAD_LIMIT {
            return None;
        }
        data.extend_from_slice(&chunk[..read as usize]);
    }
}

fn text<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The agent's working directory: Antigravity documents `cwd` as the agent's
/// directory (not the hook process's) and adds `workspacePaths`.
pub fn payload_cwd(payload: &Value) -> Option<PathBuf> {
    text(payload, "cwd")
        .or_else(|| {
            payload
                .get("workspacePaths")?
                .as_array()?
                .iter()
                .find_map(|p| p.as_str().filter(|s| !s.is_empty()))
        })
        .map(PathBuf::from)
}

fn session_off() -> bool {
    // An invalid value is treated as off: record and recall nothing.
    SessionMode::from_environment().map_or(true, |mode| mode == SessionMode::Off)
}

/// Opt the session out: by id, else for this worktree from now.
fn opt_out(payload: &Value, cwd: &Path) -> anyhow::Result<()> {
    match text(payload, "session_id") {
        Some(id) => optout::write_session(id),
        None => optout::Interval::start(&git::root(cwd)?).map(|_| ()),
    }
}

/// Collect within the hook's deadline. Quietly nothing when the database is
/// busy (the next run picks the work up).
fn collect(mut opts: CollectOpts, entered: Instant) -> anyhow::Result<()> {
    opts.deadline = Some(entered + METRICS_BUDGET);
    let mut store = match Store::open_within(STORE_BUSY) {
        Ok(store) => store,
        Err(error) if metrics::store::is_busy(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    match metrics::collect(&mut store, opts) {
        Ok(report) => metrics::warn_unreadable_markers(&report),
        Err(error) if metrics::store::is_busy(&error) => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

/// `session-start`: print the harness's response (recall, or its empty one),
/// then, unless `with_metrics` is false, record sessions that settled. Never fails.
pub fn session_start(harness: &str, with_recall: bool, with_metrics: bool) {
    let entered = Instant::now();
    let payload = read_payload().unwrap_or(Value::Null);
    let cwd = payload_cwd(&payload)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let off = session_off();
    let mut recalled = String::new();
    if off {
        if let Err(error) = opt_out(&payload, &cwd) {
            eprintln!("grovekeeper: cannot record the opt-out: {error:#}");
        }
    } else if with_recall {
        recalled = recall::session_context(&cwd);
    }
    if harness == "antigravity" {
        println!("{}", recall::antigravity_output(&recalled));
    } else if !recalled.is_empty() {
        println!("{recalled}");
    }
    use std::io::Write;
    let _ = std::io::stdout().flush();
    if off || !with_metrics || !config::load().is_ok_and(|config| config.metrics_enabled) {
        return;
    }
    if let Ok(root) = git::root(&cwd)
        && let Err(error) = registry::touch_within(&root, LOCK_WAIT)
    {
        eprintln!("grovekeeper: {error:#}");
    }
    let opts = CollectOpts {
        skip_recent: Some(SKIP_RECENT),
        ..CollectOpts::default()
    };
    if let Err(error) = collect(opts, entered) {
        eprintln!("grovekeeper: metrics collection failed: {error:#}");
    }
}

/// The payload's transcript, when it is a regular file under Claude's own
/// session directory (a payload must not point collection at other files).
fn claude_transcript(payload: &Value) -> Option<PathBuf> {
    let path = Path::new(text(payload, "transcript_path")?)
        .canonicalize()
        .ok()?;
    let claude = all().ok()?.into_iter().find(|h| h.name == "claude")?;
    let inside = claude
        .session_roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| path.starts_with(root));
    (inside && std::fs::metadata(&path).ok()?.is_file()).then_some(path)
}

/// `session-end` (Claude Code): record the transcript that just finished.
/// Prints nothing and never fails.
pub fn session_end() {
    let entered = Instant::now();
    let payload = read_payload().unwrap_or(Value::Null);
    if session_off() {
        let cwd = payload_cwd(&payload).unwrap_or_default();
        if let Err(error) = opt_out(&payload, &cwd) {
            eprintln!("grovekeeper: cannot record the opt-out: {error:#}");
        }
        return;
    }
    if !config::load().is_ok_and(|config| config.metrics_enabled) {
        return;
    }
    let Some(transcript) = claude_transcript(&payload) else {
        return;
    };
    let opts = CollectOpts {
        paths: Some(vec![transcript]),
        ..CollectOpts::default()
    };
    if let Err(error) = collect(opts, entered) {
        eprintln!("grovekeeper: metrics collection failed: {error:#}");
    }
}

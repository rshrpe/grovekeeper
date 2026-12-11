//! Pre-tool nudge: before a search (Grep, Glob, a shell command running
//! grep/rg/find/...) or a source-file Read, suggest the graph tools, only where
//! the repository allows graph use. Advisory only, never a permission decision.
//! Its per-session budget lives in `<state>/nudge/`, keyed by a hash of the
//! session id, outside the repository. Fail-open: any error means silence.

use crate::graph::{self, State, lang};
use crate::policy::{self, Mode, SessionMode};
use crate::{git, state};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Nudges per agent per session.
const CAP: u64 = 5;
/// After the agent used a graph tool, stay quiet this long.
const QUIET_SECONDS: f64 = 1800.0;
const GC_SECONDS: u64 = 86400;
const LOCK_WAIT: Duration = Duration::from_millis(200);
const SERVER: &str = "mcp__grovekeeper__";
const SEARCH_COMMANDS: [&str; 6] = ["grep", "egrep", "fgrep", "rg", "ag", "ack"];

fn plain(mode: &str, root: &Path) -> String {
    format!(
        "grovekeeper: graph use is allowed in this repository ({mode} mode). For structural \
         questions (where something is defined, its callers, dependencies, paths between symbols) \
         the grovekeeper graph tools such as query_graph, get_neighbors and shortest_path with \
         project_path \"{}\" may answer faster than searching files. A suggestion only: searching \
         and reading files directly is fine.",
        root.display()
    )
}

fn missing(mode: &str, root: &Path) -> String {
    format!(
        "grovekeeper: graph use is allowed in this repository ({mode} mode), but no graph has \
         been built for this worktree yet. The grovekeeper graph tools (query_graph with \
         project_path \"{}\") build one on first use, which can take a while on a large checkout. \
         Searching and reading files directly is fine.",
        root.display()
    )
}

fn stale(root: &Path, reason: &str) -> String {
    format!(
        "grovekeeper: this worktree's graph may be out of date ({reason}). The grovekeeper graph \
         tools (query_graph with project_path \"{}\") rebuild it before answering, which can \
         take a while. Searching and reading files directly is fine.",
        root.display()
    )
}

/// Whether a shell command executes a search tool (not merely mentions one).
fn runs_search(command: &str) -> bool {
    // Quoted text is data: blank it out, then split into simple commands.
    let mut plain = String::with_capacity(command.len());
    let mut quote = None;
    for c in command.chars() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => plain.push(' '),
            (None, c) => plain.push(c),
        }
    }
    plain
        .split(['|', ';', '&', '\n', '(', ')', '`', '{', '}'])
        .any(|segment| {
            command_of(&segment.split_whitespace().collect::<Vec<_>>()).is_some_and(|word| {
                let name = word.rsplit('/').next().unwrap_or(word);
                name == "find" || SEARCH_COMMANDS.contains(&name)
            })
        })
}

/// Wrappers that run the command after them, with the options that take a value.
fn wrapper_options(word: &str) -> Option<&'static [&'static str]> {
    Some(match word {
        "sudo" => &["-u", "-g", "-h", "-p", "-C", "-D", "-R", "-T", "-U"],
        "nice" => &["-n"],
        "ionice" => &["-c", "-n", "-p"],
        "env" => &["-u", "-C", "-S"],
        "time" => &["-f", "-o"],
        "timeout" => &["-s", "-k"],
        "xargs" => &["-n", "-I", "-L", "-P", "-s", "-d", "-E", "-a"],
        "nohup" | "command" | "exec" | "builtin" | "stdbuf" => &[],
        _ => return None,
    })
}

/// The program a simple command runs: its first word after variable
/// assignments and wrappers (`sudo -u x`, `nice -n 5`, `env A=B`, `timeout 5`).
fn command_of<'a>(words: &[&'a str]) -> Option<&'a str> {
    let mut words = words.iter().copied().peekable();
    while let Some(word) = words.next() {
        if word.contains('=') && !word.starts_with('-') {
            continue;
        }
        let Some(options) = wrapper_options(word) else {
            return Some(word);
        };
        while let Some(next) = words.peek() {
            let duration = word == "timeout" && next.starts_with(|c: char| c.is_ascii_digit());
            if !(next.starts_with('-') || duration) {
                break;
            }
            let option = words.next()?;
            // An option that takes a value as the next word (`-u root`, `-n 5`).
            if options.contains(&option) {
                words.next();
            }
        }
    }
    None
}

enum Candidate {
    Search,
    Read(PathBuf),
}

/// A search, or the source path of a Read; `None` otherwise. No Git, no I/O.
fn candidate(tool: &str, input: &Map<String, Value>, cwd: &str) -> Option<Candidate> {
    match tool {
        "Grep" | "Glob" => Some(Candidate::Search),
        "Bash" => input
            .get("command")
            .and_then(Value::as_str)
            .filter(|c| runs_search(c))
            .map(|_| Candidate::Search),
        "Read" => {
            let path = input.get("file_path")?.as_str().filter(|p| !p.is_empty())?;
            let extension = Path::new(path).extension()?.to_str()?;
            lang::EXTENSIONS
                .iter()
                .any(|(known, _)| *known == extension)
                .then(|| Candidate::Read(Path::new(cwd).join(path)))
        }
        _ => None,
    }
}

fn message(root: &Path, mode: Mode, read: Option<&Path>) -> String {
    let mode = mode.name();
    match graph::status_readonly(root) {
        Ok(status) => match status.state {
            State::Fresh => match read {
                Some(file) if status.changed.iter().any(|c| root.join(c) == file) => {
                    stale(root, "this file changed after it was built")
                }
                _ => plain(mode, root),
            },
            State::Missing => missing(mode, root),
            State::Stale => stale(root, &status.reason),
        },
        Err(_) => plain(mode, root),
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Exclusive, briefly-waited access to one agent's `{count, graph_used_at,
/// session_off}`; `change` edits it and returns a result.
fn with_state<T>(
    session: &str,
    agent: &str,
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T> {
    let directory = state::private_dir(state::state_dir()?.join("nudge"))?;
    let name = blake3::hash(format!("{session}\0{agent}").as_bytes()).to_hex();
    let path = directory.join(format!("{}.json", &name[..32]));
    let created = !path.exists();
    let mut file = open_state(&path).context("cannot open the nudge state")?;
    let deadline = Instant::now() + LOCK_WAIT;
    while file.try_lock().is_err() {
        if Instant::now() >= deadline {
            anyhow::bail!("nudge state is busy");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut text = String::new();
    File::read_to_string(&mut file, &mut text).ok();
    let mut value: Map<String, Value> = serde_json::from_str(&text).unwrap_or_default();
    let result = change(&mut value);
    file.rewind()?;
    file.set_len(0)?;
    file.write_all(&serde_json::to_vec(&value)?)?;
    drop(file);
    if created {
        collect_garbage(&directory);
    }
    Ok(result)
}

/// The counter file for reading and writing: `0600`, never through a link or a FIFO.
fn open_state(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn collect_garbage(directory: &Path) {
    let Some(cutoff) = SystemTime::now().checked_sub(Duration::from_secs(GC_SECONDS)) else {
        return;
    };
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        if entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|modified| modified < cutoff)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn respond_inner(payload: &Value, now: f64) -> Result<String> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    let (Some(tool), Some(cwd), Some(session)) =
        (text("tool_name"), text("cwd"), text("session_id"))
    else {
        return Ok(String::new());
    };
    let agent = match payload.get("agent_id") {
        None | Some(Value::Null) => "",
        Some(Value::String(agent)) => agent,
        Some(_) => return Ok(String::new()),
    };
    let empty = Map::new();
    let input = match payload.get("tool_input") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => return Ok(String::new()),
    };
    if session.is_empty() {
        return Ok(String::new());
    }
    if let Some(name) = tool.strip_prefix(SERVER) {
        // Observe grovekeeper calls: graph use quiets the nudge, session off
        // silences it (the hook cannot see the server's in-memory state).
        with_state(session, agent, |state| {
            let mode = input.get("mode").and_then(Value::as_str);
            if name == "knowledge_session" && matches!(mode, Some("off" | "default")) {
                state.insert("session_off".into(), (mode == Some("off")).into());
            } else if name != "knowledge_session" && !name.starts_with("memory_") {
                state.insert("graph_used_at".into(), now.into());
            }
        })?;
        return Ok(String::new());
    }
    let Some(candidate) = candidate(tool, input, cwd) else {
        return Ok(String::new());
    };
    let root = git::root(Path::new(cwd))?;
    let mode = policy::get(&root, SessionMode::Default, false)?.effective_mode;
    if !matches!(mode, Mode::Graph | Mode::Memory) {
        return Ok(String::new());
    }
    let read = match candidate {
        Candidate::Search => None,
        Candidate::Read(path) => {
            let path = path.canonicalize()?;
            if !path.starts_with(&root) || !path.is_file() {
                return Ok(String::new());
            }
            Some(path)
        }
    };
    let allowed = with_state(session, agent, |state| {
        let quiet = state.get("session_off") == Some(&Value::Bool(true))
            || state
                .get("graph_used_at")
                .and_then(Value::as_f64)
                .is_some_and(|at| now - at < QUIET_SECONDS);
        let count = state.get("count").and_then(Value::as_u64).unwrap_or(0);
        if quiet || count >= CAP {
            return false;
        }
        state.insert("count".into(), (count + 1).into());
        true
    })?;
    if !allowed {
        return Ok(String::new());
    }
    let context = message(&root, mode, read.as_deref());
    Ok(json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext": context}})
        .to_string())
}

/// Hook JSON to print for one PreToolUse payload, or "" for silence. Never fails.
pub fn respond(payload: &Value) -> String {
    respond_inner(payload, now()).unwrap_or_default()
}

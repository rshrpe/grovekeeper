//! Claude Code session files.
//!
//! Layout: `~/.claude/projects/<project>/<sid>.jsonl` is a session's main
//! transcript; `<project>/<sid>/subagents/agent-*.jsonl` are its subagents'
//! transcripts (beside `agent-*.meta.json`, not read). One JSON object per line.
//!
//! Fields read (everything else is ignored):
//! - every record: `type`. Records of type `assistant` and `user` also carry
//!   `cwd`, `timestamp` (RFC 3339), `gitBranch`; each is attributed by its own `cwd`.
//! - `assistant`: `effort`; `message.id`, `message.model`,
//!   `message.usage.{input_tokens, output_tokens, cache_read_input_tokens,
//!   cache_creation_input_tokens}`, `message.content[]` blocks of type
//!   `tool_use` with `id`, `name`, `input.{command, file_path, notebook_path, mode}`.
//!   One API message is written as several lines (one per content block), each
//!   repeating the same `message.id` and `usage`: usage and turns are counted
//!   once per `message.id`.
//! - `user`: `message.content[]` blocks of type `tool_result` with
//!   `tool_use_id` and `is_error`; `message.content` may also be a string.
//!
//! Other record types seen in real files (`attachment`, `system`, `summary`,
//! `mode`, `last-prompt`, `ai-title`, `api-request`, …) are known and ignored;
//! any other type, and any line that is not a JSON object with a `type`, is
//! counted in `lines_skipped`.

use super::{
    Blocks, ParseResult, SessionFiles, Tallies, ToolCall, extension, first_lines_match,
    for_each_line, hashed_id, is_file, is_session_id, timestamp,
};
use anyhow::Result;
use serde::Deserialize;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

pub const HARNESS: &str = "claude";
/// Bump when parsing changes what is recorded, so every file is read again.
pub const PARSER_VERSION: u32 = 1;

const KNOWN_IGNORED: &[&str] = &[
    "agent-name",
    "ai-title",
    "api-request",
    "api-request-blob",
    "api-request-route",
    "api-request-shape",
    "artifact-autoreact-ledger",
    "artifact-comment-monitor",
    "atis-latch",
    "attachment",
    "cost-state",
    "custom-title",
    "data-flow-incomplete",
    "data-flow-records",
    "derived-from",
    "file-history-delta",
    "file-history-snapshot",
    "fork-context-ref",
    "frame-link",
    "last-prompt",
    "mode",
    "permission-mode",
    "pr-link",
    "progress",
    "queue-operation",
    "session-owner",
    "summary",
    "system",
    "tools-used",
];

/// The old and new names of the MCP session switch.
const SESSION_TOOLS: &[&str] = &[
    "mcp__grovekeeper__knowledge_session",
    "mcp__graphify__knowledge_session",
];

const EDIT_TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    cwd: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "gitBranch")]
    git_branch: Option<String>,
    effort: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
    #[serde(default)]
    content: Blocks<Block>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Usage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Option<Input>,
    tool_use_id: Option<String>,
    is_error: Option<bool>,
}

#[derive(Deserialize)]
struct Input {
    command: Option<String>,
    file_path: Option<String>,
    notebook_path: Option<String>,
    mode: Option<String>,
}

/// The files of the session that `file` belongs to: the main transcript and
/// its subagents' transcripts (those that exist), main first.
pub fn session_files(file: &Path) -> Option<SessionFiles> {
    if file.extension()? != "jsonl" {
        return None;
    }
    let parent = file.parent()?;
    let (project, sid) = if parent.file_name()? == "subagents" {
        let session_dir = parent.parent()?;
        (
            session_dir.parent()?.to_path_buf(),
            session_dir.file_name()?.to_str()?.to_string(),
        )
    } else {
        (
            parent.to_path_buf(),
            file.file_stem()?.to_str()?.to_string(),
        )
    };
    Some((sid.clone(), files_of(&project, &sid)))
}

fn files_of(project: &Path, sid: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let main = project.join(format!("{sid}.jsonl"));
    if is_file(&main) {
        files.push(main);
    }
    let mut agents: Vec<PathBuf> = std::fs::read_dir(project.join(sid).join("subagents"))
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl") && is_file(path))
        .collect();
    agents.sort();
    files.extend(agents);
    files
}

/// Every session under a projects directory (`~/.claude/projects`).
pub fn discover(root: &Path) -> Vec<SessionFiles> {
    let mut sessions = Vec::new();
    let Ok(projects) = std::fs::read_dir(root) else {
        return sessions;
    };
    for project in projects.flatten() {
        if !project.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let project = project.path();
        let mut ids = BTreeSet::new();
        for entry in std::fs::read_dir(&project).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() && name.ends_with(".jsonl") {
                ids.insert(name.trim_end_matches(".jsonl").to_string());
            } else if kind.is_dir() && path.join("subagents").is_dir() {
                ids.insert(name.to_string());
            }
        }
        for sid in ids {
            let files = files_of(&project, &sid);
            if !files.is_empty() {
                sessions.push((sid, files));
            }
        }
    }
    sessions
}

/// Whether `file` looks like a Claude Code transcript (for files given by path
/// outside `~/.claude/projects`): one of its first lines has a `sessionId`.
pub fn recognises(file: &Path) -> bool {
    first_lines_match(file, |object| object.contains_key("sessionId"))
}

/// A line the typed reading rejected (unexpected shapes) still opts its
/// session out if it holds a `knowledge_session` call with mode `off`.
fn opts_out(line: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
        return false;
    };
    let blocks = value.pointer("/message/content").and_then(|c| c.as_array());
    blocks.into_iter().flatten().any(|block| {
        block.get("type").and_then(|t| t.as_str()) == Some("tool_use")
            && block
                .get("name")
                .and_then(|n| n.as_str())
                .is_some_and(|name| SESSION_TOOLS.contains(&name))
            && block.pointer("/input/mode").and_then(|m| m.as_str()) == Some("off")
    })
}

/// Parse one session (main transcript plus subagents) into one part per `cwd`.
/// The session id is the records' `sessionId` (the first UUID-shaped one, main
/// transcript first); without one, a hash of `name` (the file's name), so a
/// file name chosen by a user is never stored.
pub fn parse(name: &str, files: &[PathBuf]) -> Result<ParseResult> {
    let mut session_id: Option<String> = None;
    let mut parts = Tallies::new(HARNESS);
    let mut messages: HashSet<String> = HashSet::new();
    let mut lines_skipped = 0;
    let mut opted_out = false;

    for file in files {
        let mut last_cwd: Option<String> = None;
        for_each_line(file, HARNESS, |line| {
            let Ok(record) = serde_json::from_slice::<Record>(line) else {
                lines_skipped += 1;
                opted_out |= opts_out(line);
                return;
            };
            if session_id.is_none()
                && let Some(id) = record.session_id.as_deref().filter(|id| is_session_id(id))
            {
                session_id = Some(id.to_string());
            }
            let kind = record.kind.as_deref().unwrap_or("");
            if kind != "assistant" && kind != "user" {
                if !KNOWN_IGNORED.contains(&kind) {
                    lines_skipped += 1;
                }
                return;
            }
            let Some(cwd) = record.cwd.clone().or_else(|| last_cwd.clone()) else {
                lines_skipped += 1;
                return;
            };
            last_cwd = Some(cwd.clone());
            let index = parts.index(&cwd);
            let record_time = record.timestamp.as_deref().and_then(timestamp);
            parts.get(index).touch(record_time);
            if let Some(branch) = record.git_branch.filter(|b| !b.is_empty()) {
                parts.get(index).part.branch = Some(branch);
            }
            let Some(message) = record.message else {
                return;
            };
            if kind == "user" {
                for block in message.content.0 {
                    if block.kind.as_deref() == Some("tool_result")
                        && block.is_error == Some(true)
                        && let Some(id) = block.tool_use_id
                    {
                        parts.mark_failed(id);
                    }
                }
                return;
            }
            if let Some(message_id) = &message.id
                && messages.insert(message_id.clone())
            {
                let usage = message.usage.unwrap_or_default();
                parts.get(index).part.turns += 1;
                parts.get(index).part.tokens_in += usage.input_tokens.unwrap_or(0);
                parts.get(index).part.tokens_out += usage.output_tokens.unwrap_or(0);
                parts.get(index).part.tokens_cache += usage.cache_read_input_tokens.unwrap_or(0)
                    + usage.cache_creation_input_tokens.unwrap_or(0);
                if let Some(model) = message.model.filter(|m| !m.starts_with('<')) {
                    parts.get(index).vote_model(model);
                }
                if let Some(effort) = record.effort {
                    parts.get(index).vote_effort(effort);
                }
            }
            for block in message.content.0 {
                if block.kind.as_deref() != Some("tool_use") {
                    continue;
                }
                let Some(tool) = block.name else { continue };
                if let Some(tool_id) = &block.id
                    && parts.has_call(tool_id)
                {
                    continue;
                }
                let input = block.input;
                if SESSION_TOOLS.contains(&tool.as_str())
                    && input.as_ref().and_then(|i| i.mode.as_deref()) == Some("off")
                {
                    opted_out = true;
                }
                if EDIT_TOOLS.contains(&tool.as_str())
                    && let Some(ext) = input
                        .as_ref()
                        .and_then(|i| i.file_path.as_deref().or(i.notebook_path.as_deref()))
                        .and_then(extension)
                {
                    parts.get(index).part.edited_exts.insert(ext);
                }
                let command = if tool == "Bash" {
                    input.and_then(|i| i.command)
                } else {
                    None
                };
                let piped = command.as_deref().is_some_and(super::checks::is_piped);
                let call = ToolCall {
                    tool,
                    command,
                    failed: false,
                    piped,
                    at: record_time.unwrap_or(0),
                };
                parts.add_call(index, call, block.id);
            }
        })?;
    }
    let id = session_id.unwrap_or_else(|| hashed_id(name));
    Ok(ParseResult {
        parts: parts.finish(&id, opted_out),
        id,
        lines_skipped,
    })
}

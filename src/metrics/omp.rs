//! OMP session files.
//!
//! Layout: `~/.omp/agent/sessions/<project>/<time>_<id>.jsonl` is a session's
//! main file; the files of its subagents are the `.jsonl` files anywhere under
//! `<project>/<time>_<id>/` (each with its own header). One JSON object per line.
//!
//! Fields read (everything else is ignored):
//! - `session` (the header, first or near it): `id`, `cwd`. Each file is
//!   attributed by its own header's `cwd`; the session id is the first
//!   UUID-shaped header id, main file first (never the file name).
//! - `thinking_level_change`: `thinkingLevel`, the effort in force (per file)
//!   for the assistant messages after it; it makes no part of its own.
//! - `message` with `message.role == "assistant"`: `id` (the record's, counted
//!   once per id), `timestamp` (RFC 3339), `message.model`,
//!   `message.usage.{input, output, cacheRead, cacheWrite}` (`input` excludes
//!   the cache tokens; `totalTokens` is their sum; per message, not cumulative),
//!   `message.content[]` blocks of type `toolCall` with `id`, `name`,
//!   `arguments.{command, path, input}`. Tools: `bash` (`command`), `write`
//!   (`path`), `edit` (`input` is a patch whose file lines start with `§`).
//! - `message` with role `toolResult`: `toolCallId`, `isError`.
//!
//! Known and ignored record types: `model_change`, `custom_message`,
//! `service_tier_change`, `custom`, `session_init`, `mcp_tool_selection`,
//! `compaction`, `title`, `title_change`, `credential_pin`, `ttsr_injection`,
//! `reset_boundary`, `branch_summary`, `model_usage` (side calls such as titles,
//! not turns), `call`, `change`, `commit`; and messages of role `user`,
//! `developer`, `custom`. Any other type, and any line that is not a JSON object
//! of the expected shape, is counted in `lines_skipped`.
//!
//! MCP tools are named `mcp__<server>_<tool>` (one underscore between server
//! and tool). Opt-out: a call of `knowledge_session` on server `grovekeeper` or
//! `graphify` with `arguments.mode == "off"`, found even on lines the typed
//! reading rejects; the `mcp__<server>__<tool>` spelling is read too.

use super::{
    Blocks, ParseResult, SessionFiles, Tallies, ToolCall, extension, first_lines_match,
    for_each_line, hashed_id, is_file, is_session_id, jsonl_files, timestamp,
};
use anyhow::Result;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

pub const HARNESS: &str = "omp";
/// Bump when parsing changes what is recorded, so every file is read again.
pub const PARSER_VERSION: u32 = 2;

const KNOWN_IGNORED: &[&str] = &[
    "branch_summary",
    "call",
    "change",
    "commit",
    "compaction",
    "credential_pin",
    "custom",
    "custom_message",
    "mcp_tool_selection",
    "model_change",
    "model_usage",
    "reset_boundary",
    "service_tier_change",
    "session_init",
    "title",
    "title_change",
    "ttsr_injection",
];

const IGNORED_ROLES: &[&str] = &["user", "developer", "custom"];

const SESSION_TOOLS: &[&str] = &[
    "mcp__grovekeeper_knowledge_session",
    "mcp__graphify_knowledge_session",
    "mcp__grovekeeper__knowledge_session",
    "mcp__graphify__knowledge_session",
];

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    timestamp: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "thinkingLevel")]
    thinking_level: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
    #[serde(default)]
    content: Blocks<Block>,
    #[serde(rename = "toolCallId")]
    tool_call_id: Option<String>,
    #[serde(rename = "isError")]
    is_error: Option<bool>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Usage {
    input: Option<u64>,
    output: Option<u64>,
    #[serde(rename = "cacheRead")]
    cache_read: Option<u64>,
    #[serde(rename = "cacheWrite")]
    cache_write: Option<u64>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
    arguments: Option<Arguments>,
}

#[derive(Deserialize)]
struct Arguments {
    command: Option<Value>,
    path: Option<Value>,
    input: Option<Value>,
    mode: Option<Value>,
}

/// `<time>_<id>`: the name of a session's main file (without extension) and directory.
fn is_session_stem(name: &str) -> bool {
    name.split_once('_').is_some_and(|(time, id)| {
        time.starts_with(|c: char| c.is_ascii_digit()) && is_session_id(id)
    })
}

fn stem_of(name: &str) -> &str {
    name.strip_suffix(".jsonl").unwrap_or(name)
}

/// The main file (if it exists) and the subagent files of one session.
fn files_of(project: &Path, stem: &str) -> Vec<PathBuf> {
    let main = project.join(format!("{stem}.jsonl"));
    let mut files = Vec::new();
    if is_file(&main) {
        files.push(main);
    }
    files.extend(jsonl_files(&project.join(stem), &|_| true));
    files
}

/// The files of the session that `file` belongs to, main first: the outermost
/// path component named `<time>_<id>` decides.
pub fn session_files(file: &Path) -> Option<SessionFiles> {
    if file.extension()? != "jsonl" {
        return None;
    }
    let (project, stem) = file
        .ancestors()
        .filter_map(|path| {
            let name = stem_of(path.file_name()?.to_str()?);
            let parent = path.parent()?;
            is_session_stem(name).then_some((parent, name))
        })
        .last()?;
    Some((stem.to_string(), files_of(project, stem)))
}

/// Every session under the sessions directory (`~/.omp/agent/sessions`).
pub fn discover(root: &Path) -> Vec<SessionFiles> {
    let mut sessions = Vec::new();
    for project in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if !project.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let project = project.path();
        let mut stems = BTreeSet::new();
        for entry in std::fs::read_dir(&project).into_iter().flatten().flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let stem = stem_of(&name);
            if is_session_stem(stem)
                && (kind.is_dir() || (kind.is_file() && name.ends_with(".jsonl")))
            {
                stems.insert(stem.to_string());
            }
        }
        for stem in stems {
            let files = files_of(&project, &stem);
            if !files.is_empty() {
                sessions.push((stem, files));
            }
        }
    }
    sessions
}

/// Whether `file` looks like an OMP session file: one of its first lines is a
/// `session` header with a `cwd`.
pub fn recognises(file: &Path) -> bool {
    first_lines_match(file, |object| {
        object.get("type").and_then(|t| t.as_str()) == Some("session") && object.contains_key("cwd")
    })
}

fn is_off(arguments: &Option<Arguments>) -> bool {
    arguments
        .as_ref()
        .and_then(|a| a.mode.as_ref())
        .is_some_and(|mode| mode == "off")
}

/// A line the typed reading rejected (unexpected shapes) still opts its
/// session out if it holds a `knowledge_session` call with mode `off`.
fn opts_out(line: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return false;
    };
    let blocks = value.pointer("/message/content").and_then(|c| c.as_array());
    blocks.into_iter().flatten().any(|block| {
        block.get("type").and_then(|t| t.as_str()) == Some("toolCall")
            && block
                .get("name")
                .and_then(|n| n.as_str())
                .is_some_and(|name| SESSION_TOOLS.contains(&name))
            && block.pointer("/arguments/mode").and_then(|m| m.as_str()) == Some("off")
    })
}

/// The files an `edit` patch names: its lines starting with `§`.
fn patch_paths(patch: &str) -> impl Iterator<Item = &str> {
    patch
        .lines()
        .filter_map(|line| line.strip_prefix('§'))
        .map(str::trim)
}

/// Parse one session (main file plus subagents) into one part per `cwd`.
pub fn parse(name: &str, files: &[PathBuf]) -> Result<ParseResult> {
    let mut session_id: Option<String> = None;
    let mut parts = Tallies::new(HARNESS);
    let mut messages: HashSet<String> = HashSet::new();
    let mut lines_skipped = 0;
    let mut opted_out = false;

    for file in files {
        let mut cwd: Option<String> = None;
        let mut effort: Option<String> = None;
        for_each_line(file, HARNESS, |line| {
            let Ok(record) = serde_json::from_slice::<Record>(line) else {
                lines_skipped += 1;
                opted_out |= opts_out(line);
                return;
            };
            let kind = record.kind.as_deref().unwrap_or("");
            if kind == "session" {
                if session_id.is_none()
                    && let Some(id) = record.id.as_deref().filter(|id| is_session_id(id))
                {
                    session_id = Some(id.to_string());
                }
                cwd = cwd.take().or(record.cwd);
                return;
            }
            if kind != "message" && kind != "thinking_level_change" {
                if !KNOWN_IGNORED.contains(&kind) {
                    lines_skipped += 1;
                }
                return;
            }
            if kind == "thinking_level_change" {
                // The level in force for the messages that follow in this file.
                effort = record.thinking_level;
                return;
            }
            let Some(cwd) = &cwd else {
                lines_skipped += 1;
                return;
            };
            let index = parts.index(cwd);
            let record_time = record.timestamp.as_deref().and_then(timestamp);
            let Some(message) = record.message else {
                return;
            };
            parts.get(index).touch(record_time);
            match message.role.as_deref() {
                Some("toolResult") => {
                    if message.is_error == Some(true)
                        && let Some(id) = message.tool_call_id
                    {
                        parts.mark_failed(id);
                    }
                    return;
                }
                Some("assistant") => {}
                Some(role) if IGNORED_ROLES.contains(&role) => return,
                _ => {
                    lines_skipped += 1;
                    return;
                }
            }
            if let Some(message_id) = &record.id
                && messages.insert(message_id.clone())
            {
                let usage = message.usage.unwrap_or_default();
                let tally = parts.get(index);
                tally.part.turns += 1;
                tally.part.tokens_in += usage.input.unwrap_or(0);
                tally.part.tokens_out += usage.output.unwrap_or(0);
                tally.part.tokens_cache +=
                    usage.cache_read.unwrap_or(0) + usage.cache_write.unwrap_or(0);
                if let Some(model) = message.model {
                    tally.vote_model(model);
                }
                if let Some(effort) = &effort {
                    tally.vote_effort(effort.clone());
                }
            }
            for block in message.content.0 {
                if block.kind.as_deref() != Some("toolCall") {
                    continue;
                }
                let Some(tool) = block.name else { continue };
                if let Some(tool_id) = &block.id
                    && parts.has_call(tool_id)
                {
                    continue;
                }
                if SESSION_TOOLS.contains(&tool.as_str()) && is_off(&block.arguments) {
                    opted_out = true;
                }
                let text = |value: Option<Value>| match value {
                    Some(Value::String(text)) => Some(text),
                    _ => None,
                };
                let (command, path, patch) = match block.arguments {
                    Some(a) => (text(a.command), text(a.path), text(a.input)),
                    None => (None, None, None),
                };
                match tool.as_str() {
                    "write" => parts
                        .get(index)
                        .part
                        .edited_exts
                        .extend(path.as_deref().and_then(extension)),
                    "edit" => parts.get(index).part.edited_exts.extend(
                        patch
                            .iter()
                            .flat_map(|p| patch_paths(p))
                            .filter_map(extension),
                    ),
                    _ => {}
                }
                let command = if tool == "bash" { command } else { None };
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

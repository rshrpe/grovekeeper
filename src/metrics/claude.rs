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

use super::{ParseResult, SessionFiles, SessionPart, ToolCall};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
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
    content: Blocks,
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

/// `message.content`: a list of blocks, or a plain string (read as no blocks).
#[derive(Default)]
struct Blocks(Vec<Block>);

impl<'de> Deserialize<'de> for Blocks {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Blocks;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string or a list of content blocks")
            }
            fn visit_str<E>(self, _: &str) -> Result<Blocks, E> {
                Ok(Blocks::default())
            }
            fn visit_unit<E>(self) -> Result<Blocks, E> {
                Ok(Blocks::default())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Blocks, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element()? {
                    blocks.push(block);
                }
                Ok(Blocks(blocks))
            }
        }
        d.deserialize_any(Visitor)
    }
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

fn is_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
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
    let Ok(handle) = crate::state::open_regular(file, false) else {
        return false;
    };
    BufReader::new(handle)
        .split(b'\n')
        .take(5)
        .map_while(Result::ok)
        .any(|line| {
            serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&line)
                .is_ok_and(|object| object.contains_key("sessionId"))
        })
}

#[derive(Default)]
struct Part {
    part: SessionPart,
    models: HashMap<String, u64>,
    efforts: HashMap<String, u64>,
}

fn timestamp(text: &str) -> Option<i64> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp())
}

fn extension(path: &str) -> Option<String> {
    let ext = Path::new(path).extension()?.to_str()?;
    (!ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

/// A shell command whose output goes through a pipe (`|`, not `||`).
pub fn is_piped(command: &str) -> bool {
    let bytes = command.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| {
        b == b'|' && bytes.get(i + 1) != Some(&b'|') && (i == 0 || bytes[i - 1] != b'|')
    })
}

fn most_common(counts: HashMap<String, u64>) -> Option<String> {
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(name, _)| name)
}

/// A Claude Code session id: a UUID in its usual text form.
fn is_session_id(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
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
    let mut parts: Vec<Part> = Vec::new();
    let mut by_cwd: HashMap<String, usize> = HashMap::new();
    let mut messages: HashSet<String> = HashSet::new();
    let mut tool_ids: HashMap<String, (usize, usize)> = HashMap::new();
    let mut failed: HashSet<String> = HashSet::new();
    let mut lines_skipped = 0;
    let mut opted_out = false;

    for file in files {
        let handle = crate::state::open_regular(file, false)
            .with_context(|| format!("cannot read a {HARNESS} session file"))?;
        let mut last_cwd: Option<String> = None;
        for line in BufReader::new(handle).split(b'\n') {
            let line = line.context("cannot read a session file")?;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(record) = serde_json::from_slice::<Record>(&line) else {
                lines_skipped += 1;
                opted_out |= opts_out(&line);
                continue;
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
                continue;
            }
            let Some(cwd) = record.cwd.clone().or_else(|| last_cwd.clone()) else {
                lines_skipped += 1;
                continue;
            };
            last_cwd = Some(cwd.clone());
            let index = *by_cwd.entry(cwd.clone()).or_insert_with(|| {
                parts.push(Part {
                    part: SessionPart {
                        harness: HARNESS,
                        cwd: PathBuf::from(&cwd),
                        started: i64::MAX,
                        ended: i64::MIN,
                        ..SessionPart::default()
                    },
                    ..Part::default()
                });
                parts.len() - 1
            });
            let part = &mut parts[index];
            if let Some(time) = record.timestamp.as_deref().and_then(timestamp) {
                part.part.started = part.part.started.min(time);
                part.part.ended = part.part.ended.max(time);
            }
            if let Some(branch) = record.git_branch.filter(|b| !b.is_empty()) {
                part.part.branch = Some(branch);
            }
            let Some(message) = record.message else {
                continue;
            };
            if kind == "user" {
                for block in message.content.0 {
                    if block.kind.as_deref() == Some("tool_result")
                        && block.is_error == Some(true)
                        && let Some(id) = block.tool_use_id
                    {
                        failed.insert(id);
                    }
                }
                continue;
            }
            if let Some(message_id) = &message.id
                && messages.insert(message_id.clone())
            {
                let usage = message.usage.unwrap_or_default();
                part.part.turns += 1;
                part.part.tokens_in += usage.input_tokens.unwrap_or(0);
                part.part.tokens_out += usage.output_tokens.unwrap_or(0);
                part.part.tokens_cache += usage.cache_read_input_tokens.unwrap_or(0)
                    + usage.cache_creation_input_tokens.unwrap_or(0);
                if let Some(model) = message.model.filter(|m| !m.starts_with('<')) {
                    *part.models.entry(model).or_default() += 1;
                }
                if let Some(effort) = record.effort {
                    *part.efforts.entry(effort).or_default() += 1;
                }
            }
            for block in message.content.0 {
                if block.kind.as_deref() != Some("tool_use") {
                    continue;
                }
                let Some(tool) = block.name else { continue };
                if let Some(tool_id) = &block.id
                    && tool_ids.contains_key(tool_id)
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
                    part.part.edited_exts.insert(ext);
                }
                let command = if tool == "Bash" {
                    input.and_then(|i| i.command)
                } else {
                    None
                };
                let piped = command.as_deref().is_some_and(is_piped);
                if let Some(tool_id) = block.id {
                    tool_ids.insert(tool_id, (index, part.part.tool_calls.len()));
                }
                part.part.tool_calls.push(ToolCall {
                    tool,
                    command,
                    failed: false,
                    piped,
                });
            }
        }
    }
    for id in failed {
        if let Some(&(part, call)) = tool_ids.get(&id) {
            parts[part].part.tool_calls[call].failed = true;
        }
    }
    let id =
        session_id.unwrap_or_else(|| format!("h{}", &blake3::hash(name.as_bytes()).to_hex()[..32]));
    let parts = parts
        .into_iter()
        .map(|mut part| {
            part.part.id = id.clone();
            part.part.model = most_common(part.models);
            part.part.effort = most_common(part.efforts);
            part.part.opted_out = opted_out;
            if part.part.started > part.part.ended {
                (part.part.started, part.part.ended) = (0, 0);
            }
            part.part
        })
        .collect();
    Ok(ParseResult {
        id,
        parts,
        lines_skipped,
    })
}

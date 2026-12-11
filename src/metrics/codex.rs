//! Codex session files.
//!
//! Layout: `~/.codex/sessions/<yyyy>/<mm>/<dd>/rollout-<time>-<id>.jsonl`, one
//! session per file, one JSON object per line: `{timestamp, type, payload}`.
//!
//! Fields read (everything else is ignored):
//! - `session_meta`: `payload.{id, cwd, git.branch}`. The id is the session id
//!   when UUID-shaped (never the file name).
//! - `turn_context` (one per turn): `payload.{cwd, model,
//!   collaboration_mode.settings.reasoning_effort}`. A turn's working directory
//!   is the part its records belong to; until one is seen, `session_meta`'s.
//! - `event_msg` with `payload.type == "token_count"`:
//!   `payload.info.total_token_usage.{input_tokens, cached_input_tokens,
//!   cache_write_input_tokens, output_tokens}`. These totals are CUMULATIVE for
//!   the session (`last_token_usage` is the latest call alone, not read), and the
//!   same event may repeat. Each event adds the increase over the previous one
//!   to the current part, and a turn is counted only when the totals grew, so a
//!   repeat counts nothing. A total that falls (a reset) is taken as new usage.
//!   `input_tokens` includes the cached tokens: `tokens_in` is the rest, and
//!   `tokens_cache` is cached plus cache-write tokens.
//! - `event_msg` with `payload.type == "item_completed"`, `payload.item`
//!   (counted once per `item.id`): `CommandExecution` (`command[]`,
//!   `exit_code`; run as `bash -lc <command>`), `McpToolCall` (`server`, `tool`,
//!   `arguments.mode`, `result.isError`, `status`) and `FileChange` (`changes`,
//!   keyed by path; `status`). Other item types are not tool calls.
//!
//! Known and ignored record types: `response_item`, `token_usage_record`,
//! `world_state`, `compacted`. Any other type, and any line that is not a JSON
//! object of the expected shape, is counted in `lines_skipped`.
//!
//! Opt-out: a `knowledge_session` call on server `grovekeeper` or `graphify`
//! with mode `off`, as a completed `McpToolCall` item, an `mcp_tool_call_end`
//! event (`payload.invocation.{server, tool, arguments}`) or a `response_item`
//! `function_call` (`name` `mcp__<server>__knowledge_session`, `arguments` a
//! JSON string). Found on the raw line, so unexpected shapes count too.
//! Parts carry `session_meta`'s branch only for its own `cwd`.

use super::{
    ParseResult, SessionFiles, Tallies, ToolCall, extension, first_lines_match, for_each_line,
    hashed_id, is_session_id, jsonl_files, timestamp,
};
use anyhow::Result;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub const HARNESS: &str = "codex";
/// Bump when parsing changes what is recorded, so every file is read again.
pub const PARSER_VERSION: u32 = 2;

const KNOWN_IGNORED: &[&str] = &[
    "compacted",
    "response_item",
    "token_usage_record",
    "world_state",
];

/// The old and new server names of the MCP session switch.
const SESSION_SERVERS: &[&str] = &["grovekeeper", "graphify"];

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    payload: Option<Payload>,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    cwd: Option<String>,
    git: Option<Git>,
    model: Option<String>,
    collaboration_mode: Option<Mode>,
    info: Option<Info>,
    item: Option<Item>,
}

#[derive(Deserialize)]
struct Git {
    branch: Option<String>,
}

#[derive(Deserialize)]
struct Mode {
    settings: Option<Settings>,
}

#[derive(Deserialize)]
struct Settings {
    reasoning_effort: Option<String>,
}

#[derive(Deserialize)]
struct Info {
    total_token_usage: Option<Usage>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Usage {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl Usage {
    /// The raw cumulative counts: (input, cached, cache write, output).
    fn raw(self) -> [u64; 4] {
        [
            self.input_tokens.unwrap_or(0),
            self.cached_input_tokens.unwrap_or(0),
            self.cache_write_input_tokens.unwrap_or(0),
            self.output_tokens.unwrap_or(0),
        ]
    }
}

/// (new input, output, cache) of raw counts: input includes the cache.
fn split([input, cached, write, output]: [u64; 4]) -> (u64, u64, u64) {
    let cache = cached + write;
    (input.saturating_sub(cache), output, cache)
}

/// What a new cumulative total adds to the previous one: nothing for a repeat,
/// all of it when any count fell (a reset).
fn increase(now: [u64; 4], before: [u64; 4]) -> (u64, u64, u64) {
    if now == before {
        return (0, 0, 0);
    }
    if now.iter().zip(before).any(|(n, b)| *n < b) {
        return split(now);
    }
    let (n, b) = (split(now), split(before));
    (
        n.0.saturating_sub(b.0),
        n.1.saturating_sub(b.1),
        n.2.saturating_sub(b.2),
    )
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    command: Option<Command>,
    exit_code: Option<i64>,
    status: Option<String>,
    server: Option<String>,
    tool: Option<String>,
    result: Option<ItemResult>,
    changes: Option<BTreeMap<String, IgnoredAny>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Command {
    List(Vec<String>),
    Text(String),
}

impl Command {
    /// The shell command line: `bash -lc <line>` is read as `<line>`.
    fn line(self) -> String {
        match self {
            Command::Text(line) => line,
            Command::List(parts) => match parts.as_slice() {
                [_, flag, line] if flag == "-lc" || flag == "-c" => line.clone(),
                _ => parts.join(" "),
            },
        }
    }
}

#[derive(Deserialize)]
struct ItemResult {
    #[serde(rename = "isError")]
    is_error: Option<bool>,
}

fn is_rollout(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-"))
}

/// A session is one rollout file.
pub fn session_files(file: &Path) -> Option<SessionFiles> {
    if !is_rollout(file) || !super::is_file(file) {
        return None;
    }
    Some((
        file.file_stem()?.to_str()?.to_string(),
        vec![file.to_path_buf()],
    ))
}

/// Every rollout under the sessions directory (`~/.codex/sessions`).
pub fn discover(root: &Path) -> Vec<SessionFiles> {
    jsonl_files(root, &is_rollout)
        .into_iter()
        .filter_map(|file| session_files(&file))
        .collect()
}

/// Whether `file` looks like a Codex rollout: one of its first lines is a `session_meta`.
pub fn recognises(file: &Path) -> bool {
    first_lines_match(file, |object| {
        object.get("type").and_then(|t| t.as_str()) == Some("session_meta")
    })
}

/// Whether a call's arguments (an object, or a JSON string of one) set mode `off`.
fn mode_off(arguments: Option<&serde_json::Value>) -> bool {
    let parsed;
    let arguments = match arguments {
        Some(serde_json::Value::String(text)) => {
            parsed = serde_json::from_str::<serde_json::Value>(text).ok();
            parsed.as_ref()
        }
        other => other,
    };
    arguments
        .and_then(|a| a.get("mode"))
        .and_then(|m| m.as_str())
        == Some("off")
}

/// Whether a line holds a `knowledge_session` call with mode `off`, read from
/// the raw JSON so unexpected shapes still count: a completed `McpToolCall`
/// item, an `mcp_tool_call_end` event (`payload.invocation`), or a
/// `response_item` `function_call` named `mcp__<server>__knowledge_session` or
/// `<server>__knowledge_session` (`arguments` is a JSON string).
fn opts_out(line: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
        return false;
    };
    let text = |pointer: &str| value.pointer(pointer).and_then(|v| v.as_str());
    let named =
        |server: &str, tool: &str| tool == "knowledge_session" && SESSION_SERVERS.contains(&server);
    let item = text("/payload/item/type") == Some("McpToolCall")
        && named(
            text("/payload/item/server").unwrap_or(""),
            text("/payload/item/tool").unwrap_or(""),
        )
        && mode_off(value.pointer("/payload/item/arguments"));
    let invocation = named(
        text("/payload/invocation/server").unwrap_or(""),
        text("/payload/invocation/tool").unwrap_or(""),
    ) && mode_off(value.pointer("/payload/invocation/arguments"));
    let function_call = text("/payload/type") == Some("function_call")
        && text("/payload/name").is_some_and(|name| {
            let name = name.strip_prefix("mcp__").unwrap_or(name);
            name.split_once("__")
                .is_some_and(|(server, tool)| named(server, tool))
        })
        && mode_off(value.pointer("/payload/arguments"));
    item || invocation || function_call
}

/// Parse one rollout into one part per working directory.
pub fn parse(name: &str, files: &[PathBuf]) -> Result<ParseResult> {
    let mut session_id: Option<String> = None;
    let mut parts = Tallies::new(HARNESS);
    let mut items: HashSet<String> = HashSet::new();
    let mut lines_skipped = 0;
    let mut opted_out = false;

    for file in files {
        let mut cwd: Option<String> = None;
        let mut meta_cwd: Option<String> = None;
        let mut branch: Option<String> = None;
        let mut before = [0u64; 4];
        for_each_line(file, HARNESS, |line| {
            if line.windows(17).any(|w| w == b"knowledge_session") {
                opted_out |= opts_out(line);
            }
            let Ok(record) = serde_json::from_slice::<Record>(line) else {
                lines_skipped += 1;
                return;
            };
            let kind = record.kind.as_deref().unwrap_or("");
            let payload = match (kind, record.payload) {
                ("session_meta" | "turn_context" | "event_msg", Some(payload)) => payload,
                (kind, _) => {
                    if !KNOWN_IGNORED.contains(&kind) {
                        lines_skipped += 1;
                    }
                    return;
                }
            };
            let time = record.timestamp.as_deref().and_then(timestamp);
            match kind {
                "session_meta" => {
                    if session_id.is_none()
                        && let Some(id) = payload.id.as_deref().filter(|id| is_session_id(id))
                    {
                        session_id = Some(id.to_string());
                    }
                    cwd = cwd.take().or(payload.cwd.clone());
                    meta_cwd = payload.cwd;
                    branch = payload.git.and_then(|g| g.branch).filter(|b| !b.is_empty());
                }
                "turn_context" => {
                    if payload.cwd.is_some() {
                        cwd = payload.cwd;
                    }
                    let Some(cwd) = &cwd else {
                        lines_skipped += 1;
                        return;
                    };
                    let tally = parts.get_by_cwd(cwd);
                    tally.touch(time);
                    if let Some(model) = payload.model {
                        tally.vote_model(model);
                    }
                    if let Some(effort) = payload
                        .collaboration_mode
                        .and_then(|m| m.settings)
                        .and_then(|s| s.reasoning_effort)
                    {
                        tally.vote_effort(effort);
                    }
                }
                _ => {
                    let Some(cwd) = &cwd else {
                        lines_skipped += 1;
                        return;
                    };
                    let tally = parts.get_by_cwd(cwd);
                    tally.touch(time);
                    // The branch belongs to the directory the session started in.
                    if meta_cwd.as_ref() == Some(cwd) {
                        tally.part.branch = branch.clone();
                    }
                    match payload.kind.as_deref() {
                        Some("token_count") => {
                            let Some(usage) = payload.info.and_then(|i| i.total_token_usage) else {
                                return;
                            };
                            let now = usage.raw();
                            let (new_in, new_out, new_cache) = increase(now, before);
                            before = now;
                            if new_in + new_out + new_cache > 0 {
                                tally.part.turns += 1;
                                tally.part.tokens_in += new_in;
                                tally.part.tokens_out += new_out;
                                tally.part.tokens_cache += new_cache;
                            }
                        }
                        Some("item_completed") => {
                            let Some(item) = payload.item else { return };
                            if let Some(id) = &item.id
                                && !items.insert(id.clone())
                            {
                                return;
                            }
                            let at = time.unwrap_or(0);
                            match item.kind.as_deref() {
                                Some("CommandExecution") => {
                                    let command = item.command.map(Command::line);
                                    let piped =
                                        command.as_deref().is_some_and(super::checks::is_piped);
                                    tally.part.tool_calls.push(ToolCall {
                                        tool: "shell".into(),
                                        command,
                                        failed: match item.exit_code {
                                            Some(code) => code != 0,
                                            None => matches!(
                                                item.status.as_deref(),
                                                Some("failed" | "declined")
                                            ),
                                        },
                                        piped,
                                        at,
                                    });
                                }
                                Some("McpToolCall") => {
                                    let (Some(server), Some(tool)) = (item.server, item.tool)
                                    else {
                                        return;
                                    };
                                    tally.part.tool_calls.push(ToolCall {
                                        tool: format!("mcp__{server}__{tool}"),
                                        failed: item.result.and_then(|r| r.is_error) == Some(true)
                                            || item.status.as_deref() == Some("failed"),
                                        at,
                                        ..ToolCall::default()
                                    });
                                }
                                Some("FileChange") => {
                                    tally.part.edited_exts.extend(
                                        item.changes
                                            .iter()
                                            .flat_map(|c| c.keys())
                                            .filter_map(|p| extension(p)),
                                    );
                                    tally.part.tool_calls.push(ToolCall {
                                        tool: "file_change".into(),
                                        failed: item.status.as_deref() == Some("failed"),
                                        at,
                                        ..ToolCall::default()
                                    });
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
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

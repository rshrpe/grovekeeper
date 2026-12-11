//! `grovekeeper install`: the skill, a rules block, the MCP registration and the
//! hook entries in each harness's user configuration.
//!
//! Every edit is limited to grovekeeper's own marker block, server entry and
//! hook handlers, and the whole run is planned before anything is written, so a
//! file that cannot be edited safely stops it with nothing changed. Files are
//! replaced atomically (a symlinked file at its target) and keep their mode;
//! JSON keeps its key order and indentation, TOML its formatting and comments.
//! `<state>/install/manifest.json` remembers, per file install changed, the
//! file as it was before the first change and the hash of the last write, so
//! uninstall can restore files nobody else changed since. Install never collects
//! metrics.

use crate::harness::{self, Harness};
use crate::{config, hooks, state};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const START: &str = "<!-- grovekeeper:start -->";
pub const END: &str = "<!-- grovekeeper:end -->";
const TITLE: &str = "Grovekeeper";
const SERVER: &str = "grovekeeper";
const SKILL: &str = include_str!("../assets/skill/SKILL.md");
const INSTRUCTIONS: &str = include_str!("../assets/instructions.md");
/// Room for a full content check or rebuild of a large checkout.
const CODEX_TIMEOUT_SEC: i64 = 600;
const OMP_TIMEOUT_MS: u64 = 600_000;
const ANTIGRAVITY_TIMEOUT_SEC: u64 = 600;
const HOOK_TIMEOUT_SEC: u64 = 5;
/// Antigravity's hooks.json maps a hook name to its events.
const ANTIGRAVITY_HOOK_NAME: &str = "grovekeeper";
const HOOK_SUBCOMMANDS: [&str; 3] = ["session-start", "session-end", "nudge"];
const BACKUPS_KEPT: usize = 5;
const CODEX_TRUST: &str = "Codex skips new hooks until you trust them: run /hooks in Codex once";
const NO_SHELL_HOOKS: &str = "OMP runs no shell-command hooks (only TypeScript extensions)";
const NO_ADVISORY_PRE_TOOL: &str = "Antigravity's PreToolUse hooks must return a permission decision and cannot add advisory context";

pub struct Options {
    /// Only these harnesses; empty means those whose home marker exists.
    pub harnesses: Vec<String>,
    pub dry_run: bool,
    pub recall: bool,
    pub nudge: bool,
    pub no_metrics: bool,
}

/// A hook event and the grovekeeper command that handles it.
struct Event {
    name: &'static str,
    subcommand: &'static str,
    matcher: Option<&'static str>,
}

/// Claude Code's sources; Codex sends the same without `fork`.
const SESSION_START: Event = Event {
    name: "SessionStart",
    subcommand: "session-start",
    matcher: Some("startup|resume|clear|compact|fork"),
};
const SESSION_END: Event = Event {
    name: "SessionEnd",
    subcommand: "session-end",
    matcher: None,
};
const PRE_TOOL: Event = Event {
    name: "PreToolUse",
    subcommand: "nudge",
    matcher: Some("^(Grep|Glob|Read|Bash|mcp__grovekeeper__.*)$"),
};

enum Action {
    /// Printed as is; changes nothing.
    Note,
    /// grovekeeper's own copy of the skill.
    Skill {
        path: PathBuf,
    },
    /// Replace or create a harness file; `real` is the path written (a link's target).
    File {
        real: PathBuf,
        old: Option<Vec<u8>>,
        new: Vec<u8>,
    },
    Link {
        link: PathBuf,
        target: PathBuf,
    },
    /// `claude mcp add-json --scope user`, since Claude Code rewrites `~/.claude.json` itself.
    Claude {
        server: Value,
    },
}

struct Step {
    text: String,
    action: Action,
}

#[derive(Default)]
struct Plan(Vec<Step>);

impl Plan {
    fn note(&mut self, text: String) {
        self.0.push(Step {
            text,
            action: Action::Note,
        });
    }

    fn change(&mut self, text: String, action: Action) {
        self.0.push(Step { text, action });
    }

    /// A file change, or an "unchanged" note when `new` is `None`.
    fn file(&mut self, what: String, real: PathBuf, old: Option<Vec<u8>>, new: Option<Vec<u8>>) {
        match new {
            None => self.note(format!("{what} unchanged")),
            Some(new) => {
                let verb = if old.is_some() { "updated" } else { "created" };
                self.change(format!("{what} {verb}"), Action::File { real, old, new });
            }
        }
    }

    fn changes(&self) -> usize {
        self.0
            .iter()
            .filter(|step| !matches!(step.action, Action::Note))
            .count()
    }
}

pub fn run(opts: &Options) -> Result<()> {
    let bin = hooks::current_bin()?;
    let home = state::home()?;
    let data = state::base("XDG_DATA_HOME", ".local/share")?.join("grovekeeper");
    let skill_dir = data.join("skills").join(SERVER);
    let metrics = !opts.no_metrics && config::load()?.metrics_enabled;
    let mut plan = Plan::default();

    let skill_file = skill_dir.join("SKILL.md");
    if fs::read(&skill_file).ok().as_deref() == Some(SKILL.as_bytes()) {
        plan.note(format!("skill: {} unchanged", skill_file.display()));
    } else {
        plan.change(
            format!("skill: {} written", skill_file.display()),
            Action::Skill { path: skill_file },
        );
    }

    let all = harness::all()?;
    let mut rules_done = HashMap::new();
    for h in &all {
        let selected = if opts.harnesses.is_empty() {
            h.home_marker.is_dir()
        } else {
            opts.harnesses.iter().any(|name| name == h.name)
        };
        if !selected {
            if opts.harnesses.is_empty() {
                plan.note(format!(
                    "{}: not installed (no {}), skipped",
                    h.name,
                    h.home_marker.display()
                ));
            }
            continue;
        }
        plan_rules(&mut plan, h, &home, &skill_dir, &mut rules_done)?;
        plan_skill_links(&mut plan, h, &skill_dir);
        plan_mcp(&mut plan, h, &bin)?;
        plan_hooks(&mut plan, h, &bin, opts, metrics)?;
        if h.name == "omp" {
            let config = home.join(".omp/agent/config.yml");
            let text = fs::read_to_string(&config).unwrap_or_default();
            let skills = data.join("skills");
            if !omp_discovers(&skills, &text, &home) {
                plan.note(format!(
                    "omp: add {} to skills.customDirectories in {} so OMP discovers the skill",
                    skills.display(),
                    config.display()
                ));
            }
        }
    }

    let changes = plan.changes();
    if opts.dry_run {
        for step in &plan.0 {
            match step.action {
                Action::Note => println!("{}", step.text),
                _ => println!("(dry run) {}", step.text),
            }
        }
        println!("dry run: {changes} change(s) planned; nothing was written");
    } else {
        let made = apply(&plan, &home, &skill_dir)?;
        if let Err(error) = hooks::refresh_all() {
            println!("warning: {error:#}");
        }
        if made == 0 {
            println!("no changes");
        } else {
            println!("{made} change(s) made");
        }
    }

    let bin_dir = bin.parent().unwrap_or(Path::new("/"));
    let on_path = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|dir| dir == bin_dir || dir.canonicalize().is_ok_and(|dir| dir == bin_dir))
    });
    if !on_path {
        println!(
            "warning: {} is not on PATH; the skill and rules call `grovekeeper` by name",
            bin_dir.display()
        );
    }
    println!(
        "next: run `grovekeeper enable graph` (or `enable memory`) in a repository to use it there, \
         and restart running agent sessions so they load the skill and the MCP server"
    );
    Ok(())
}

// Rules ---------------------------------------------------------------------------

fn heading_level(harness: &str) -> usize {
    if harness == "omp" { 2 } else { 1 }
}

fn skill_reference(harness: &str, skill_dir: &Path, home: &Path) -> String {
    if harness == "omp" {
        return format!("`skill://{SERVER}`");
    }
    let path = skill_dir.join("SKILL.md");
    match path.strip_prefix(home) {
        Ok(rest) => format!("`~/{}`", rest.display()),
        Err(_) => format!("`{}`", path.display()),
    }
}

fn render(level: usize, skill: &str) -> String {
    INSTRUCTIONS
        .replace("{{HEADING}}", &format!("{} {TITLE}", "#".repeat(level)))
        .replace("{{SKILL}}", skill)
}

fn ends_section(line: &str, level: usize) -> bool {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    (1..=level).contains(&hashes)
        && line[hashes..]
            .strip_prefix(' ')
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| !c.is_whitespace())
}

/// Replace our marked block, adopt an unmarked section with our heading, or
/// append. `None` when the markers are damaged (anything but no markers, or one
/// START followed by one END): such a file is left for the user to fix, since
/// guessing which text is ours could delete theirs.
pub fn upsert_section(text: &str, block: &str, level: usize) -> Option<String> {
    let marked = format!("{START}\n{}\n{END}\n", block.trim_end_matches('\n'));
    match (text.matches(START).count(), text.matches(END).count()) {
        (0, 0) => {}
        (1, 1) => {
            let start = text.find(START)?;
            let end = start + text[start..].find(END)?;
            let after = &text[end + END.len()..];
            let after = after.strip_prefix('\n').unwrap_or(after);
            return Some(format!("{}{marked}{after}", &text[..start]));
        }
        _ => return None,
    }
    let heading = format!("{} {TITLE}", "#".repeat(level));
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if let Some(index) = lines
        .iter()
        .position(|line| line.trim_end_matches(['\n', '\r']) == heading)
    {
        let end = (index + 1..lines.len())
            .find(|&i| ends_section(lines[i], level))
            .unwrap_or(lines.len());
        let after = lines[end..].concat();
        let gap = if after.is_empty() { "" } else { "\n" };
        return Some(format!("{}{marked}{gap}{after}", lines[..index].concat()));
    }
    if text.trim().is_empty() {
        return Some(marked);
    }
    Some(format!("{}\n\n{marked}", text.trim_end_matches('\n')))
}

/// The rules block, in the file the harness reads. A symlinked rules file is
/// edited at its target, once even when several harnesses share it.
fn plan_rules(
    plan: &mut Plan,
    h: &Harness,
    home: &Path,
    skill_dir: &Path,
    done: &mut HashMap<PathBuf, &'static str>,
) -> Result<()> {
    let path = &h.rules_file;
    let what = format!("{}: rules {}", h.name, path.display());
    let linked = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let real = if linked {
        match path.canonicalize() {
            Ok(target) if target.is_file() => target,
            Ok(target) => {
                plan.note(format!(
                    "{what} links to {}, which is not a file; left alone",
                    target.display()
                ));
                return Ok(());
            }
            Err(_) => {
                plan.note(format!("{what} links to a missing file; left alone"));
                return Ok(());
            }
        }
    } else {
        path.clone()
    };
    let home_real = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    if linked && !real.starts_with(&home_real) {
        plan.note(format!(
            "{what} links to {} outside the home directory; add the block there by hand",
            real.display()
        ));
        return Ok(());
    }
    let key = real.canonicalize().unwrap_or_else(|_| real.clone());
    if let Some(other) = done.get(&key) {
        plan.note(format!(
            "{what} links to {}, handled as {other}'s rules",
            real.display()
        ));
        return Ok(());
    }
    done.insert(key, h.name);
    let old = read_optional(&real)?;
    let text = utf8(&real, old.as_deref())?;
    let level = heading_level(h.name);
    let block = render(level, &skill_reference(h.name, skill_dir, home));
    let Some(new) = upsert_section(text, &block, level) else {
        plan.note(format!(
            "{what}: grovekeeper markers damaged (expected one {START} followed by one {END}); \
             left alone, fix by hand"
        ));
        return Ok(());
    };
    let what = if linked {
        format!("{what} (at {})", real.display())
    } else {
        what
    };
    let changed = (new != text || old.is_none()).then(|| new.into_bytes());
    plan.file(what, real, old, changed);
    Ok(())
}

fn plan_skill_links(plan: &mut Plan, h: &Harness, skill_dir: &Path) {
    for dir in &h.skill_dirs {
        let link = dir.join(SERVER);
        let what = format!("{}: skill link {}", h.name, link.display());
        match fs::read_link(&link) {
            Ok(target) if target == skill_dir => plan.note(format!("{what} unchanged")),
            Ok(target) => plan.note(format!(
                "{what} already links to {}; left alone",
                target.display()
            )),
            Err(_) if fs::symlink_metadata(&link).is_ok() => {
                plan.note(format!("{what} exists and is not a link; left alone"))
            }
            Err(_) => plan.change(
                format!("{what} -> {} created", skill_dir.display()),
                Action::Link {
                    link,
                    target: skill_dir.to_path_buf(),
                },
            ),
        }
    }
}

// MCP -----------------------------------------------------------------------------

fn plan_mcp(plan: &mut Plan, h: &Harness, bin: &Path) -> Result<()> {
    let command = bin.to_string_lossy().into_owned();
    let what = format!(
        "{}: MCP server {SERVER} in {}",
        h.name,
        h.mcp_config.display()
    );
    match h.name {
        "claude" => {
            let server = json!({ "type": "stdio", "command": command, "args": ["mcp"], "env": {} });
            if claude_server(&h.mcp_config).as_ref() == Some(&server) {
                plan.note(format!("{what} unchanged"));
            } else if find_on_path("claude").is_none() {
                plan.note(format!(
                    "claude: the claude command is not on PATH; register the MCP server with:\n  \
                     claude mcp add-json --scope user {SERVER} {}",
                    shell_quote(&server.to_string())
                ));
            } else {
                plan.change(
                    format!(
                        "claude: MCP server {SERVER} registered (claude mcp add-json --scope user)"
                    ),
                    Action::Claude { server },
                );
            }
        }
        "codex" => {
            let real = real_path(&h.mcp_config)?;
            let old = read_optional(&real)?;
            let text = utf8(&real, old.as_deref())?;
            let new = codex_server(text, &command).with_context(|| {
                format!("{}: cannot add [mcp_servers.{SERVER}]", real.display())
            })?;
            let changed = (new != text || old.is_none()).then(|| new.into_bytes());
            plan.file(what, real, old, changed);
        }
        name => {
            let (real, old, new) = edit_json(&h.mcp_config, |root| {
                let servers = root
                    .entry("mcpServers")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .context("\"mcpServers\" is not an object")?;
                let server = servers
                    .entry(SERVER)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .with_context(|| format!("\"mcpServers.{SERVER}\" is not an object"))?;
                if name == "omp" {
                    server.insert("type".into(), "stdio".into());
                }
                server.insert("command".into(), command.clone().into());
                server.insert("args".into(), json!(["mcp"]));
                if name == "omp" {
                    server.insert("timeout".into(), OMP_TIMEOUT_MS.into());
                } else {
                    // Antigravity infers stdio from `command`.
                    server.insert("timeoutSeconds".into(), ANTIGRAVITY_TIMEOUT_SEC.into());
                }
                Ok(())
            })?;
            plan.file(what, real, old, new);
        }
    }
    Ok(())
}

/// Claude Code's current user-scope entry for our server.
fn claude_server(path: &Path) -> Option<Value> {
    let config: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    config.get("mcpServers")?.get(SERVER).cloned()
}

/// `[mcp_servers.grovekeeper]` with our command, arguments and timeout; other
/// keys of the table and everything else in the file are left as they are.
fn codex_server(text: &str, command: &str) -> Result<String> {
    use toml_edit::{Array, DocumentMut, Item, Table, value};
    let mut doc: DocumentMut = text.parse().context("invalid TOML")?;
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_like_mut()
        .context("mcp_servers is not a table")?;
    let server = servers
        .entry(SERVER)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .with_context(|| format!("mcp_servers.{SERVER} is not a table"))?;
    if server.get("command").and_then(Item::as_str) != Some(command) {
        server.insert("command", value(command));
    }
    let args = server
        .get("args")
        .and_then(Item::as_array)
        .map(|a| a.iter().map(|v| v.as_str()).collect::<Vec<_>>());
    if args != Some(vec![Some("mcp")]) {
        server.insert("args", value(Array::from_iter(["mcp"])));
    }
    if server.get("tool_timeout_sec").and_then(Item::as_integer) != Some(CODEX_TIMEOUT_SEC) {
        server.insert("tool_timeout_sec", value(CODEX_TIMEOUT_SEC));
    }
    let result = doc.to_string();
    let check: toml::Table = toml::from_str(&result).context("the edited file does not parse")?;
    let ours = check
        .get("mcp_servers")
        .and_then(|s| s.get(SERVER))
        .context("the server table is missing after the edit")?;
    let args: Option<Vec<&str>> = ours
        .get("args")
        .and_then(toml::Value::as_array)
        .and_then(|a| a.iter().map(toml::Value::as_str).collect());
    if ours.get("command").and_then(toml::Value::as_str) != Some(command)
        || args != Some(vec!["mcp"])
        || ours
            .get("tool_timeout_sec")
            .and_then(toml::Value::as_integer)
            != Some(CODEX_TIMEOUT_SEC)
    {
        bail!("could not update it safely; edit it by hand");
    }
    Ok(result)
}

// Hooks ---------------------------------------------------------------------------

/// A path as one shell word.
fn shell_quote(text: &str) -> String {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"@%+=:,./_-".contains(&b);
    if !text.is_empty() && text.bytes().all(safe) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The first shell word of `text` (quotes removed) and the rest.
fn split_word(text: &str) -> (String, &str) {
    let text = text.trim_start();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = text.char_indices();
    while let Some((index, c)) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => return (word, &text[index..]),
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') => {
                if let Some((_, next)) = chars.next() {
                    word.push(next);
                }
            }
            (_, c) => word.push(c),
        }
    }
    (word, "")
}

/// The grovekeeper hook subcommand a command runs, wherever the binary lives.
pub fn hook_subcommand(command: &str) -> Option<&'static str> {
    let (program, rest) = split_word(command);
    if Path::new(&program).file_name()? != SERVER {
        return None;
    }
    let (subcommand, _) = split_word(rest);
    HOOK_SUBCOMMANDS.into_iter().find(|s| *s == subcommand)
}

fn is_ours(handler: &Value, subcommand: &str) -> bool {
    handler
        .get("command")
        .and_then(Value::as_str)
        .and_then(hook_subcommand)
        == Some(subcommand)
}

fn handler(command: String) -> Value {
    json!({ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SEC })
}

/// Claude Code and Codex: `hooks.<Event>` is a list of `{matcher, hooks: [handler]}`
/// groups. Our handler gets a group of its own, kept in place when it already has
/// one; our handlers in groups shared with others are removed from them.
fn set_hook(root: &mut Map<String, Value>, event: &Event, command: Option<String>) -> Result<()> {
    let group = command.map(|command| {
        let mut group = Map::new();
        if let Some(matcher) = event.matcher {
            group.insert("matcher".into(), matcher.into());
        }
        group.insert("hooks".into(), json!([handler(command)]));
        Value::Object(group)
    });
    let Some(hooks) = root.get_mut("hooks") else {
        if let Some(group) = group {
            root.insert("hooks".into(), json!({ event.name: [group] }));
        }
        return Ok(());
    };
    let hooks = hooks
        .as_object_mut()
        .context("\"hooks\" is not an object")?;
    let Some(groups) = hooks.get_mut(event.name) else {
        if let Some(group) = group {
            hooks.insert(event.name.into(), json!([group]));
        }
        return Ok(());
    };
    let groups = groups
        .as_array_mut()
        .with_context(|| format!("\"hooks.{}\" is not a list", event.name))?;
    let had = !groups.is_empty();
    let mut placed = false;
    let mut kept = Vec::new();
    for mut existing in std::mem::take(groups) {
        let Some(handlers) = existing.get_mut("hooks").and_then(Value::as_array_mut) else {
            kept.push(existing);
            continue;
        };
        let count = handlers.len();
        handlers.retain(|h| !is_ours(h, event.subcommand));
        if handlers.len() == count || !handlers.is_empty() {
            kept.push(existing);
        } else if let Some(group) = group.as_ref().filter(|_| !placed) {
            kept.push(group.clone());
            placed = true;
        }
    }
    if let Some(group) = group.filter(|_| !placed) {
        kept.push(group);
    }
    let empty = kept.is_empty();
    *groups = kept;
    if had && empty {
        hooks.shift_remove(event.name);
        if hooks.is_empty() {
            root.shift_remove("hooks");
        }
    }
    Ok(())
}

/// Antigravity: `grovekeeper.<Event>` is a list of handlers (no matcher).
fn set_antigravity_hook(
    root: &mut Map<String, Value>,
    event: &Event,
    command: Option<String>,
) -> Result<()> {
    let wanted = command.map(handler);
    let Some(group) = root.get_mut(ANTIGRAVITY_HOOK_NAME) else {
        if let Some(wanted) = wanted {
            root.insert(
                ANTIGRAVITY_HOOK_NAME.into(),
                json!({ event.name: [wanted] }),
            );
        }
        return Ok(());
    };
    let group = group
        .as_object_mut()
        .with_context(|| format!("\"{ANTIGRAVITY_HOOK_NAME}\" is not an object"))?;
    let Some(list) = group.get_mut(event.name) else {
        if let Some(wanted) = wanted {
            group.insert(event.name.into(), json!([wanted]));
        }
        return Ok(());
    };
    let list = list
        .as_array_mut()
        .with_context(|| format!("\"{ANTIGRAVITY_HOOK_NAME}.{}\" is not a list", event.name))?;
    let had = !list.is_empty();
    let mut placed = false;
    let mut kept = Vec::new();
    for existing in std::mem::take(list) {
        if !is_ours(&existing, event.subcommand) {
            kept.push(existing);
        } else if let Some(wanted) = wanted.as_ref().filter(|_| !placed) {
            kept.push(wanted.clone());
            placed = true;
        }
    }
    if let Some(wanted) = wanted.filter(|_| !placed) {
        kept.push(wanted);
    }
    let empty = kept.is_empty();
    *list = kept;
    if had && empty {
        group.shift_remove(event.name);
        if group.is_empty() {
            root.shift_remove(ANTIGRAVITY_HOOK_NAME);
        }
    }
    Ok(())
}

/// The hook entries the options call for; entries no longer wanted are removed.
fn plan_hooks(
    plan: &mut Plan,
    h: &Harness,
    bin: &Path,
    opts: &Options,
    metrics: bool,
) -> Result<()> {
    let Some(file) = &h.hook_config else {
        if metrics || opts.recall || opts.nudge {
            plan.note(format!("{}: no session hooks: {NO_SHELL_HOOKS}", h.name));
        }
        return Ok(());
    };
    if opts.nudge && !h.has_pre_tool {
        plan.note(format!(
            "{}: pre-tool nudge not supported: {NO_ADVISORY_PRE_TOOL}",
            h.name
        ));
    }
    let bin = shell_quote(&bin.to_string_lossy());
    let mut wanted: Vec<(&Event, Option<String>)> = Vec::new();
    if h.has_session_start {
        let recall = if opts.recall { " --recall" } else { "" };
        let no_metrics = if metrics { "" } else { " --no-metrics" };
        let command = format!(
            "{bin} session-start --harness {}{recall}{no_metrics}",
            h.name
        );
        wanted.push((&SESSION_START, (metrics || opts.recall).then_some(command)));
    }
    if h.has_session_end {
        wanted.push((&SESSION_END, metrics.then(|| format!("{bin} session-end"))));
    }
    if h.has_pre_tool {
        wanted.push((&PRE_TOOL, opts.nudge.then(|| format!("{bin} nudge"))));
    }
    let antigravity = h.name == "antigravity";
    let (real, old, new) = edit_json(file, |root| {
        for (event, command) in &wanted {
            if antigravity {
                set_antigravity_hook(root, event, command.clone())?;
            } else {
                set_hook(root, event, command.clone())?;
            }
        }
        Ok(())
    })?;
    let mut entries: Vec<String> = wanted
        .iter()
        .filter_map(|(_, command)| command.as_deref())
        .map(|command| split_word(command).1.trim().to_string())
        .collect();
    if entries.is_empty() {
        entries.push("none".into());
    }
    let changed = new.is_some();
    let before = old
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .map(|value| hook_features(&value))
        .unwrap_or_default();
    plan.file(
        format!(
            "{}: hooks in {} ({})",
            h.name,
            file.display(),
            entries.join("; ")
        ),
        real,
        old,
        new,
    );
    if changed {
        let after = hook_features(&json!(
            wanted
                .iter()
                .filter_map(|(_, c)| c.as_deref())
                .collect::<Vec<_>>()
        ));
        for feature in before.difference(&after) {
            plan.note(format!("{}: removed: {feature}", h.name));
        }
        if h.name == "codex" {
            plan.note(format!("codex: {CODEX_TRUST}"));
        }
    }
    Ok(())
}

/// What grovekeeper's hook commands anywhere in `value` provide: `metrics`,
/// `recall`, `nudge`.
fn hook_features(value: &Value) -> BTreeSet<&'static str> {
    let mut features = BTreeSet::new();
    let mut add = |command: &str| match hook_subcommand(command) {
        Some("session-start") => {
            let words: Vec<&str> = command.split_whitespace().collect();
            if words.contains(&"--recall") {
                features.insert("recall");
            }
            if !words.contains(&"--no-metrics") {
                features.insert("metrics");
            }
        }
        Some("session-end") => {
            features.insert("metrics");
        }
        Some("nudge") => {
            features.insert("nudge");
        }
        _ => {}
    };
    fn walk(value: &Value, add: &mut dyn FnMut(&str)) {
        match value {
            Value::String(text) => add(text),
            Value::Array(items) => items.iter().for_each(|v| walk(v, add)),
            Value::Object(map) => map.values().for_each(|v| walk(v, add)),
            _ => {}
        }
    }
    walk(value, &mut add);
    features
}

/// Whether OMP's `skills.customDirectories` lists `skills`.
fn omp_discovers(skills: &Path, config: &str, home: &Path) -> bool {
    let lines: Vec<&str> = config.lines().collect();
    lines.iter().enumerate().any(|(index, line)| {
        line.trim() == "customDirectories:"
            && lines[index + 1..]
                .iter()
                .map_while(|item| item.trim_start().strip_prefix('-'))
                .map(|item| item.trim().trim_matches(['\'', '"']))
                .any(|item| {
                    let path = match item.strip_prefix("~/") {
                        Some(rest) => home.join(rest),
                        None => PathBuf::from(item),
                    };
                    path == skills
                })
    })
}

// Files ---------------------------------------------------------------------------

/// `path`, or its target when it is a symlink.
fn real_path(path: &Path) -> Result<PathBuf> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        path.canonicalize()
            .with_context(|| format!("{} links to a missing file", path.display()))
    } else {
        Ok(path.to_path_buf())
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn utf8<'a>(path: &Path, bytes: Option<&'a [u8]>) -> Result<&'a str> {
    std::str::from_utf8(bytes.unwrap_or_default())
        .with_context(|| format!("{} is not UTF-8 text", path.display()))
}

/// The indentation of the first indented line, else two spaces.
fn indent_of(text: &str) -> String {
    text.lines()
        .map(|line| {
            line.chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect::<String>()
        })
        .find(|indent| !indent.is_empty())
        .unwrap_or_else(|| "  ".into())
}

/// The path written (a link's target), its bytes, and the new bytes when they differ.
type Edited = (PathBuf, Option<Vec<u8>>, Option<Vec<u8>>);

/// Apply `change` to a JSON object file.
fn edit_json(
    path: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<Edited> {
    let real = real_path(path)?;
    let old = read_optional(&real)?;
    let text = utf8(&real, old.as_deref())?;
    let mut value: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).with_context(|| {
            format!(
                "{}: invalid JSON; fix it, then run install again",
                real.display()
            )
        })?
    };
    let before = value.clone();
    let root = value
        .as_object_mut()
        .with_context(|| format!("{}: not a JSON object", real.display()))?;
    change(root).with_context(|| format!("cannot edit {}", real.display()))?;
    if value == before {
        return Ok((real, old, None));
    }
    let indent = indent_of(text);
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    value.serialize(&mut serializer)?;
    out.push(b'\n');
    Ok((real, old, Some(out)))
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

// The manifest --------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    /// Keyed by the path install writes (a symlinked file's target).
    files: BTreeMap<PathBuf, Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    /// File name under `<state>/install/pristine/` of the file as it was before
    /// install first changed it; `None` when it did not exist.
    pristine: Option<String>,
    /// blake3 of what install last wrote (empty before the first write).
    written: String,
    /// False once install found the file changed since its last write.
    pristine_valid: bool,
}

struct Store {
    dir: PathBuf,
    manifest: Manifest,
}

impl Store {
    fn open() -> Result<Store> {
        let dir = state::private_dir(state::state_dir()?.join("install"))?;
        let path = dir.join("manifest.json");
        let manifest = match read_optional(&path)? {
            None => Manifest {
                version: 1,
                files: BTreeMap::new(),
            },
            Some(bytes) => serde_json::from_slice(&bytes).with_context(|| {
                format!("{} is damaged; move it aside to continue", path.display())
            })?,
        };
        if manifest.version != 1 {
            bail!(
                "{} has version {}; this grovekeeper knows version 1",
                path.display(),
                manifest.version
            );
        }
        Ok(Store { dir, manifest })
    }

    fn save(&self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.manifest)?;
        state::write_atomic_nofollow(&self.dir.join("manifest.json"), &bytes, true)
    }

    /// Mark the pristine copy of every file changed since install's last write invalid.
    fn check(&mut self) -> Result<()> {
        let mut changed = false;
        for (path, entry) in &mut self.manifest.files {
            let now = read_optional(path)?.map(|bytes| hash(&bytes));
            if entry.pristine_valid && now.as_deref() != Some(entry.written.as_str()) {
                entry.pristine_valid = false;
                changed = true;
            }
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    /// Record `path` before its first change, with a pristine copy of `old`.
    fn remember(&mut self, path: &Path, old: Option<&[u8]>) -> Result<()> {
        if self.manifest.files.contains_key(path) {
            return Ok(());
        }
        let pristine = match old {
            None => None,
            Some(bytes) => {
                let name = hash(path.as_os_str().as_encoded_bytes());
                let dir = state::private_dir(self.dir.join("pristine"))?;
                state::write_atomic_nofollow(&dir.join(&name), bytes, true)?;
                Some(name)
            }
        };
        let entry = Entry {
            pristine,
            // As if unchanged: an interrupted write then counts as someone else's change.
            written: old.map(hash).unwrap_or_default(),
            pristine_valid: true,
        };
        self.manifest.files.insert(path.to_path_buf(), entry);
        self.save()
    }

    fn written(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        if let Some(entry) = self.manifest.files.get_mut(path) {
            entry.written = hash(bytes);
        }
        self.save()
    }
}

// Applying the plan ---------------------------------------------------------------

/// Carry out the plan, printing each step; the number of changes made.
fn apply(plan: &Plan, home: &Path, skill_dir: &Path) -> Result<usize> {
    let mut store = Store::open()?;
    store.check()?;
    let mut backup: Option<PathBuf> = None;
    let mut made = 0;
    for step in &plan.0 {
        match &step.action {
            Action::Note => {
                println!("{}", step.text);
                continue;
            }
            Action::Skill { path } => {
                let data = state::data_dir()?;
                private_dirs(&data, skill_dir.strip_prefix(&data)?)?;
                state::write_atomic_nofollow(path, SKILL.as_bytes(), true)?;
            }
            Action::File { real, old, new } => {
                // Something else (often the harness itself) may have written it since.
                if read_optional(real)? != *old {
                    println!(
                        "{}: skipped, {} changed while install ran; run install again",
                        step.text,
                        real.display()
                    );
                    continue;
                }
                store.remember(real, old.as_deref())?;
                let mode = fs::metadata(real).ok().map(|m| m.permissions());
                if let Some(old) = old {
                    let dir = match &backup {
                        Some(dir) => dir.clone(),
                        None => backup.insert(backup_dir()?).clone(),
                    };
                    let relative = real
                        .strip_prefix(home)
                        .or_else(|_| real.strip_prefix("/"))
                        .unwrap_or(real);
                    let parent = private_dirs(&dir, relative.parent().unwrap_or(Path::new("")))?;
                    let name = relative.file_name().context("a backup needs a file name")?;
                    state::write_atomic_nofollow(&parent.join(name), old, false)?;
                }
                if let Some(parent) = real.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("cannot create {}", parent.display()))?;
                }
                state::write_atomic_nofollow(real, new, true)?;
                if let Some(mode) = mode {
                    fs::set_permissions(real, mode).with_context(|| {
                        format!("cannot restore the mode of {}", real.display())
                    })?;
                }
                store.written(real, new)?;
            }
            Action::Link { link, target } => {
                if let Some(parent) = link.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("cannot create {}", parent.display()))?;
                }
                state::symlink(target, link)?;
            }
            Action::Claude { server } => register_claude(server)?,
        }
        println!("{}", step.text);
        made += 1;
    }
    if backup.is_some() {
        prune_backups()?;
    }
    Ok(made)
}

/// `base/relative`, every directory from `base` down created `0700`.
fn private_dirs(base: &Path, relative: &Path) -> Result<PathBuf> {
    let mut dir = base.to_path_buf();
    for part in relative.components() {
        dir = state::private_dir(dir.join(part))?;
    }
    Ok(dir)
}

/// A new `<state>/backups/<timestamp>/` (`0700`).
fn backup_dir() -> Result<PathBuf> {
    let root = state::private_dir(state::state_dir()?.join("backups"))?;
    let now = time::OffsetDateTime::now_utc();
    let stamp = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let mut dir = root.join(&stamp);
    let mut number = 1;
    while fs::symlink_metadata(&dir).is_ok() {
        dir = root.join(format!("{stamp}-{number}"));
        number += 1;
    }
    state::private_dir(dir)
}

/// Keep the newest `BACKUPS_KEPT` run directories.
fn prune_backups() -> Result<()> {
    let root = state::state_dir()?.join("backups");
    let mut runs: Vec<PathBuf> = fs::read_dir(&root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(|c: char| c.is_ascii_digit()))
        })
        .map(|entry| entry.path())
        .collect();
    runs.sort();
    let excess = runs.len().saturating_sub(BACKUPS_KEPT);
    for old in &runs[..excess] {
        fs::remove_dir_all(old).with_context(|| format!("cannot remove {}", old.display()))?;
    }
    Ok(())
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| hooks::is_executable(path))
}

fn register_claude(server: &Value) -> Result<()> {
    let json = server.to_string();
    let claude = find_on_path("claude").context("the claude command is no longer on PATH")?;
    let run = |args: &[&str]| {
        Command::new(&claude)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("cannot run {}", claude.display()))
    };
    // A stale entry would make add-json fail; a missing one is fine.
    run(&["mcp", "remove", "--scope", "user", SERVER])?;
    let added = run(&["mcp", "add-json", "--scope", "user", SERVER, &json])?;
    if !added.status.success() {
        bail!(
            "claude mcp add-json failed: {}",
            String::from_utf8_lossy(&added.stderr).trim()
        );
    }
    Ok(())
}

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
//! uninstall can restore files nobody else changed since, and the directories
//! it created. Install never collects metrics.
//!
//! `grovekeeper uninstall` undoes all of it: each recorded file is restored
//! byte-for-byte when nobody changed it since install's last write, otherwise
//! only grovekeeper's block, server entry and hook handlers are removed.

use crate::harness::{self, Harness};
use crate::{config, enable, hooks, registry, state};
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
pub(crate) const SERVER: &str = "grovekeeper";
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
    /// Uninstall: delete a file install created (`old` is what is there now).
    Delete {
        real: PathBuf,
        old: Vec<u8>,
    },
    /// Uninstall: remove our skill link.
    Unlink {
        link: PathBuf,
    },
    /// Uninstall: `claude mcp remove --scope user`.
    ClaudeRemove,
    /// Uninstall: grovekeeper's copy of the skill and its directories.
    RemoveSkill {
        dir: PathBuf,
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
    let data = state::data_path()?;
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
        let made = apply(&plan, &home, &skill_dir, false)?.made;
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

// Uninstall -----------------------------------------------------------------------

/// `grovekeeper uninstall [--purge]`.
pub fn uninstall(purge: bool) -> Result<()> {
    let result = uninstall_steps(purge);
    // Printed on every exit, the early ones included.
    match hooks::current_bin() {
        Ok(bin) => {
            println!(
                "to remove the program: rm {} (or `cargo uninstall grovekeeper` if you installed it with cargo)",
                shell_quote(&bin.to_string_lossy())
            );
            println!("{}", installer_leftovers(bin.parent()));
        }
        Err(error) => {
            println!(
                "to remove the program: delete the grovekeeper binary (its path is unknown: {error:#})"
            );
            println!("{}", installer_leftovers(None));
        }
    }
    let failures = result?;
    if failures > 0 {
        bail!(
            "{failures} step(s) failed (see the warnings above); fix them, then run `grovekeeper uninstall` again"
        );
    }
    Ok(())
}

/// What the release installer may have left besides the binary in `bin_dir`:
/// its env scripts (`$CARGO_HOME/env` when it installed into `$CARGO_HOME/bin`,
/// else `env.sh` in grovekeeper's config directory), the lines sourcing them in
/// shell profiles, its fish file and its install receipt.
fn installer_leftovers(bin_dir: Option<&Path>) -> String {
    let home = state::home().unwrap_or_else(|_| PathBuf::from("~"));
    let config_dir = config::path()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| home.join(".config/grovekeeper"));
    let env = match bin_dir {
        Some(dir) if dir.file_name().is_some_and(|name| name == "bin") => {
            dir.parent().unwrap_or(dir).join("env")
        }
        Some(_) => config_dir.join("env.sh"),
        None => home.join(".cargo/env"),
    };
    let fish = home.join(".config/fish/conf.d/grovekeeper.env.fish");
    let on_path = bin_dir.map_or("its directory".to_string(), |dir| dir.display().to_string());
    format!(
        "if the release installer put {on_path} on PATH, delete the line sourcing {env} from \
         ~/.profile, ~/.bashrc, ~/.bash_profile, ~/.bash_login, ~/.zshrc or ~/.zshenv, and the file {fish}; \
         {env} and {env}.fish can go too unless other programs there use them. \
         Its install record {receipt}, if present, can be deleted",
        env = env.display(),
        fish = fish.display(),
        receipt = config_dir.join("grovekeeper-receipt.json").display(),
    )
}

/// Every uninstall step; the number that failed and were warned about.
fn uninstall_steps(purge: bool) -> Result<usize> {
    let home = state::home()?;
    let skill_dir = state::data_path()?.join("skills").join(SERVER);
    if purge {
        state::purge_check()?;
    }
    // Read before anything changes: purge must know which vault to keep.
    let vault = purge
        .then(config::load)
        .transpose()?
        .map(|c| c.memory_vault.value);

    let mut hook_failures = 0;
    for repo in registry::load()?.repos {
        let common = &repo.common_dir;
        if !common.is_dir() || !hooks::is_installed(common) {
            continue;
        }
        let dir = repo.live_worktree().unwrap_or(common);
        match hooks::uninstall(dir) {
            Ok(_) => println!("git hooks removed: {}", dir.display()),
            Err(error) => {
                println!("warning: git hooks of {}: {error:#}", dir.display());
                hook_failures += 1;
            }
        }
    }

    let store = Store::open()?;
    let mut plan = Plan::default();
    let mut seen = BTreeSet::new();
    let mut settled = Vec::new();
    let mut rules_done = HashMap::new();
    for h in &harness::all()? {
        if let Some((real, what)) = rules_target(&mut plan, h, &home, &mut rules_done) {
            settled.extend(plan_undo(
                &mut plan,
                &store,
                &mut seen,
                what,
                real,
                |text| Ok(remove_section(text)?.map(String::into_bytes)),
            ));
        }
        for dir in &h.skill_dirs {
            let link = dir.join(SERVER);
            if fs::read_link(&link).is_ok_and(|target| target == skill_dir) {
                plan.change(
                    format!("{}: skill link {} removed", h.name, link.display()),
                    Action::Unlink { link },
                );
            }
        }
        let what = format!(
            "{}: MCP server {SERVER} in {}",
            h.name,
            h.mcp_config.display()
        );
        match h.name {
            "claude" if claude_server(&h.mcp_config).is_none() => {}
            "claude" if find_on_path("claude").is_none() => plan.note(format!(
                "claude: the claude command is not on PATH; remove the MCP server with:\n  \
                 claude mcp remove --scope user {SERVER}"
            )),
            "claude" => plan.change(
                format!("claude: MCP server {SERVER} removed (claude mcp remove --scope user)"),
                Action::ClaudeRemove,
            ),
            "codex" => settled.extend(undo_file(
                &mut plan,
                &store,
                &mut seen,
                what,
                &h.mcp_config,
                |text| Ok(codex_remove(text)?.map(String::into_bytes)),
            )),
            _ => settled.extend(undo_file(
                &mut plan,
                &store,
                &mut seen,
                what,
                &h.mcp_config,
                |text| {
                    edit_json_text(text, |root| {
                        if let Some(servers) =
                            root.get_mut("mcpServers").and_then(Value::as_object_mut)
                            && servers.shift_remove(SERVER).is_some()
                            && servers.is_empty()
                        {
                            root.shift_remove("mcpServers");
                        }
                        Ok(())
                    })
                },
            )),
        }
        if let Some(file) = &h.hook_config {
            let antigravity = h.name == "antigravity";
            let what = format!("{}: hooks in {}", h.name, file.display());
            settled.extend(undo_file(
                &mut plan,
                &store,
                &mut seen,
                what,
                file,
                |text| {
                    edit_json_text(text, |root| {
                        for event in [&SESSION_START, &SESSION_END, &PRE_TOOL] {
                            if antigravity {
                                set_antigravity_hook(root, event, None)?;
                            } else {
                                set_hook(root, event, None)?;
                            }
                        }
                        Ok(())
                    })
                },
            ));
        }
    }
    for path in store.manifest.files.keys().filter(|p| !seen.contains(*p)) {
        plan.note(format!(
            "{}: changed by install but no longer a harness file; left alone",
            path.display()
        ));
    }
    // Files with nothing left to undo need no record.
    let mut store = store;
    for path in settled {
        store.forget(&path)?;
    }
    match fs::symlink_metadata(&skill_dir) {
        Ok(meta) if meta.is_dir() => plan.change(
            format!("skill: {} removed", skill_dir.display()),
            Action::RemoveSkill {
                dir: skill_dir.clone(),
            },
        ),
        Ok(_) => plan.note(format!(
            "skill: {} is not a directory; left alone",
            skill_dir.display()
        )),
        Err(_) => {}
    }
    drop(store);
    let applied = apply(&plan, &home, &skill_dir, true)?;
    println!(
        "{}",
        if applied.made == 0 {
            "no changes".to_string()
        } else {
            format!("{} change(s) made", applied.made)
        }
    );
    let mut failures = hook_failures + applied.failed;

    if purge && failures > 0 {
        println!("warning: nothing was purged, because the steps above did not all succeed");
    } else if purge {
        match enable::disable_all() {
            Err(error) => {
                println!("warning: {error:#}; nothing was purged");
                failures += 1;
            }
            Ok(()) => {
                println!(
                    "grovekeeper is off in every registered repository; its graphs, caches and keys are gone"
                );
                if let Err(error) = purge_own(vault.expect("loaded for purge")) {
                    println!("warning: purge stopped: {error:#}");
                    failures += 1;
                }
                println!(
                    "kept your configuration {}; delete it by hand if you no longer want it",
                    config::path()?.display()
                );
            }
        }
    } else {
        let repos = registry::load()?.repos;
        if !repos.is_empty() {
            println!(
                "grovekeeper is still enabled in these repositories; to turn it off and remove its graphs, run:"
            );
            for repo in &repos {
                let path = repo.live_worktree().unwrap_or(&repo.common_dir);
                println!(
                    "  grovekeeper enable off {}",
                    shell_quote(&path.to_string_lossy())
                );
            }
        }
    }
    Ok(failures)
}

/// The top-level entries of `<state>` this version writes: the registry
/// (registry.rs), install's manifest and backups (install.rs) and the metrics
/// database and opt-out markers (metrics/store.rs, metrics/optout.rs). Only
/// backup runs named as `backup_dir` names them are ours. `nudge/`
/// (harness/nudge.rs) is not listed: grovekeeper 0.1 writes the same files
/// there in the same format, so they cannot be told apart.
const STATE_OWN: [state::Owned; 5] = [
    ("repos.json", None),
    ("repos.lock", None),
    ("install", None),
    ("metrics", None),
    ("backups", Some(is_backup_run)),
];
/// In `<data>`: the skill. The default vault `vault/` is never deleted, and
/// `backups/` there is grovekeeper 0.1's installer backups.
const DATA_OWN: [state::Owned; 1] = [("skills", None)];

/// `YYYYMMDDTHHMMSSZ`, optionally `-<n>`: a run directory `backup_dir` made.
fn is_backup_run(name: &str) -> bool {
    let (stamp, number) = name.split_once('-').unwrap_or((name, "1"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    stamp.len() == 16
        && digits(&stamp[..8])
        && &stamp[8..9] == "T"
        && digits(&stamp[9..15])
        && &stamp[15..] == "Z"
        && digits(number)
}

/// Delete this version's entries in `<state>` and `<data>`, printing each path.
fn purge_own(vault: PathBuf) -> Result<()> {
    let state_dir = state::state_path()?;
    let data_dir = state::data_path()?;
    let nudge = state_dir.join("nudge");
    let version = env!("CARGO_PKG_VERSION");
    let quoted = |path: &Path| shell_quote(&path.to_string_lossy());
    let keep = [vault, data_dir.join("vault")];
    state::purge(&STATE_OWN, &DATA_OWN, &keep, |done| match done {
        state::Purged::Deleted(path) => println!("deleted {}", path.display()),
        state::Purged::Vault(path) if path == state_dir || path == data_dir => println!(
            "left {} alone: it is inside the memory vault, which grovekeeper never deletes",
            path.display()
        ),
        state::Purged::Vault(path) => println!(
            "kept the memory vault {}: grovekeeper never deletes it. To delete it by hand: rm -r {}",
            path.display(),
            quoted(path)
        ),
        state::Purged::HoldsVault(path) => println!(
            "kept {}: it contains the memory vault, which grovekeeper never deletes",
            path.display()
        ),
        state::Purged::Kept(path) if path == nudge => println!(
            "kept {} (nudge counters, which grovekeeper 0.1 also writes there in the same format; \
             safe to delete by hand: rm -r {})",
            path.display(),
            quoted(path)
        ),
        state::Purged::Kept(path) => println!(
            "kept {} (not created by grovekeeper {version}; delete by hand: rm -r {})",
            path.display(),
            quoted(path)
        ),
    })
}

/// `plan_undo` for a harness file given by its configured path.
fn undo_file(
    plan: &mut Plan,
    store: &Store,
    seen: &mut BTreeSet<PathBuf>,
    what: String,
    path: &Path,
    strip: impl FnOnce(&str) -> Result<Option<Vec<u8>>>,
) -> Option<PathBuf> {
    match real_path(path) {
        Ok(real) => plan_undo(plan, store, seen, what, real, strip),
        Err(error) => {
            plan.note(format!("{what}: {error:#}; left alone"));
            None
        }
    }
}

/// Undo install's change to one file: its pristine copy when nobody changed it
/// since install's last write, else `strip` (only our entries removed; `None`
/// when it holds none). A file that cannot be edited is left alone with a note.
/// Returns the path when there is nothing to undo in it.
fn plan_undo(
    plan: &mut Plan,
    store: &Store,
    seen: &mut BTreeSet<PathBuf>,
    what: String,
    real: PathBuf,
    strip: impl FnOnce(&str) -> Result<Option<Vec<u8>>>,
) -> Option<PathBuf> {
    seen.insert(real.clone());
    let current = match read_optional(&real) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Some(real),
        Err(error) => {
            plan.note(format!("{what}: {error:#}; left alone"));
            return None;
        }
    };
    match store.restorable(&real, &current) {
        Some(None) => plan.change(
            format!("{what} removed (install created it)"),
            Action::Delete { real, old: current },
        ),
        Some(Some(pristine)) if pristine == current => {
            plan.note(format!("{what} unchanged"));
            return Some(real);
        }
        Some(Some(pristine)) => plan.change(
            format!("{what} restored"),
            Action::File {
                real,
                old: Some(current),
                new: pristine,
            },
        ),
        None => match std::str::from_utf8(&current)
            .context("not UTF-8 text")
            .and_then(strip)
        {
            Ok(None) => {
                plan.note(format!("{what} unchanged"));
                return Some(real);
            }
            Ok(Some(new)) => plan.change(
                format!("{what}: grovekeeper's entries removed"),
                Action::File {
                    real,
                    old: Some(current),
                    new,
                },
            ),
            Err(error) => plan.note(format!("{what}: {error:#}; left alone")),
        },
    }
    None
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

/// The file to edit for the harness's rules (a link's target), with a label;
/// `None`, with a note, when it is left alone or another harness's rules
/// already cover it.
fn rules_target(
    plan: &mut Plan,
    h: &Harness,
    home: &Path,
    done: &mut HashMap<PathBuf, &'static str>,
) -> Option<(PathBuf, String)> {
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
                return None;
            }
            Err(_) => {
                plan.note(format!("{what} links to a missing file; left alone"));
                return None;
            }
        }
    } else {
        path.clone()
    };
    let home_real = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    if linked && !real.starts_with(&home_real) {
        plan.note(format!(
            "{what} links to {} outside the home directory; edit the block there by hand",
            real.display()
        ));
        return None;
    }
    let key = real.canonicalize().unwrap_or_else(|_| real.clone());
    if let Some(other) = done.get(&key) {
        plan.note(format!(
            "{what} links to {}, handled as {other}'s rules",
            real.display()
        ));
        return None;
    }
    done.insert(key, h.name);
    let what = if linked {
        format!("{what} (at {})", real.display())
    } else {
        what
    };
    Some((real, what))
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
    let Some((real, what)) = rules_target(plan, h, home, done) else {
        return Ok(());
    };
    let old = read_optional(&real)?;
    let text = utf8(&real, old.as_deref())?;
    let level = heading_level(h.name);
    let block = render(level, &skill_reference(h.name, skill_dir, home));
    let Some(new) = upsert_section(text, &block, level) else {
        plan.note(format!("{what}: {}; left alone", damaged()));
        return Ok(());
    };
    let changed = (new != text || old.is_none()).then(|| new.into_bytes());
    plan.file(what, real, old, changed);
    Ok(())
}

/// `text` without our marked block; `None` when it has none. An error when the
/// markers are damaged: guessing which text is ours could delete theirs.
fn remove_section(text: &str) -> Result<Option<String>> {
    match (text.matches(START).count(), text.matches(END).count()) {
        (0, 0) => return Ok(None),
        (1, 1) => {}
        _ => bail!(damaged()),
    }
    let start = text.find(START).context(damaged())?;
    let end = start + text[start..].find(END).context(damaged())?;
    let before = text[..start].trim_end_matches('\n');
    let after = text[end + END.len()..].trim_start_matches('\n');
    Ok(Some(match (before.is_empty(), after.is_empty()) {
        (false, false) => format!("{before}\n\n{after}"),
        (false, true) => format!("{before}\n"),
        _ => after.to_string(),
    }))
}

fn damaged() -> String {
    format!("grovekeeper markers damaged (expected one {START} followed by one {END}); fix by hand")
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
pub(crate) fn claude_server(path: &Path) -> Option<Value> {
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

/// The file without `[mcp_servers.grovekeeper]`; `None` when it has none.
fn codex_remove(text: &str) -> Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("invalid TOML")?;
    let removed = doc
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|servers| servers.remove(SERVER));
    if removed.is_none() {
        return Ok(None);
    }
    let result = doc.to_string();
    let check: toml::Table = toml::from_str(&result).context("the edited file does not parse")?;
    if check
        .get("mcp_servers")
        .and_then(|s| s.get(SERVER))
        .is_some()
    {
        bail!("could not remove [mcp_servers.{SERVER}] safely; edit it by hand");
    }
    Ok(Some(result))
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
pub(crate) fn split_word(text: &str) -> (String, &str) {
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

/// Grovekeeper's hook commands anywhere in `value`, with their subcommand.
pub(crate) fn hook_commands(value: &Value) -> Vec<(&'static str, &str)> {
    fn walk<'a>(value: &'a Value, found: &mut Vec<(&'static str, &'a str)>) {
        match value {
            Value::String(text) => found.extend(hook_subcommand(text).map(|s| (s, text.as_str()))),
            Value::Array(items) => items.iter().for_each(|v| walk(v, found)),
            Value::Object(map) => map.values().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(value, &mut found);
    found
}

/// What grovekeeper's hook commands anywhere in `value` provide: `metrics`,
/// `recall`, `nudge`.
fn hook_features(value: &Value) -> BTreeSet<&'static str> {
    let mut features = BTreeSet::new();
    for (subcommand, command) in hook_commands(value) {
        let words: Vec<&str> = command.split_whitespace().collect();
        match subcommand {
            "session-start" => {
                if words.contains(&"--recall") {
                    features.insert("recall");
                }
                if !words.contains(&"--no-metrics") {
                    features.insert("metrics");
                }
            }
            "session-end" => {
                features.insert("metrics");
            }
            _ => {
                features.insert("nudge");
            }
        }
    }
    features
}

/// Whether OMP's `skills.customDirectories` lists `skills`.
pub(crate) fn omp_discovers(skills: &Path, config: &str, home: &Path) -> bool {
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
    let new = edit_json_text(text, change).with_context(|| real.display().to_string())?;
    Ok((real, old, new))
}

/// `change` applied to the JSON object in `text`, in the text's indentation;
/// `None` when the value is unchanged.
fn edit_json_text(
    text: &str,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<Option<Vec<u8>>> {
    let mut value: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).context("invalid JSON; fix it, then run the command again")?
    };
    let before = value.clone();
    let root = value.as_object_mut().context("not a JSON object")?;
    change(root)?;
    if value == before {
        return Ok(None);
    }
    let indent = indent_of(text);
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    value.serialize(&mut serializer)?;
    out.push(b'\n');
    Ok(Some(out))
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
    /// Directories install created for harness files and skill links.
    #[serde(default)]
    dirs: BTreeSet<PathBuf>,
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
    /// `<state>/install`, created on the first save.
    dir: PathBuf,
    manifest: Manifest,
}

impl Store {
    fn open() -> Result<Store> {
        let dir = state::state_path()?.join("install");
        let path = dir.join("manifest.json");
        let manifest = match read_optional(&path)? {
            None => Manifest {
                version: 1,
                files: BTreeMap::new(),
                dirs: BTreeSet::new(),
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

    fn private_dir(&self) -> Result<PathBuf> {
        state::state_dir()?;
        state::private_dir(self.dir.clone())
    }

    fn save(&self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.manifest)?;
        state::write_atomic_nofollow(&self.private_dir()?.join("manifest.json"), &bytes, true)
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
                let dir = state::private_dir(self.private_dir()?.join("pristine"))?;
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

    /// The pristine bytes of `path` when uninstall may restore them: the file
    /// is exactly what install last wrote. `Some(None)`: install created it.
    fn restorable(&self, path: &Path, current: &[u8]) -> Option<Option<Vec<u8>>> {
        let entry = self.manifest.files.get(path)?;
        if !entry.pristine_valid || entry.written != hash(current) {
            return None;
        }
        match &entry.pristine {
            None => Some(None),
            Some(name) => fs::read(self.dir.join("pristine").join(name))
                .ok()
                .map(Some),
        }
    }

    /// Drop `path` and its pristine copy (uninstall handled it).
    fn forget(&mut self, path: &Path) -> Result<()> {
        if let Some(entry) = self.manifest.files.remove(path) {
            if let Some(name) = entry.pristine {
                let _ = fs::remove_file(self.dir.join("pristine").join(name));
            }
            self.save()?;
        }
        Ok(())
    }

    /// `dir` with its missing parents, each recorded before it is made.
    fn create_dirs(&mut self, dir: &Path) -> Result<()> {
        let missing: Vec<&Path> = dir
            .ancestors()
            .take_while(|d| fs::symlink_metadata(d).is_err())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        self.manifest
            .dirs
            .extend(missing.iter().map(|d| d.to_path_buf()));
        self.save()?;
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))
    }

    /// Remove the directories install created that are empty now, deepest
    /// first; one that holds something is someone else's now and stays.
    fn remove_dirs(&mut self) -> Result<()> {
        if self.manifest.dirs.is_empty() {
            return Ok(());
        }
        for dir in std::mem::take(&mut self.manifest.dirs).iter().rev() {
            if fs::remove_dir(dir).is_ok() {
                println!("removed empty directory {}", dir.display());
            }
        }
        self.save()
    }

    /// Delete the manifest once nothing is left in it.
    fn finish(self) -> Result<()> {
        if !self.manifest.files.is_empty() || !self.manifest.dirs.is_empty() {
            return Ok(());
        }
        for path in [self.dir.join("manifest.json"), self.dir.join("pristine")] {
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path)?,
                Ok(_) => fs::remove_file(&path)?,
                Err(_) => {}
            }
        }
        let _ = fs::remove_dir(&self.dir);
        Ok(())
    }
}

// Applying the plan ---------------------------------------------------------------

/// What `apply` did: changes made, and (uninstall only) steps that failed.
struct Applied {
    made: usize,
    failed: usize,
}

/// This run's backup directory, made on the first backup.
struct Backups<'a> {
    home: &'a Path,
    dir: Option<PathBuf>,
}

impl Backups<'_> {
    fn save(&mut self, real: &Path, old: &[u8]) -> Result<()> {
        let dir = match &self.dir {
            Some(dir) => dir.clone(),
            None => self.dir.insert(backup_dir()?).clone(),
        };
        let relative = real
            .strip_prefix(self.home)
            .or_else(|_| real.strip_prefix("/"))
            .unwrap_or(real);
        let parent = private_dirs(&dir, relative.parent().unwrap_or(Path::new("")))?;
        let name = relative.file_name().context("a backup needs a file name")?;
        state::write_atomic_nofollow(&parent.join(name), old, false)
    }
}

/// Carry out the plan, printing each step. `undo` (uninstall) drops each file
/// it writes from the manifest instead of recording it, and a step that fails
/// is reported with what to do by hand while the remaining steps still run;
/// install stops at the first failure.
fn apply(plan: &Plan, home: &Path, skill_dir: &Path, undo: bool) -> Result<Applied> {
    let mut store = Store::open()?;
    if !undo {
        store.check()?;
    }
    let mut backups = Backups { home, dir: None };
    let mut applied = Applied { made: 0, failed: 0 };
    for step in &plan.0 {
        if let Action::Note = step.action {
            println!("{}", step.text);
            continue;
        }
        match apply_step(step, &mut store, &mut backups, skill_dir, undo) {
            Ok(true) => {
                println!("{}", step.text);
                applied.made += 1;
            }
            Ok(false) => {}
            Err(error) if undo => {
                println!(
                    "warning: this step failed: {}: {error:#}; {}",
                    step.text,
                    by_hand(&step.action)
                );
                applied.failed += 1;
            }
            Err(error) => return Err(error),
        }
    }
    let finish = || -> Result<()> {
        if backups.dir.is_some() {
            prune_backups()?;
        }
        if undo {
            store.remove_dirs()?;
            store.finish()?;
        }
        Ok(())
    };
    match finish() {
        Err(error) if undo => {
            println!("warning: {error:#}");
            applied.failed += 1;
        }
        other => other?,
    }
    Ok(applied)
}

/// What a user can do instead of a failed uninstall step.
fn by_hand(action: &Action) -> String {
    let quoted = |path: &Path| shell_quote(&path.to_string_lossy());
    match action {
        Action::ClaudeRemove => {
            format!("remove it by hand: claude mcp remove --scope user {SERVER}")
        }
        Action::File { real, .. } => format!(
            "remove grovekeeper's entries from {} by hand, or fix the error and run uninstall again",
            real.display()
        ),
        Action::Delete { real, .. } => format!("delete it by hand: rm {}", quoted(real)),
        Action::Unlink { link } => format!("remove it by hand: rm {}", quoted(link)),
        Action::RemoveSkill { dir } => format!("remove it by hand: rm -r {}", quoted(dir)),
        _ => "fix the error and run the command again".into(),
    }
}

/// One step; `false` when it was skipped (printed here).
fn apply_step(
    step: &Step,
    store: &mut Store,
    backups: &mut Backups,
    skill_dir: &Path,
    undo: bool,
) -> Result<bool> {
    let skipped = |real: &Path| {
        println!(
            "{}: skipped, {} changed while this ran; run the command again",
            step.text,
            real.display()
        );
        Ok(false)
    };
    match &step.action {
        Action::Note => return Ok(false),
        Action::Skill { path } => {
            let data = state::data_dir()?;
            private_dirs(&data, skill_dir.strip_prefix(&data)?)?;
            state::write_atomic_nofollow(path, SKILL.as_bytes(), true)?;
        }
        Action::File { real, old, new } => {
            // Something else (often the harness itself) may have written it since.
            if read_optional(real)? != *old {
                return skipped(real);
            }
            if !undo {
                store.remember(real, old.as_deref())?;
            }
            let mode = fs::metadata(real).ok().map(|m| m.permissions());
            if let Some(old) = old {
                backups.save(real, old)?;
            }
            if let Some(parent) = real.parent() {
                store.create_dirs(parent)?;
            }
            state::write_atomic_nofollow(real, new, true)?;
            if let Some(mode) = mode {
                fs::set_permissions(real, mode)
                    .with_context(|| format!("cannot restore the mode of {}", real.display()))?;
            }
            if undo {
                store.forget(real)?;
            } else {
                store.written(real, new)?;
            }
        }
        Action::Delete { real, old } => {
            if read_optional(real)?.as_ref() != Some(old) {
                return skipped(real);
            }
            backups.save(real, old)?;
            fs::remove_file(real).with_context(|| format!("cannot remove {}", real.display()))?;
            store.forget(real)?;
        }
        Action::Link { link, target } => {
            if let Some(parent) = link.parent() {
                store.create_dirs(parent)?;
            }
            state::symlink(target, link)?;
        }
        Action::Unlink { link } => {
            fs::remove_file(link).with_context(|| format!("cannot remove {}", link.display()))?;
        }
        Action::Claude { server } => register_claude(server)?,
        Action::ClaudeRemove => unregister_claude()?,
        Action::RemoveSkill { dir } => {
            let file = dir.join("SKILL.md");
            if fs::symlink_metadata(&file).is_ok() {
                fs::remove_file(&file)
                    .with_context(|| format!("cannot remove {}", file.display()))?;
            }
            if let Err(error) = fs::remove_dir(dir) {
                println!("{}: kept, {error} (other files are in it)", dir.display());
            }
            // `<data>/skills`, unless something else is in it.
            if let Some(parent) = dir.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok(true)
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

fn unregister_claude() -> Result<()> {
    let claude = find_on_path("claude").context("the claude command is no longer on PATH")?;
    let removed = Command::new(&claude)
        .args(["mcp", "remove", "--scope", "user", SERVER])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run {}", claude.display()))?;
    if !removed.status.success() {
        bail!(
            "claude mcp remove failed ({}): {}",
            removed.status,
            String::from_utf8_lossy(&removed.stderr).trim()
        );
    }
    Ok(())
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

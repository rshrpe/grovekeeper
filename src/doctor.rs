//! `grovekeeper doctor`: a read-only report of how this installation is wired
//! up, with problems listed as findings. It reads the configuration, the
//! harness files under the home directory, the registry, one repository's Git
//! configuration and the metrics database; it writes nothing, builds no graph
//! and runs no program other than `git`.

use crate::harness::{self, Harness};
use crate::install::{self, END, START};
use crate::policy::{self, Mode, SessionMode};
use crate::{config, git, graph, hooks, metrics, registry, state};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// The report for the repository containing `path` (it need not be one).
pub fn report(path: &Path) -> Value {
    let mut findings = Vec::new();
    let bin = hooks::current_bin().ok();
    let mut report = Map::new();
    report.insert("version".into(), env!("CARGO_PKG_VERSION").into());
    report.insert("binary".into(), json!(bin));
    report.insert("config".into(), configuration(&mut findings));
    let mut harnesses = Map::new();
    match harness::all() {
        Ok(all) => {
            for h in &all {
                harnesses.insert(
                    h.name.into(),
                    harness_report(h, bin.as_deref(), &mut findings),
                );
            }
        }
        Err(error) => findings.push(format!("harnesses: {error:#}")),
    }
    report.insert("harnesses".into(), harnesses.into());
    let (repository, common) = repository(path, &mut findings);
    report.insert(
        "repositories".into(),
        registered(common.as_deref(), &mut findings),
    );
    report.insert("repository".into(), repository);
    report.insert("metrics".into(), metrics_report(&mut findings));
    report.insert("findings".into(), json!(findings));
    report.into()
}

/// The report as indented `key: value` lines, findings last.
pub fn print(report: &Value) {
    fn scalar(value: &Value) -> Option<String> {
        match value {
            Value::Null => Some("-".into()),
            Value::String(text) => Some(text.clone()),
            Value::Array(items) if items.is_empty() => Some("none".into()),
            Value::Object(map) if map.is_empty() => Some("none".into()),
            Value::Array(items) => items
                .iter()
                .map(|item| match item {
                    Value::Array(_) | Value::Object(_) => None,
                    other => scalar(other),
                })
                .collect::<Option<Vec<_>>>()
                .map(|items| items.join(", ")),
            Value::Object(_) => None,
            other => Some(other.to_string()),
        }
    }
    fn walk(value: &Value, depth: usize) {
        let indent = "  ".repeat(depth);
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    match scalar(value) {
                        Some(text) => println!("{indent}{key}: {text}"),
                        None => {
                            println!("{indent}{key}:");
                            walk(value, depth + 1);
                        }
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    match scalar(item) {
                        Some(text) => println!("{indent}- {text}"),
                        None => {
                            println!("{indent}-");
                            walk(item, depth + 1);
                        }
                    }
                }
            }
            other => println!("{indent}{}", scalar(other).unwrap_or_default()),
        }
    }
    let mut body = report.clone();
    let findings = body
        .as_object_mut()
        .and_then(|map| map.remove("findings"))
        .unwrap_or_default();
    walk(&body, 0);
    let findings = findings.as_array().cloned().unwrap_or_default();
    if findings.is_empty() {
        println!("findings: none");
    } else {
        println!("findings:");
        for finding in findings {
            println!("  - {}", finding.as_str().unwrap_or_default());
        }
    }
}

fn configuration(findings: &mut Vec<String>) -> Value {
    let path = config::path().ok();
    let mut report = json!({
        "path": path,
        "exists": path.as_deref().is_some_and(Path::exists),
        "memory_vault": null,
        "notices": [],
        "error": null,
    });
    match config::load() {
        Ok(config) => {
            for notice in &config.notices {
                findings.push(format!("config: {notice}"));
            }
            report["memory_vault"] = json!(config.memory_vault);
            report["notices"] = json!(config.notices);
        }
        Err(error) => {
            findings.push(format!("config: {error:#}"));
            report["error"] = format!("{error:#}").into();
        }
    }
    report
}

/// What install would have set up for one harness, as it is now.
fn harness_report(h: &Harness, bin: Option<&Path>, findings: &mut Vec<String>) -> Value {
    let name = h.name;
    if !h.home_marker.is_dir() {
        return json!({
            "detected": false,
            "rules": null,
            "mcp": null,
            "hooks": null,
            "skill": null,
        });
    }
    let install_hint = "run `grovekeeper install`";
    let rules = match fs::read_to_string(&h.rules_file) {
        Err(_) => "no rules file",
        Ok(text) => match (text.matches(START).count(), text.matches(END).count()) {
            (0, 0) => "absent",
            (1, 1) if text.find(START) < text.find(END) => "present",
            _ => "damaged",
        },
    };
    match rules {
        "present" => {}
        "damaged" => findings.push(format!(
            "{name}: the grovekeeper markers in {} are damaged; fix them by hand",
            h.rules_file.display()
        )),
        _ => findings.push(format!(
            "{name}: no grovekeeper block in {}; {install_hint}",
            h.rules_file.display()
        )),
    }
    let rules = json!({ "file": h.rules_file, "block": rules });

    let mcp = match mcp_command(h) {
        Err(error) => {
            findings.push(format!(
                "{name}: cannot read {}: {error:#}",
                h.mcp_config.display()
            ));
            json!({ "registered": null, "command": null, "this_binary": null, "error": format!("{error:#}") })
        }
        Ok(None) => {
            findings.push(format!(
                "{name}: the grovekeeper MCP server is not registered; {install_hint}"
            ));
            json!({ "registered": false, "command": null, "this_binary": null, "error": null })
        }
        Ok(Some(command)) => {
            let path = PathBuf::from(&command);
            let this = bin.is_some_and(|bin| path.canonicalize().is_ok_and(|p| p == bin));
            if !hooks::is_executable(&path) {
                findings.push(format!(
                    "{name}: the MCP server runs {command}, which does not exist; {install_hint}"
                ));
            } else if !this {
                findings.push(format!(
                    "{name}: the MCP server runs {command}, not this binary; {install_hint} with this one"
                ));
            }
            json!({ "registered": true, "command": command, "this_binary": this, "error": null })
        }
    };

    let hooks = match &h.hook_config {
        // The harness runs no shell-command hooks.
        None => json!({ "file": null, "entries": [], "error": null }),
        Some(file) => match read_json(file) {
            Err(error) => {
                findings.push(format!("{name}: cannot read {}: {error:#}", file.display()));
                json!({ "file": file, "entries": [], "error": format!("{error:#}") })
            }
            Ok(value) => {
                let entries: Vec<String> = install::hook_commands(&value)
                    .into_iter()
                    .map(|(_, command)| {
                        let (program, rest) = install::split_word(command);
                        if !hooks::is_executable(Path::new(&program)) {
                            findings.push(format!(
                                "{name}: a hook in {} runs {program}, which does not exist; {install_hint}",
                                file.display()
                            ));
                        }
                        rest.trim().to_string()
                    })
                    .collect();
                json!({ "file": file, "entries": entries, "error": null })
            }
        },
    };

    let skill = state::data_path()
        .ok()
        .map(|data| data.join("skills").join(install::SERVER));
    let mut links = Vec::new();
    for dir in &h.skill_dirs {
        let link = dir.join(install::SERVER);
        let found = match fs::read_link(&link) {
            Ok(target) if Some(&target) == skill.as_ref() && target.join("SKILL.md").is_file() => {
                "ok".to_string()
            }
            Ok(target) if Some(&target) == skill.as_ref() => "broken (the skill is missing)".into(),
            Ok(target) => format!("links to {}", target.display()),
            Err(_) if fs::symlink_metadata(&link).is_ok() => "not a link".into(),
            Err(_) => "missing".into(),
        };
        if found != "ok" {
            findings.push(format!(
                "{name}: skill link {}: {found}; {install_hint}",
                link.display()
            ));
        }
        links.push(json!({ "link": link, "state": found }));
    }
    let omp_custom_directories = (name == "omp").then(|| {
        let config = h.home_marker.join("config.yml");
        let text = fs::read_to_string(&config).unwrap_or_default();
        let listed = match (&skill, state::home()) {
            (Some(skill), Ok(home)) => {
                install::omp_discovers(skill.parent().unwrap_or(skill), &text, &home)
            }
            _ => false,
        };
        if !listed {
            findings.push(format!(
                "omp: skills.customDirectories in {} does not list grovekeeper's skills directory; \
                 `grovekeeper install` prints the line to add",
                config.display()
            ));
        }
        listed
    });

    json!({
        "detected": true,
        "rules": rules,
        "mcp": mcp,
        "hooks": hooks,
        // Links in the harness's skill directories (none for a harness that
        // reads the skill from the path its rules give, or OMP's own list).
        "skill": { "links": links, "omp_custom_directories": omp_custom_directories },
    })
}

fn read_json(path: &Path) -> anyhow::Result<Value> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(error.into()),
    }
}

/// The command of our MCP server entry, if registered.
fn mcp_command(h: &Harness) -> anyhow::Result<Option<String>> {
    let server = match h.name {
        "claude" => install::claude_server(&h.mcp_config),
        "codex" => {
            let text = match fs::read_to_string(&h.mcp_config) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let table: toml::Table = toml::from_str(&text)?;
            return Ok(table
                .get("mcp_servers")
                .and_then(|servers| servers.get(install::SERVER))
                .and_then(|server| server.get("command"))
                .and_then(toml::Value::as_str)
                .map(String::from));
        }
        _ => read_json(&h.mcp_config)?
            .get("mcpServers")
            .and_then(|servers| servers.get(install::SERVER))
            .cloned(),
    };
    Ok(server
        .and_then(|server| server.get("command").cloned())
        .and_then(|command| command.as_str().map(String::from)))
}

/// The text of the finding for hooks that no longer work as installed.
fn hooks_conflict(conflict: &str, mode: Option<Mode>) -> String {
    let mode = mode
        .filter(|mode| matches!(mode, Mode::Graph | Mode::Memory))
        .map_or("<mode>", Mode::name);
    format!(
        "git hooks conflict: {conflict}. Another tool reset core.hooksPath (or the repository moved); \
         re-run `grovekeeper enable {mode} --hooks`, or drop `--hooks`. After a reset, run \
         `grovekeeper enable off` first: it is the only way to remove the hooks, and it also deletes \
         this repository's graphs and caches (they rebuild) and sets grovekeeper.mode to off until \
         `grovekeeper enable {mode}` (with or without `--hooks`)"
    )
}

/// PATH's repository and its common directory.
fn repository(path: &Path, findings: &mut Vec<String>) -> (Value, Option<PathBuf>) {
    let root = match git::root(path) {
        Ok(root) => root,
        Err(error) => {
            let mut report = repository_shape(path);
            report["reason"] = format!("{error:#}").into();
            return (report, None);
        }
    };
    let common = match git::common_dir(&root) {
        Ok(common) => common,
        Err(error) => {
            findings.push(format!("repository {}: {error:#}", root.display()));
            let mut report = repository_shape(&root);
            report["reason"] = format!("{error:#}").into();
            return (report, None);
        }
    };
    let mut report = repository_shape(&root);
    report["is_repository"] = true.into();
    let policy = policy::get(&root, SessionMode::Default, false);
    let mode = policy.as_ref().ok().and_then(|p| p.saved_mode);
    let graph_allowed = policy
        .as_ref()
        .is_ok_and(|p| matches!(p.effective_mode, Mode::Graph | Mode::Memory));
    report["policy"] = match &policy {
        Ok(policy) => json!({
            "state": policy.state,
            "effective_mode": policy.effective_mode,
            "general_memory": policy.general_memory,
            "reason": policy.reason,
        }),
        Err(error) => {
            findings.push(format!("repository policy: {error:#}"));
            Value::Null
        }
    };

    report["git_hooks"] = match hooks::status(&root) {
        Ok(status) => {
            if let Some(conflict) = &status.conflict {
                findings.push(hooks_conflict(conflict, mode));
            } else if status.installed && !status.bin_exists {
                findings.push(format!(
                        "git hooks run {}, which is missing (Git falls back to the original hooks); run `grovekeeper install`",
                        status.shim_bin.as_deref().unwrap_or(Path::new("?")).display()
                    ));
            }
            if !status.unforwarded.is_empty() {
                findings.push(format!(
                        "git hooks added since `--hooks` are not forwarded: {}; run `grovekeeper enable <mode> --hooks` again",
                        status.unforwarded.join(", ")
                    ));
            }
            json!(status)
        }
        Err(error) => {
            findings.push(format!("git hooks: {error:#}"));
            Value::Null
        }
    };

    report["graph"] = if !graph_allowed {
        json!({ "state": "not_checked", "reason": "graph work is not enabled here" })
    } else {
        let ignore_note = graph::files::ignore_rules(&root).1;
        if let Some(note) = &ignore_note {
            findings.push(format!("graph: {note}"));
        }
        match graph::status_readonly(&root) {
            Ok(status) => json!({
                "state": status.state,
                "reason": status.reason,
                "ignore_file": ignore_note,
            }),
            Err(error) => {
                findings.push(format!("graph: {error:#}"));
                json!({ "state": "error", "reason": format!("{error:#}") })
            }
        }
    };

    let mut leftovers = Vec::new();
    let out = root.join("graphify-out");
    if fs::symlink_metadata(&out).is_ok() {
        leftovers.push((out.clone(), format!("rm -r {}", quote(&out))));
    }
    let old_hooks = common.join("graphify-worktree-hooks");
    if fs::symlink_metadata(&old_hooks).is_ok() {
        leftovers.push((
            old_hooks.clone(),
            format!(
                "with the 0.1 version still installed, `graphify-worktree hooks uninstall` in the repository; \
                 otherwise, if core.hooksPath points into it, restore or unset it \
                 (`git config --unset core.hooksPath`), then rm -r {}",
                quote(&old_hooks)
            ),
        ));
    }
    match git::config_entries(&common, r"^harness\.") {
        Ok(entries) => {
            let keys: std::collections::BTreeSet<String> =
                entries.into_iter().map(|(key, _)| key).collect();
            for key in keys {
                let remove = format!(
                    "git config --file {} --unset-all {key}",
                    quote(&common.join("config"))
                );
                leftovers.push((PathBuf::from(&key), remove));
            }
        }
        Err(error) => findings.push(format!("old Git config keys: {error:#}")),
    }
    for (what, remove) in &leftovers {
        findings.push(format!(
            "old install leftover {}; to remove: {remove}",
            what.display()
        ));
    }
    report["old_install_leftovers"] = leftovers
        .into_iter()
        .map(|(what, remove)| json!({ "what": what, "remove": remove }))
        .collect();
    (report, Some(common))
}

/// Every key of `repository`, unset.
fn repository_shape(path: &Path) -> Value {
    json!({
        "path": path,
        "is_repository": false,
        "reason": null,
        "policy": null,
        "git_hooks": null,
        "graph": null,
        "old_install_leftovers": [],
    })
}

fn quote(path: &Path) -> String {
    state::shell_quote(&path.to_string_lossy())
}

/// The enabled repositories; hooks of each are checked, except `skip` (reported
/// with PATH).
fn registered(skip: Option<&Path>, findings: &mut Vec<String>) -> Value {
    let repos = match registry::load() {
        Ok(registry) => registry.repos,
        Err(error) => {
            findings.push(format!("registry: {error:#}"));
            return json!([]);
        }
    };
    let mut list = Vec::new();
    for repo in &repos {
        let worktree = repo.live_worktree();
        let mode = policy::saved_mode(&repo.common_dir).ok().flatten();
        if repo.hooks
            && Some(repo.common_dir.as_path()) != skip
            && let Some(worktree) = worktree
            && let Ok(status) = hooks::status(worktree)
            && let Some(conflict) = &status.conflict
        {
            findings.push(format!(
                "{}: {}",
                worktree.display(),
                hooks_conflict(conflict, mode)
            ));
        }
        list.push(json!({
            "common_dir": repo.common_dir,
            "worktree": worktree,
            "mode": mode.map(Mode::name),
            "hooks": repo.hooks,
        }));
    }
    list.into()
}

fn metrics_report(findings: &mut Vec<String>) -> Value {
    let config = config::load().ok();
    let mut report = json!({
        "enabled": config.as_ref().map(|c| c.metrics_enabled),
        "gh": config.as_ref().map(|c| c.metrics_gh),
        "database": { "path": null, "version": null, "error": null },
        "last_collect": null,
    });
    match metrics::store::inspect() {
        Err(error) if metrics::store::is_busy(&error) => {
            report["database"]["error"] = "busy: a collect is writing it".into();
        }
        Err(error) => {
            findings.push(format!("metrics database: {error:#}"));
            report["database"]["error"] = format!("{error:#}").into();
        }
        Ok((path, None)) => {
            report["database"]["path"] = json!(path);
        }
        Ok((path, Some((version, last)))) => {
            if version > metrics::store::SCHEMA_VERSION {
                findings.push(format!(
                    "the metrics database has version {version}, newer than this grovekeeper knows ({}); upgrade grovekeeper",
                    metrics::store::SCHEMA_VERSION
                ));
            }
            report["database"]["path"] = json!(path);
            report["database"]["version"] = version.into();
            let last: Option<Value> = last.and_then(|text| serde_json::from_str(&text).ok());
            report["last_collect"] = last_collect(last.as_ref(), findings);
        }
    }
    report
}

/// The last collect's counts; null when there was none.
fn last_collect(last: Option<&Value>, findings: &mut Vec<String>) -> Value {
    let Some(last) = last else {
        return Value::Null;
    };
    let at = last
        .get("at")
        .and_then(Value::as_i64)
        .and_then(|at| time::OffsetDateTime::from_unix_timestamp(at).ok())
        .and_then(|at| {
            at.format(&time::format_description::well_known::Rfc3339)
                .ok()
        });
    let by_harness = last.get("by_harness").cloned().unwrap_or_else(|| json!({}));
    if let Some(map) = by_harness.as_object() {
        for (name, counts) in map {
            let skipped = counts
                .get("lines_skipped")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if skipped > 0 {
                findings.push(format!(
                    "{name}: {skipped} session line(s) not recognised in the last collect (has its session format changed?)"
                ));
            }
        }
    }
    json!({
        "at": at,
        "unattributed": last.get("unattributed"),
        "lines_skipped": last.get("lines_skipped"),
        "by_harness": by_harness,
    })
}

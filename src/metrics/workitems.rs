//! Work items (a branch with sessions), the recorded events and the evidence
//! rows. Work items are refreshed by a full `metrics collect` and by `evidence`,
//! never by hooks: they run Git, and `gh` (the user's own login) when the
//! repository has a GitHub remote and `[metrics] gh` is not `false`.

use super::checks;
use super::store::{Session, Store, WorkItem};
use crate::{config, git};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SOURCES: [&str; 4] = ["github", "linear", "code-review", "other"];
const SEVERITIES: [&str; 5] = ["critical", "high", "medium", "low", "unclassified"];

/// Check a recorded event against its fixed schema and return it normalised.
/// Anything else (unknown kind, unknown or missing field, wrong type) is rejected.
pub fn validate_event(kind: &str, payload: &Value) -> Result<Value> {
    let Some(object) = payload.as_object() else {
        bail!("the event payload must be a JSON object");
    };
    let only = |fields: &[&str]| -> Result<()> {
        for key in object.keys() {
            if !fields.contains(&key.as_str()) {
                bail!("unknown field {key:?} for event {kind}");
            }
        }
        for field in fields {
            if !object.contains_key(*field) {
                bail!("missing field {field:?} for event {kind}");
            }
        }
        Ok(())
    };
    match kind {
        "task_category" => {
            only(&["category"])?;
            let category = object["category"].as_str().unwrap_or("");
            if category.is_empty()
                || category.len() > 32
                || !category
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                bail!("category must match [a-z0-9-]{{1,32}}");
            }
            Ok(serde_json::json!({ "category": category }))
        }
        "review_findings" => {
            only(&["source", "counts"])?;
            let source = object["source"].as_str().unwrap_or("");
            if !SOURCES.contains(&source) {
                bail!("source must be one of {}", SOURCES.join(", "));
            }
            let Some(counts) = object["counts"].as_object().filter(|c| !c.is_empty()) else {
                bail!("counts must be a non-empty object");
            };
            let mut clean = Map::new();
            for (severity, count) in counts {
                if !SEVERITIES.contains(&severity.as_str()) {
                    bail!(
                        "unknown severity {severity:?}; use {}",
                        SEVERITIES.join(", ")
                    );
                }
                let Some(count) = count.as_u64().filter(|n| *n <= u32::MAX as u64) else {
                    bail!("count for {severity} must be a non-negative integer");
                };
                clean.insert(severity.clone(), count.into());
            }
            Ok(serde_json::json!({ "source": source, "counts": clean }))
        }
        _ => bail!("unknown event kind {kind:?}; use task_category or review_findings"),
    }
}

impl Store {
    /// Record a validated event for a repository, branch or session.
    pub fn record_event(
        &self,
        kind: &str,
        repo_key: &str,
        branch: Option<&str>,
        session_id: Option<&str>,
        payload: &Value,
    ) -> Result<()> {
        let payload = validate_event(kind, payload)?;
        self.insert_event(
            super::optout::now(),
            kind,
            repo_key,
            branch,
            session_id,
            &payload,
        )
    }
}

/// Git's answer to `args` run in the clone, trimmed, only when it succeeded.
fn git_out(common: &Path, args: &[&str]) -> Option<String> {
    let output = git::run(common, args).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn resolve(common: &Path, reference: &str) -> Option<String> {
    let spec = format!("{reference}^{{commit}}");
    git_out(
        common,
        &["rev-parse", "--verify", "--end-of-options", &spec],
    )
}

/// The default branch's name and the refs that hold it (local, then remote).
fn default_branch(common: &Path) -> Option<(String, Vec<(String, String)>)> {
    let name = git_out(
        common,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    )
    .and_then(|r| r.strip_prefix("refs/remotes/origin/").map(str::to_string))
    .or_else(|| {
        ["main", "master"]
            .into_iter()
            .find(|n| {
                resolve(common, &format!("refs/heads/{n}")).is_some()
                    || resolve(common, &format!("refs/remotes/origin/{n}")).is_some()
            })
            .map(str::to_string)
    })?;
    let refs: Vec<(String, String)> = [
        format!("refs/heads/{name}"),
        format!("refs/remotes/origin/{name}"),
    ]
    .into_iter()
    .filter_map(|r| resolve(common, &r).map(|sha| (r, sha)))
    .collect();
    (!refs.is_empty()).then_some((name, refs))
}

/// Owner and name of the GitHub repository behind the clone's remotes.
fn github_repo(common: &Path) -> Option<(String, String)> {
    let pattern = regex::Regex::new(r"github\.com[:/]([^/\s]+)/([^/\s]+?)(?:\.git)?/?$").ok()?;
    let listing = git_out(common, &["config", "--get-regexp", r"^remote\..*\.url$"])?;
    let mut urls: Vec<(&str, &str)> = listing
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect();
    urls.sort_by_key(|(key, _)| *key != "remote.origin.url");
    urls.into_iter().find_map(|(_, url)| {
        let found = pattern.captures(url.trim())?;
        Some((found[1].to_string(), found[2].to_string()))
    })
}

/// How long one `gh` call may take before it counts as failed.
const GH_TIMEOUT: Duration = Duration::from_secs(20);

/// Run `gh` as the user, with every `GIT_*` variable removed and prompts off.
/// A missing or failing `gh`, or one still running after `GH_TIMEOUT` (it is
/// killed), is `None`.
fn gh(args: &[&str]) -> Option<String> {
    let mut command = Command::new("gh");
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Read while waiting, so a full pipe cannot stall `gh`.
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut stdout, &mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + GH_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?.ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Pr {
    number: u64,
    #[serde(rename = "headRefName")]
    head: String,
    #[serde(rename = "createdAt")]
    created: String,
    #[serde(rename = "mergedAt")]
    merged: Option<String>,
    #[serde(rename = "mergeCommit")]
    merge_commit: Option<Oid>,
    reviews: Vec<Review>,
    commits: Vec<Commit>,
    #[serde(rename = "statusCheckRollup")]
    rollup: Vec<Rollup>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Oid {
    oid: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Review {
    state: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Commit {
    #[serde(rename = "committedDate")]
    date: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Rollup {
    conclusion: Option<String>,
    status: Option<String>,
    state: Option<String>,
}

/// The rollup's current result: `failure`, `pending` or `success`; `None` without checks.
fn rollup_result(rollup: &[Rollup]) -> Option<String> {
    if rollup.is_empty() {
        return None;
    }
    let verdict = |r: &Rollup| -> &'static str {
        let word = r
            .conclusion
            .as_deref()
            .filter(|c| !c.is_empty())
            .or(r.state.as_deref())
            .unwrap_or("")
            .to_ascii_uppercase();
        match word.as_str() {
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => "failure",
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => "success",
            _ => "pending",
        }
    };
    let verdicts: Vec<&str> = rollup.iter().map(verdict).collect();
    let result = if verdicts.contains(&"failure") {
        "failure"
    } else if verdicts.contains(&"pending") {
        "pending"
    } else {
        "success"
    };
    Some(result.to_string())
}

/// The pull requests from `branch` (newest few); `None` when `gh` fails. One
/// call per recorded branch: a single call for the whole repository exceeds
/// GitHub's GraphQL node limit once reviews and commits are asked for.
fn pull_requests(owner: &str, name: &str, branch: &str) -> Option<Vec<Pr>> {
    let repo = format!("{owner}/{name}");
    let text = gh(&[
        "pr",
        "list",
        "-R",
        &repo,
        "--head",
        branch,
        "--state",
        "all",
        "--limit",
        "5",
        "--json",
        "number,headRefName,state,createdAt,mergedAt,mergeCommit,reviews,commits,statusCheckRollup",
    ])?;
    serde_json::from_str(&text).ok()
}

fn review_threads(owner: &str, name: &str, number: u64) -> Option<u64> {
    let number = format!("number={number}");
    let owner = format!("owner={owner}");
    let name = format!("name={name}");
    let text = gh(&[
        "api",
        "graphql",
        "-f",
        "query=query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){reviewThreads{totalCount}}}}",
        "-f",
        &owner,
        "-f",
        &name,
        "-F",
        &number,
    ])?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["data"]["repository"]["pullRequest"]["reviewThreads"]["totalCount"].as_u64()
}

/// Rebuild the repository's work items from its sessions, Git and (with
/// `use_gh`, a GitHub remote and a working `gh`) its pull requests. Returns the
/// number of work items. A repository whose directory is gone keeps its items.
pub fn refresh(store: &mut Store, repo_key: &str, use_gh: bool) -> Result<usize> {
    if !super::enabled()? {
        return Ok(0);
    }
    let common = Path::new(repo_key);
    if !common.is_dir()
        || !matches!(
            crate::policy::saved_mode(common),
            Ok(Some(
                crate::policy::Mode::Graph | crate::policy::Mode::Memory
            ))
        )
    {
        return Ok(0);
    }
    let sessions: Vec<Session> = store
        .sessions()?
        .into_iter()
        .filter(|s| s.repo_key == repo_key)
        .collect();
    let default = default_branch(common);
    let default_name = default.as_ref().map(|(name, _)| name.as_str());
    let branches: BTreeSet<&str> = sessions
        .iter()
        .filter_map(|s| s.branch.as_deref())
        .filter(|b| *b != "HEAD" && Some(*b) != default_name)
        .collect();

    let github = if use_gh { github_repo(common) } else { None };
    // Set false once `gh` fails, so a missing or logged-out `gh` is tried once.
    let mut gh_works = github.is_some();
    let now = super::optout::now();

    let mut items = Vec::new();
    for branch in branches {
        let tip = resolve(common, &format!("refs/heads/{branch}"))
            .or_else(|| resolve(common, &format!("refs/remotes/origin/{branch}")));
        let mut item = WorkItem {
            repo_key: repo_key.to_string(),
            branch: branch.to_string(),
            state: "gone".into(),
            refreshed: now,
            ..WorkItem::default()
        };
        if let Some(tip) = &tip {
            item.state = "open".into();
            if let Some((_, refs)) = &default {
                for (reference, _) in refs {
                    let merged = git::run(common, &["merge-base", "--is-ancestor", tip, reference])
                        .is_ok_and(|o| o.status.success());
                    if merged {
                        item.state = "merged".into();
                        let range = format!("{tip}..{reference}");
                        item.merge_commit = git_out(
                            common,
                            &[
                                "log",
                                "--merges",
                                "--ancestry-path",
                                "--reverse",
                                "--format=%H",
                                "--end-of-options",
                                &range,
                            ],
                        )
                        .and_then(|out| out.lines().next().map(str::to_string));
                        break;
                    }
                }
            }
        }
        // The most recent pull request from this branch.
        let prs = match &github {
            Some((owner, name)) if gh_works => {
                let found = pull_requests(owner, name, branch);
                gh_works = found.is_some();
                found
            }
            _ => None,
        };
        let pr = prs.as_ref().and_then(|list| {
            list.iter()
                .filter(|pr| pr.head == branch)
                .max_by_key(|pr| crate::clock::rfc3339_seconds(&pr.created))
        });
        if let Some(pr) = pr {
            item.pr_number = Some(pr.number);
            item.handoff = crate::clock::rfc3339_seconds(&pr.created);
            item.merged_at = pr.merged.as_deref().and_then(crate::clock::rfc3339_seconds);
            if item.merged_at.is_some() {
                item.state = "merged".into();
                if let Some(oid) = pr.merge_commit.as_ref().filter(|o| !o.oid.is_empty()) {
                    item.merge_commit = Some(oid.oid.clone());
                }
            }
            item.checks_latest = rollup_result(&pr.rollup);
            if let Some((owner, name)) = &github {
                item.review_findings = review_threads(owner, name, pr.number).map(|threads| {
                    threads
                        + pr.reviews
                            .iter()
                            .filter(|r| r.state == "CHANGES_REQUESTED")
                            .count() as u64
                });
            }
            if let Some(handoff) = item.handoff {
                item.rework_commits = Some(
                    pr.commits
                        .iter()
                        .filter(|c| {
                            crate::clock::rfc3339_seconds(&c.date).is_some_and(|t| t > handoff)
                        })
                        .count() as u64,
                );
                item.rework_sessions = Some(
                    sessions
                        .iter()
                        .filter(|s| s.branch.as_deref() == Some(branch) && s.started > handoff)
                        .count() as u64,
                );
            }
        }
        if let (Some(sha), Some((_, refs))) = (&item.merge_commit, &default) {
            let text = format!("This reverts commit {sha}");
            item.reverted = refs.iter().any(|(reference, _)| {
                git_out(
                    common,
                    &[
                        "log",
                        "-n1",
                        "--format=%H",
                        "--fixed-strings",
                        "--grep",
                        &text,
                        "--end-of-options",
                        reference,
                    ],
                )
                .is_some_and(|out| !out.is_empty())
            });
        }
        items.push(item);
    }
    let count = items.len();
    store.transaction(|store| store.replace_work_items(repo_key, &items))?;
    Ok(count)
}

/// Refresh every repository with recorded sessions.
pub fn refresh_all(store: &mut Store) -> Result<usize> {
    if !super::enabled()? {
        return Ok(0);
    }
    let use_gh = config::load()?.metrics_gh;
    let keys: BTreeSet<String> = store.sessions()?.into_iter().map(|s| s.repo_key).collect();
    let mut total = 0;
    for key in keys {
        total += refresh(store, &key, use_gh)?;
    }
    Ok(total)
}

fn language(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" => "rust",
        "py" => "python",
        "java" => "java",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "c" | "h" => "c",
        "astro" => "astro",
        "php" => "php",
        "go" => "go",
        "rb" => "ruby",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "cs" => "csharp",
        "css" | "scss" | "sass" | "less" => "css",
        "html" | "htm" => "html",
        "vue" => "vue",
        "svelte" => "svelte",
        "sh" | "bash" => "shell",
        "sql" => "sql",
        _ => return None,
    })
}

/// The category a session would get without a recorded one.
fn inferred_category(exts: &[String]) -> String {
    if exts.is_empty() {
        return "unknown".into();
    }
    if exts.iter().all(|e| e == "md") {
        return "docs".into();
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for ext in exts {
        if let Some(name) = language(ext) {
            *counts.entry(name).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map_or("other", |(name, _)| name)
        .to_string()
}

/// An event belongs to a session by its session id when it has one, else by its branch.
fn mine(event: &super::store::Event, session: &Session) -> bool {
    match &event.session_id {
        Some(id) => *id == session.id,
        None => session.branch.is_some() && event.branch == session.branch,
    }
}

/// A session's task category and whether it was inferred: the latest recorded
/// `task_category` for the session or its branch, else from the edited files.
pub fn task_category(store: &Store, session: &Session) -> Result<(String, bool)> {
    let latest = store
        .events(&session.repo_key, "task_category")?
        .into_iter()
        .rev()
        .find(|event| mine(event, session))
        .and_then(|event| event.payload["category"].as_str().map(str::to_string));
    Ok(match latest {
        Some(category) => (category, false),
        None => (inferred_category(&session.edited_exts), true),
    })
}

fn cell(text: &str) -> String {
    text.replace('|', "/").replace('\n', " ")
}

fn number(value: Option<u64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |n| n.to_string())
}

/// Recorded review findings for the session or its branch, as text.
fn recorded_findings(store: &Store, session: &Session) -> Result<Option<String>> {
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for event in store.events(&session.repo_key, "review_findings")? {
        let mine = mine(&event, session);
        if !mine {
            continue;
        }
        if let Some(counts) = event.payload["counts"].as_object() {
            for (severity, count) in counts {
                *totals.entry(severity.clone()).or_default() += count.as_u64().unwrap_or(0);
            }
        }
    }
    if totals.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        SEVERITIES
            .iter()
            .filter_map(|s| totals.get(*s).map(|n| format!("{s} {n}")))
            .collect::<Vec<_>>()
            .join(", "),
    ))
}

/// One Markdown table row per session of the branch. Run after `refresh`.
pub fn evidence(store: &Store, repo_key: &str, branch: &str) -> Result<String> {
    let sessions: Vec<Session> = store
        .sessions()?
        .into_iter()
        .filter(|s| s.repo_key == repo_key && s.branch.as_deref() == Some(branch))
        .collect();
    if sessions.is_empty() {
        bail!("no sessions recorded for branch {branch}");
    }
    let item = store
        .work_items()?
        .into_iter()
        .find(|i| i.repo_key == repo_key && i.branch == branch);
    let mut out = String::from(
        "| Session | Task category | Harness / model / effort | Outcome | Rework rounds | \
         Review findings | Checks | User verdict | Notes |\n\
         |---|---|---|---|---|---|---|---|---|\n",
    );
    for session in &sessions {
        let (category, inferred) = task_category(store, session)?;
        let category = if inferred {
            format!("{category} (inferred)")
        } else {
            category
        };
        let outcome = match &item {
            None => "unknown".to_string(),
            Some(item) => {
                let mut text = item.state.clone();
                if item.reverted {
                    text.push_str(", reverted");
                }
                if let Some(pr) = item.pr_number {
                    text.push_str(&format!(" (PR #{pr})"));
                }
                text
            }
        };
        let rework = match &item {
            Some(item) if item.rework_commits.is_some() => format!(
                "{} sessions, {} commits",
                number(item.rework_sessions),
                number(item.rework_commits)
            ),
            _ => "n/a".to_string(),
        };
        let mut findings = Vec::new();
        if let Some(count) = item.as_ref().and_then(|i| i.review_findings) {
            findings.push(format!("PR: {count}"));
        }
        if let Some(text) = recorded_findings(store, session)? {
            findings.push(format!("recorded: {text}"));
        }
        let findings = if findings.is_empty() {
            "n/a".to_string()
        } else {
            findings.join("; ")
        };
        let first_try = match checks::first_try_pass(&session.checks) {
            Some(true) => "first try: pass",
            Some(false) => "first try: fail",
            None => "first try: unknown",
        };
        let mut check = format!("{first_try}, {} runs", session.checks.len());
        if let Some(latest) = item.as_ref().and_then(|i| i.checks_latest.as_deref()) {
            check.push_str(&format!("; PR checks now: {latest}"));
        }
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |  |  |\n",
            cell(&session.id),
            cell(&category),
            cell(&format!(
                "{} / {} / {}",
                session.harness,
                session.model.as_deref().unwrap_or("unknown"),
                session.effort.as_deref().unwrap_or("unknown")
            )),
            cell(&outcome),
            cell(&rework),
            cell(&findings),
            cell(&check),
        ));
    }
    Ok(out)
}

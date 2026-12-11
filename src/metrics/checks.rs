//! Recognising check commands (build, test, lint) among shell tool calls and
//! counting corrected tool errors. Commands are read in memory only; what is
//! kept is the program label from the fixed list below and whether it passed.

use super::ToolCall;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// How many calls after a failure may correct it.
const CORRECTION_WINDOW: usize = 3;

/// One run of a recognised check command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub program: String,
    /// `None` when the command's output was piped, so its exit status is unknown.
    pub passed: Option<bool>,
}

/// The command's unquoted segments, split at `&&`, `||`, `;`, `|` and newlines.
/// Also reports whether a single `|` (a pipe) was seen.
fn segments(command: &str) -> (Vec<String>, bool) {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut piped = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    chars.next();
                }
                current.push(c);
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    current.push(c);
                }
                '\\' => {
                    current.push(c);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                '&' | '|' | ';' | '\n' => {
                    if c == '|' {
                        if chars.peek() == Some(&'|') {
                            chars.next();
                        } else {
                            piped = true;
                        }
                    } else if c == '&' && chars.peek() == Some(&'&') {
                        chars.next();
                    }
                    parts.push(std::mem::take(&mut current));
                }
                _ => current.push(c),
            },
        }
    }
    parts.push(current);
    (parts, piped)
}

/// Whether the command's output goes through an unquoted pipe.
pub fn is_piped(command: &str) -> bool {
    segments(command).1
}

fn basename(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

fn first_non_option<'a>(tokens: &[&'a str]) -> Option<&'a str> {
    tokens.iter().copied().find(|t| !t.starts_with('-'))
}

const UV_VALUED: [&str; 9] = [
    "--extra",
    "--with",
    "--python",
    "-p",
    "--group",
    "--project",
    "--directory",
    "--with-requirements",
    "--env-file",
];
const MAKE_VALUED: [&str; 10] = [
    "-C",
    "-f",
    "-j",
    "-I",
    "-o",
    "-W",
    "-l",
    "--directory",
    "--file",
    "--jobs",
];

/// The tokens that are not options or the values of the given options.
fn positional<'a>(tokens: &[&'a str], valued: &[&str]) -> Vec<&'a str> {
    let mut words = Vec::new();
    let mut iter = tokens.iter();
    while let Some(&token) = iter.next() {
        if valued.contains(&token) {
            iter.next();
        } else if !token.starts_with('-') {
            words.push(token);
        }
    }
    words
}

fn dash_m_pytest(tokens: &[&str]) -> bool {
    tokens.windows(2).any(|w| w == ["-m", "pytest"])
}

fn classify_segment(segment: &str) -> Option<String> {
    let mut tokens: Vec<&str> = segment.split_whitespace().collect();
    // Environment assignments and wrappers in front of the program.
    while let Some(first) = tokens.first() {
        let assignment = first.contains('=') && !first.starts_with(['-', '=', '.', '/']);
        if assignment || matches!(*first, "npx" | "time" | "command") {
            tokens.remove(0);
        } else {
            break;
        }
    }
    let program = basename(tokens.first()?);
    let rest = &tokens[1..];
    match program {
        "cargo" => {
            let sub = first_non_option(
                &rest
                    .iter()
                    .filter(|t| !t.starts_with('+'))
                    .copied()
                    .collect::<Vec<_>>(),
            )?;
            ["build", "test", "check", "clippy"]
                .contains(&sub)
                .then(|| format!("cargo {sub}"))
        }
        "pytest" => Some("pytest".into()),
        "uv" | "poetry" => {
            let words = positional(rest, &UV_VALUED);
            let runs_pytest = words.first() == Some(&"run")
                && (words.get(1) == Some(&"pytest")
                    || (matches!(words.get(1), Some(&"python" | &"python3"))
                        && dash_m_pytest(rest)));
            runs_pytest.then(|| "pytest".to_string())
        }
        "python" | "python3" => dash_m_pytest(rest).then(|| "pytest".to_string()),
        "npm" | "pnpm" | "yarn" | "bun" => {
            let mut args = rest;
            if args.first() == Some(&"run") {
                args = &args[1..];
            }
            let script = args.first()?;
            ["test", "build", "lint", "typecheck", "check"]
                .contains(script)
                .then(|| format!("{program} {script}"))
        }
        "tsc" | "eslint" | "ruff" => Some(program.to_string()),
        "gradle" | "gradlew" => {
            let task = first_non_option(rest)?;
            ["build", "test", "check"]
                .contains(&task)
                .then(|| format!("gradle {task}"))
        }
        "mvn" => {
            let goal = first_non_option(rest)?;
            ["test", "verify", "package"]
                .contains(&goal)
                .then(|| format!("mvn {goal}"))
        }
        "go" => {
            let sub = rest.first()?;
            ["test", "build", "vet"]
                .contains(sub)
                .then(|| format!("go {sub}"))
        }
        "make" => match positional(rest, &MAKE_VALUED).first() {
            None => Some("make".into()),
            Some(&target @ ("test" | "check")) => Some(format!("make {target}")),
            Some(_) => None,
        },
        _ => None,
    }
}

/// The check program a shell command runs (the first recognised segment).
pub fn classify(command: &str) -> Option<String> {
    segments(command).0.iter().find_map(|s| classify_segment(s))
}

/// The recognised check runs among a part's calls, in order.
pub fn runs(calls: &[ToolCall]) -> Vec<CheckRun> {
    calls
        .iter()
        .filter_map(|call| {
            let program = classify(call.command.as_deref()?)?;
            Some(CheckRun {
                program,
                passed: (!call.piped).then_some(!call.failed),
            })
        })
        .collect()
}

fn classify_call(call: &ToolCall) -> Option<String> {
    classify(call.command.as_deref()?)
}

/// What counts as the same shell program: the check label, else the first word.
fn program_of(call: &ToolCall) -> Option<String> {
    let command = call.command.as_deref()?;
    classify(command).or_else(|| command.split_whitespace().next().map(str::to_string))
}

/// Failures followed within three calls by a success of the same tool (the
/// same program for shell calls).
pub fn count_corrected(calls: &[ToolCall]) -> u32 {
    let mut corrected = 0;
    for (i, call) in calls.iter().enumerate() {
        if !call.failed {
            continue;
        }
        let program = program_of(call);
        let fixed = calls[i + 1..].iter().take(CORRECTION_WINDOW).any(|next| {
            next.tool == call.tool
                    && !next.failed
                    // A piped check run has an unknown result: no proof of success.
                    && !(next.piped && classify_call(next).is_some())
                    && program_of(next) == program
        });
        corrected += u32::from(fixed);
    }
    corrected
}

/// Whether every program's first run passed. Runs with an unknown (piped)
/// result are left out first; `None` when nothing is left.
pub fn first_try_pass(runs: &[CheckRun]) -> Option<bool> {
    let mut seen = HashSet::new();
    let mut result = None;
    for run in runs {
        let Some(passed) = run.passed else { continue };
        if seen.insert(run.program.as_str()) {
            result = Some(result.unwrap_or(true) && passed);
        }
    }
    result
}

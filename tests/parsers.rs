//! Session parsers on hand-written fixtures (invented values only).

use grovekeeper::metrics::{ParseResult, SessionPart, claude, codex, omp};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Point HOME and the XDG directories at a temporary directory for this test
/// process (the parsers read none of them; this keeps the rule for every test).
fn isolate() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        for (key, sub) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_DATA_HOME", "data"),
        ] {
            unsafe { std::env::set_var(key, dir.path().join(sub)) };
        }
        dir
    });
}

fn fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions/claude/parse")
        .join(path)
}

fn parse_session(file: &str) -> (Vec<SessionPart>, u64) {
    isolate();
    let (id, files) = claude::session_files(&fixture(file)).expect("a session file");
    let result = claude::parse(&id, &files).unwrap();
    (result.parts, result.lines_skipped)
}

#[test]
fn subagent_transcripts_join_their_session_and_usage_counts_once_per_message() {
    isolate();
    let main = "-work-alpha/5e5510a1-0000-4000-8000-00000000a001.jsonl";
    let agent = "-work-alpha/5e5510a1-0000-4000-8000-00000000a001/subagents/agent-a0f1.jsonl";
    // Either file names the same session with both files, main first.
    let (id, files) = claude::session_files(&fixture(agent)).unwrap();
    assert_eq!(id, "5e5510a1-0000-4000-8000-00000000a001");
    assert_eq!(files, vec![fixture(main), fixture(agent)]);
    assert_eq!(claude::session_files(&fixture(main)).unwrap().1, files);

    let (parts, skipped) = parse_session(main);
    assert_eq!(skipped, 0);
    assert_eq!(parts.len(), 1);
    let part = &parts[0];
    assert_eq!(part.id, "5e5510a1-0000-4000-8000-00000000a001");
    assert_eq!(part.harness, "claude");
    assert_eq!(part.cwd, Path::new("/work/alpha"));
    // msg_alpha_1 (three lines) + msg_alpha_2 + msg_sub_1 (two lines).
    assert_eq!(part.turns, 3);
    assert_eq!(part.tokens_in, 10 + 4 + 3);
    assert_eq!(part.tokens_out, 20 + 6 + 7);
    assert_eq!(part.tokens_cache, 105 + 200 + 50);
    assert_eq!(part.model.as_deref(), Some("model-one"));
    assert_eq!(part.effort.as_deref(), Some("high"));
    assert_eq!(part.branch.as_deref(), Some("feature/kettle"));
    assert_eq!(part.edited_exts.iter().collect::<Vec<_>>(), ["rs"]);
    let tools: Vec<(&str, bool, bool)> = part
        .tool_calls
        .iter()
        .map(|c| (c.tool.as_str(), c.failed, c.piped))
        .collect();
    assert_eq!(
        tools,
        [
            ("Bash", true, true),
            ("Edit", false, false),
            ("Grep", false, false)
        ]
    );
    assert_eq!(
        part.tool_calls[0].command.as_deref(),
        Some("make check | tail -5")
    );
    assert!(!part.opted_out);
    // 2026-01-05T10:00:00Z .. 10:01:09Z
    assert_eq!(part.started, 1_767_607_200);
    assert_eq!(part.ended, 1_767_607_269);
}

#[test]
fn a_session_that_changes_cwd_has_one_part_per_directory() {
    let (parts, skipped) = parse_session("-work-mixed/5e5510a1-0000-4000-8000-00000000b002.jsonl");
    assert_eq!(skipped, 0);
    assert_eq!(parts.len(), 2);
    let (alpha, beta) = (&parts[0], &parts[1]);
    assert_eq!(alpha.cwd, Path::new("/work/alpha"));
    assert_eq!(beta.cwd, Path::new("/work/beta/lib"));
    assert_eq!(
        (
            alpha.turns,
            alpha.tokens_in,
            alpha.tokens_out,
            alpha.tokens_cache
        ),
        (1, 1, 2, 7)
    );
    assert_eq!(
        (
            beta.turns,
            beta.tokens_in,
            beta.tokens_out,
            beta.tokens_cache
        ),
        (1, 10, 20, 70)
    );
    assert_eq!(alpha.branch.as_deref(), Some("main"));
    assert_eq!(beta.branch.as_deref(), Some("trunk"));
    assert!(alpha.edited_exts.is_empty());
    assert_eq!(beta.edited_exts.iter().collect::<Vec<_>>(), ["md"]);
    assert!(alpha.ended <= beta.started);
}

#[test]
fn unknown_records_and_a_truncated_last_line_are_counted_not_fatal() {
    let (parts, skipped) = parse_session("-work-broken/5e5510a1-0000-4000-8000-00000000c003.jsonl");
    assert_eq!(skipped, 2);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].turns, 1);
    assert_eq!(parts[0].tokens_in, 5);
}

#[test]
fn checks_corrections_and_first_try_pass_are_read_from_shell_calls() {
    use grovekeeper::metrics::checks;
    let (parts, skipped) = parse_session("-work-checks/5e5510a1-0000-4000-8000-00000000d004.jsonl");
    assert_eq!(skipped, 0);
    let calls = &parts[0].tool_calls;
    assert_eq!(calls.len(), 4);
    // The failed `cargo test` is followed by a passing one: one correction.
    assert_eq!(checks::count_corrected(calls), 1);
    // The piped run has an unknown result and is left out; a quoted `|` is no pipe.
    let runs = checks::runs(calls);
    let seen: Vec<(&str, Option<bool>)> = runs
        .iter()
        .map(|r| (r.program.as_str(), r.passed))
        .collect();
    assert_eq!(
        seen,
        [
            ("cargo test", Some(false)),
            ("cargo test", Some(true)),
            ("cargo test", None)
        ]
    );
    assert_eq!(checks::first_try_pass(&runs), Some(false));
}

fn sessions_fixture(harness: &str, path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions")
        .join(harness)
        .join("parse")
        .join(path)
}

fn parse_codex(path: &str) -> ParseResult {
    isolate();
    let (id, files) = codex::session_files(&sessions_fixture("codex", path)).expect("a rollout");
    codex::parse(&id, &files).unwrap()
}

fn parse_omp(path: &str) -> ParseResult {
    isolate();
    let (id, files) = omp::session_files(&sessions_fixture("omp", path)).expect("a session");
    omp::parse(&id, &files).unwrap()
}

#[test]
fn codex_token_totals_are_cumulative_and_split_per_directory() {
    let result = parse_codex(
        "2026/01/05/rollout-2026-01-05T10-00-00-5e5510a1-0000-4000-8000-00000000e005.jsonl",
    );
    // The mystery record and the truncated last line.
    assert_eq!(result.lines_skipped, 2);
    assert_eq!(result.id, "5e5510a1-0000-4000-8000-00000000e005");
    assert_eq!(result.parts.len(), 2);
    let (alpha, beta) = (&result.parts[0], &result.parts[1]);
    assert_eq!(alpha.cwd, Path::new("/work/alpha"));
    assert_eq!(beta.cwd, Path::new("/work/beta/lib"));
    // Totals 100/40+10/20, a repeat of it, then 250/100+10/60: input includes the
    // cache, so new input is input - cache; a repeated total counts nothing.
    assert_eq!(
        (
            alpha.turns,
            alpha.tokens_in,
            alpha.tokens_out,
            alpha.tokens_cache
        ),
        (2, 140, 60, 110)
    );
    // Then 300/100+10/100: the increase only.
    assert_eq!(
        (
            beta.turns,
            beta.tokens_in,
            beta.tokens_out,
            beta.tokens_cache
        ),
        (1, 50, 40, 0)
    );
    // Over both parts the sums equal the final event's totals.
    assert_eq!(
        alpha.tokens_in + beta.tokens_in + alpha.tokens_cache + beta.tokens_cache,
        300
    );
    assert_eq!(alpha.tokens_out + beta.tokens_out, 100);
    assert_eq!(alpha.model.as_deref(), Some("model-codex"));
    assert_eq!(alpha.effort.as_deref(), Some("high"));
    assert_eq!(alpha.branch.as_deref(), Some("feature/kettle"));
    // The session's branch is not another directory's.
    assert_eq!(beta.branch, None);
    assert_eq!(alpha.edited_exts.iter().collect::<Vec<_>>(), ["rs"]);
    let tools: Vec<(&str, bool, bool)> = alpha
        .tool_calls
        .iter()
        .map(|c| (c.tool.as_str(), c.failed, c.piped))
        .collect();
    assert_eq!(
        tools,
        [
            ("shell", true, true),
            ("file_change", false, false),
            ("mcp__graphify__memory_search", true, false)
        ]
    );
    assert_eq!(
        alpha.tool_calls[0].command.as_deref(),
        Some("cargo test | tail -3")
    );
    assert!(!alpha.opted_out);
}

#[test]
fn codex_opt_out_is_read_under_both_server_names() {
    let grovekeeper = parse_codex(
        "2026/01/05/rollout-2026-01-05T10-00-00-6e5510a1-0000-4000-8000-0000000000e1.jsonl",
    );
    assert!(grovekeeper.parts[0].opted_out);
    assert_eq!(grovekeeper.lines_skipped, 0);
    // The graphify call has a shape strict typing rejects; the line is skipped
    // but still opts the session out.
    let graphify = parse_codex(
        "2026/01/05/rollout-2026-01-05T10-00-00-6e5510a1-0000-4000-8000-0000000000e2.jsonl",
    );
    assert!(graphify.parts[0].opted_out);
    assert_eq!(graphify.lines_skipped, 1);
    // A response_item function_call whose arguments are a JSON string.
    let call = parse_codex(
        "2026/01/05/rollout-2026-01-05T10-00-00-6e5510a1-0000-4000-8000-0000000000e3.jsonl",
    );
    assert!(call.parts[0].opted_out);
    assert_eq!(call.lines_skipped, 0);
}

#[test]
fn omp_subagent_files_join_their_session_and_messages_count_once() {
    let stem = "2026-01-05T10-00-00-000Z_5e5510a1-0000-4000-8000-00000000f006";
    let main = format!("-work-alpha/{stem}.jsonl");
    let sub = format!("-work-alpha/{stem}/0-Helper.jsonl");
    let (id, files) = omp::session_files(&sessions_fixture("omp", &sub)).unwrap();
    assert_eq!(id, stem);
    assert_eq!(
        files,
        vec![
            sessions_fixture("omp", &main),
            sessions_fixture("omp", &sub)
        ]
    );

    let result = parse_omp(&main);
    assert_eq!(result.id, "5e5510a1-0000-4000-8000-00000000f006");
    // The mystery record and the truncated last line.
    assert_eq!(result.lines_skipped, 2);
    assert_eq!(result.parts.len(), 1);
    let part = &result.parts[0];
    assert_eq!(part.cwd, Path::new("/work/alpha"));
    // a1, a2 (written twice) and the subagent's s1.
    assert_eq!(part.turns, 3);
    assert_eq!(part.tokens_in, 10 + 4 + 3);
    assert_eq!(part.tokens_out, 20 + 6 + 7);
    assert_eq!(part.tokens_cache, 105 + 200 + 50);
    assert_eq!(part.model.as_deref(), Some("model-omp"));
    assert_eq!(part.effort.as_deref(), Some("high"));
    assert_eq!(part.edited_exts.iter().collect::<Vec<_>>(), ["md", "rs"]);
    let tools: Vec<(&str, bool, bool)> = part
        .tool_calls
        .iter()
        .map(|c| (c.tool.as_str(), c.failed, c.piped))
        .collect();
    assert_eq!(
        tools,
        [
            ("bash", true, true),
            ("write", false, false),
            ("edit", false, false)
        ]
    );
    assert!(!part.opted_out);
}

#[test]
fn omp_opt_out_is_read_under_both_server_names() {
    let grovekeeper = parse_omp(
        "-work-optout/2026-01-05T10-00-00-000Z_6e5510a1-0000-4000-8000-0000000000f1.jsonl",
    );
    assert!(grovekeeper.parts[0].opted_out);
    assert_eq!(grovekeeper.lines_skipped, 0);
    // A message shape strict typing rejects still opts out.
    let graphify = parse_omp(
        "-work-optout/2026-01-05T10-00-00-000Z_6e5510a1-0000-4000-8000-0000000000f2.jsonl",
    );
    assert!(!graphify.parts.is_empty());
    assert!(graphify.parts.iter().all(|p| p.opted_out));
    assert_eq!(graphify.lines_skipped, 1);
}

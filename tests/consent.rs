use grovekeeper::policy::{self, Mode, SessionMode};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn cmd(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("HOME", self.dir.path().join("home"))
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("XDG_STATE_HOME", self.dir.path().join("state"))
            .env("XDG_DATA_HOME", self.dir.path().join("data"))
            .env_remove("GROVEKEEPER_SESSION")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        cmd
    }

    fn git(&self, repo: &Path, args: &[&str]) {
        let status = self
            .cmd("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo(&self, name: &str) -> std::path::PathBuf {
        let repo = self.dir.path().join(name);
        std::fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "-q"]);
        self.git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        );
        repo
    }

    fn gk(&self, args: &[&str]) -> std::process::Output {
        self.cmd(env!("CARGO_BIN_EXE_grovekeeper"))
            .args(args)
            .output()
            .unwrap()
    }

    /// Run grovekeeper, require success and return its JSON output.
    fn gk_json(&self, args: &[&str]) -> serde_json::Value {
        let output = self.gk(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// Write a Claude Code session from a fixture template into the temporary
    /// home, replacing each `{{KEY}}`. Returns the file.
    fn session(&self, template: &str, sid: &str, values: &[(&str, &Path)]) -> PathBuf {
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sessions/claude/consent");
        let mut text = std::fs::read_to_string(fixtures.join(template)).unwrap();
        text = text.replace("{{SID}}", sid);
        for (key, value) in values {
            text = text.replace(&format!("{{{{{key}}}}}"), value.to_str().unwrap());
        }
        let project = self.dir.path().join("home/.claude/projects/-test-project");
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join(format!("{sid}.jsonl"));
        std::fs::write(&file, text).unwrap();
        file
    }

    /// Recorded sessions as (id, repo_key) pairs.
    fn recorded(&self) -> Vec<(String, String)> {
        let summary = self.gk_json(&["metrics", "summary"]);
        summary["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["id"].as_str().unwrap().to_string(),
                    s["repo_key"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    /// Every row of every table of the metrics database, as text.
    fn dump(&self) -> String {
        let db = self
            .dir
            .path()
            .join("state/grovekeeper/metrics/metrics.sqlite");
        let conn = rusqlite::Connection::open(db).unwrap();
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut out = String::new();
        for table in tables {
            let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = statement.column_count();
            let mut rows = statement.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                out.push_str(&table);
                for index in 0..columns {
                    use rusqlite::types::ValueRef;
                    let cell = match row.get_ref(index).unwrap() {
                        ValueRef::Null => "NULL".to_string(),
                        ValueRef::Integer(v) => v.to_string(),
                        ValueRef::Real(v) => v.to_string(),
                        ValueRef::Text(v) | ValueRef::Blob(v) => {
                            String::from_utf8_lossy(v).into_owned()
                        }
                    };
                    out.push('|');
                    out.push_str(&cell);
                }
                out.push('\n');
            }
        }
        out
    }
}

fn common_of(repo: &Path) -> String {
    repo.canonicalize()
        .unwrap()
        .join(".git")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn mode_session_once_table() {
    let env = Env::new();
    let repo = env.repo("r");
    // In-process calls inherit this process's environment: point it at the temp
    // directories. This is the only test that mutates it.
    for (key, sub) in [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
    ] {
        unsafe { std::env::set_var(key, env.dir.path().join(sub)) };
    }
    unsafe { std::env::remove_var("GROVEKEEPER_SESSION") };
    let stored = [
        None,
        Some("off"),
        Some("graph"),
        Some("memory"),
        Some("bogus"),
    ];
    for stored in stored {
        let _ = env
            .cmd("git")
            .arg("-C")
            .arg(&repo)
            .args(["config", "--unset-all", "grovekeeper.mode"])
            .status();
        if let Some(value) = stored {
            env.git(&repo, &["config", "grovekeeper.mode", value]);
        }
        for session in [SessionMode::Default, SessionMode::Off] {
            for once in [false, true] {
                let label = format!("{stored:?} {session:?} once={once}");
                let got = policy::get(&repo, session, once);
                let graph = policy::require_graph(&repo, session, once).is_ok();
                let memory = policy::require_memory(&repo, session, once).is_ok();
                if stored == Some("bogus") {
                    assert!(got.is_err(), "{label}");
                    assert!(!graph && !memory, "{label}");
                    continue;
                }
                let effective = match (stored, session) {
                    (_, SessionMode::Off) | (None, _) => Mode::Off,
                    (Some("off"), _) => Mode::Off,
                    (Some("graph"), _) => Mode::Graph,
                    _ => Mode::Memory,
                };
                assert_eq!(got.unwrap().effective_mode, effective, "{label}");
                let can_graph = session == SessionMode::Default
                    && (once || matches!(effective, Mode::Graph | Mode::Memory));
                let can_memory =
                    session == SessionMode::Default && (once || effective == Mode::Memory);
                assert_eq!(graph, can_graph, "graph {label}");
                assert_eq!(memory, can_memory, "memory {label}");
            }
        }
    }
}

#[test]
fn environment_session_off_beats_everything() {
    let env = Env::new();
    let repo = env.repo("r");
    env.git(&repo, &["config", "grovekeeper.mode", "memory"]);
    let path = repo.to_str().unwrap();
    assert_eq!(env.gk(&["policy", path]).status.code(), Some(0));
    let mut cmd = env.cmd(env!("CARGO_BIN_EXE_grovekeeper"));
    let output = cmd
        .args(["policy", "--once", path])
        .env("GROVEKEEPER_SESSION", "off")
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["effective_mode"], "off");
}

#[test]
fn enable_registers_and_off_removes_only_own_files() {
    let env = Env::new();
    let repo = env.repo("r");
    let linked = env.dir.path().join("linked");
    env.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            linked.to_str().unwrap(),
            "-b",
            "other",
        ],
    );
    let path = repo.to_str().unwrap();
    assert!(
        env.gk(&["enable", "graph", path, "--no-backfill"])
            .status
            .success()
    );
    let registry =
        std::fs::read_to_string(env.dir.path().join("state/grovekeeper/repos.json")).unwrap();
    assert!(registry.contains("linked"), "{registry}");

    let common = repo.join(".git");
    std::fs::create_dir_all(common.join("grovekeeper/hooks")).unwrap();
    std::fs::create_dir_all(linked.join(".grovekeeper")).unwrap();
    std::fs::write(linked.join("tracked.txt"), "x").unwrap();
    assert!(env.gk(&["enable", "off", path]).status.success());
    assert!(!common.join("grovekeeper").exists());
    assert!(!linked.join(".grovekeeper").exists());
    assert!(linked.join("tracked.txt").exists());
    let registry =
        std::fs::read_to_string(env.dir.path().join("state/grovekeeper/repos.json")).unwrap();
    assert!(!registry.contains("linked"), "{registry}");
}

#[test]
fn queries_are_denied_when_off_or_session_off() {
    let env = Env::new();
    let repo = env.repo("r");
    let path = repo.to_str().unwrap();
    env.git(&repo, &["config", "grovekeeper.mode", "off"]);
    for tool in ["graph_stats", "query_graph", "get_section", "affected"] {
        let output = env.gk(&[tool, path, "--json", r#"{"question":"x","id":"x"}"#]);
        assert_eq!(output.status.code(), Some(5), "{tool} in an off repository");
        let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(json["error"], "denied");
    }
    assert!(!repo.join(".grovekeeper").exists());

    env.git(&repo, &["config", "grovekeeper.mode", "memory"]);
    assert_eq!(env.gk(&["graph_stats", path]).status.code(), Some(0));
    let output = env
        .cmd(env!("CARGO_BIN_EXE_grovekeeper"))
        .args(["graph_stats", "--once", path])
        .env("GROVEKEEPER_SESSION", "off")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
}

#[test]
fn hook_dispatch_in_an_off_repository_builds_nothing() {
    let env = Env::new();
    let repo = env.repo("r");
    let path = repo.to_str().unwrap();
    assert!(
        env.gk(&["enable", "graph", path, "--hooks", "--no-backfill"])
            .status
            .success()
    );
    // Shims left installed by hand while the repository goes back to off.
    env.git(&repo, &["config", "grovekeeper.mode", "off"]);
    assert!(!repo.join(".grovekeeper").exists());
    let hooks = repo.join(".git/grovekeeper/hooks");
    assert!(hooks.join("post-checkout").is_file());
    env.git(&repo, &["checkout", "-q", "-b", "other"]);
    let state = repo.join(".git/grovekeeper");
    let output = env
        .cmd(env!("CARGO_BIN_EXE_grovekeeper"))
        .current_dir(&repo)
        .arg("hook-dispatch")
        .arg(&state)
        .args(["post-checkout", "0", "0", "1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(!repo.join(".grovekeeper").exists());
}

// Review Focus 7: opting out after the fact, and nothing from an off repository.

#[test]
fn only_the_enabled_part_is_stored_and_nothing_names_the_off_repository() {
    let env = Env::new();
    let on = env.repo("on").canonicalize().unwrap();
    let off = env.repo("secret-offrepo-x9q").canonicalize().unwrap();
    assert!(
        env.gk(&["enable", "graph", on.to_str().unwrap()])
            .status
            .success()
    );
    assert!(
        env.gk(&["enable", "off", off.to_str().unwrap()])
            .status
            .success()
    );
    env.session(
        "two-repos.jsonl",
        "7e570001-0000-4000-8000-000000000001",
        &[("ON", &on), ("OFF", &off)],
    );
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["sessions_recorded"], 1);
    assert_eq!(report["parts_skipped_no_consent"], 1);
    let summary = env.gk_json(&["metrics", "summary"]);
    let session = &summary["list"][0];
    assert_eq!(session["repo_key"], common_of(&on));
    assert_eq!(session["turns"], 1);
    assert_eq!(session["tokens_out"], 2);
    assert_eq!(session["branch"], "main");

    let dump = env.dump();
    assert!(dump.contains("sessions|"), "{dump}");
    for needle in [
        off.to_str().unwrap(),
        "secret-offrepo-x9q",
        "offrepo",
        "private-branch",
        "-test-project",
    ] {
        assert!(!dump.contains(needle), "the database names {needle}");
    }
}

#[test]
fn an_old_name_knowledge_session_off_stores_nothing() {
    let env = Env::new();
    let on = env.repo("on").canonicalize().unwrap();
    assert!(
        env.gk(&["enable", "graph", on.to_str().unwrap()])
            .status
            .success()
    );
    env.session(
        "old-optout.jsonl",
        "7e570002-0000-4000-8000-000000000002",
        &[("CWD", &on)],
    );
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["files_scanned"], 1);
    assert_eq!(report["sessions_recorded"], 0);
    assert!(env.recorded().is_empty());
}

#[test]
fn a_matching_interval_marker_deletes_a_recorded_session() {
    let env = Env::new();
    let on = env.repo("on").canonicalize().unwrap();
    assert!(
        env.gk(&["enable", "graph", on.to_str().unwrap()])
            .status
            .success()
    );
    let sid = "7e570003-0000-4000-8000-000000000003";
    env.session("one-cwd.jsonl", sid, &[("CWD", &on)]);
    env.gk_json(&["metrics", "collect"]);
    assert_eq!(env.recorded(), [(sid.to_string(), common_of(&on))]);

    // The session ran 2026-04-02T12:00:00Z..12:00:09Z; the marker overlaps it.
    let marker = grovekeeper::metrics::optout::Marker {
        session_id: None,
        root_hash: Some(grovekeeper::metrics::hash_path(&on)),
        from: 1_775_131_205,
        to: 1_775_131_300,
    };
    let markers = env.dir.path().join("state/grovekeeper/metrics/optout");
    std::fs::write(markers.join("m.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["sessions_deleted"], 1);
    assert!(env.recorded().is_empty());
    // A marker for another time leaves sessions alone.
    std::fs::remove_file(markers.join("m.json")).unwrap();
    let other = grovekeeper::metrics::optout::Marker {
        from: 1_775_131_210,
        to: 1_775_131_300,
        ..marker
    };
    std::fs::write(markers.join("n.json"), serde_json::to_vec(&other).unwrap()).unwrap();
    let sid2 = "7e570004-0000-4000-8000-000000000004";
    env.session("one-cwd.jsonl", sid2, &[("CWD", &on)]);
    env.gk_json(&["metrics", "collect"]);
    assert_eq!(env.recorded(), [(sid2.to_string(), common_of(&on))]);
}

#[test]
fn a_removed_cwd_is_attributed_through_the_registry_unless_it_was_unconsented() {
    let env = Env::new();
    let on = env.repo("on").canonicalize().unwrap();
    assert!(
        env.gk(&["enable", "graph", on.to_str().unwrap()])
            .status
            .success()
    );
    // Never existed here: attributed to the registered worktree that contains it.
    let gone = on.join("gone/deeper");
    let sid = "7e570005-0000-4000-8000-000000000005";
    env.session("one-cwd.jsonl", sid, &[("CWD", &gone)]);
    // A nested repository that is not enabled, seen while it existed.
    let nested = env.repo("on/nested").canonicalize().unwrap();
    let nested_sid = "7e570006-0000-4000-8000-000000000006";
    let file = env.session("one-cwd.jsonl", nested_sid, &[("CWD", &nested)]);
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["parts_skipped_no_consent"], 1);
    assert_eq!(env.recorded(), [(sid.to_string(), common_of(&on))]);

    // The nested repository is removed and its session file grows.
    std::fs::remove_dir_all(&nested).unwrap();
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str(&text.lines().next().unwrap().replace("\"u1\"", "\"u9\""));
    text.push('\n');
    std::fs::write(&file, text).unwrap();
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["files_scanned"], 1);
    assert_eq!(report["sessions_recorded"], 0);
    assert_eq!(env.recorded(), [(sid.to_string(), common_of(&on))]);
}

#[test]
fn a_cwd_seen_while_its_repository_was_off_is_imported_after_removal_and_enable() {
    let env = Env::new();
    let repo = env.repo("r").canonicalize().unwrap();
    let path = repo.to_str().unwrap();
    assert!(env.gk(&["enable", "off", path]).status.success());
    let sub = repo.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let sid = "7e570008-0000-4000-8000-000000000008";
    env.session("one-cwd.jsonl", sid, &[("CWD", &sub)]);
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["parts_skipped_no_consent"], 1);
    assert!(env.recorded().is_empty());

    std::fs::remove_dir(&sub).unwrap();
    assert!(env.gk(&["enable", "graph", path]).status.success());
    assert_eq!(env.recorded(), [(sid.to_string(), common_of(&repo))]);
}

#[test]
fn forget_then_enable_again_imports_the_sessions_again() {
    let env = Env::new();
    let on = env.repo("on").canonicalize().unwrap();
    let path = on.to_str().unwrap();
    let sid = "7e570007-0000-4000-8000-000000000007";
    env.session("one-cwd.jsonl", sid, &[("CWD", &on)]);
    // The backfill imports the past session.
    assert!(env.gk(&["enable", "graph", path]).status.success());
    assert_eq!(env.recorded(), [(sid.to_string(), common_of(&on))]);

    let forgotten = env.gk_json(&["metrics", "forget", "--repo", path]);
    assert_eq!(forgotten["sessions_deleted"], 1);
    assert!(env.recorded().is_empty());
    // An ordinary collect does not bring forgotten sessions back.
    env.gk_json(&["metrics", "collect"]);
    assert!(env.recorded().is_empty());

    assert!(env.gk(&["enable", "graph", path]).status.success());
    assert_eq!(env.recorded(), [(sid.to_string(), common_of(&on))]);
}

#[test]
fn session_start_with_session_off_writes_a_marker_and_stores_nothing() {
    use std::io::Write;
    let env = Env::new();
    let on = env.repo("on").canonicalize().unwrap();
    assert!(
        env.gk(&["enable", "graph", on.to_str().unwrap()])
            .status
            .success()
    );
    let sid = "7e570004-0000-4000-8000-000000000004";
    env.session("one-cwd.jsonl", sid, &[("CWD", &on)]);
    let payload = serde_json::json!({ "session_id": sid, "cwd": on }).to_string();
    let mut child = env
        .cmd(env!("CARGO_BIN_EXE_grovekeeper"))
        .args(["session-start", "--recall"])
        .env("GROVEKEEPER_SESSION", "off")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let markers = env.dir.path().join("state/grovekeeper/metrics/optout");
    let found: Vec<_> = std::fs::read_dir(markers).unwrap().collect();
    assert_eq!(found.len(), 1);
    // Nothing was collected, so nothing is stored; a later collect drops the session.
    assert!(env.recorded().is_empty());
    let report = env.gk_json(&["metrics", "collect"]);
    assert_eq!(report["sessions_recorded"], 0);
    assert!(env.recorded().is_empty());
}

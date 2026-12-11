//! No query tool argument reads or writes outside the worktree.

use grovekeeper::graph::query::execute;
use grovekeeper::graph::store::{Analysis, Stored};
use grovekeeper::graph::{Graph, Node, NodeKind};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

fn git(repo: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn node(file: &str) -> Node {
    Node {
        id: file.to_string(),
        kind: NodeKind::File,
        name: file.to_string(),
        file: file.to_string(),
        line_start: 1,
        line_end: 2,
        community: None,
        error: None,
    }
}

fn stored(files: &[&str]) -> Stored {
    Stored {
        engine_version: grovekeeper::graph::ENGINE_VERSION,
        finish_ms: 0,
        build_started_ns: 0,
        built_at: String::new(),
        head: None,
        branch: None,
        index: Vec::new(),
        graph: Graph {
            nodes: files.iter().map(|f| node(f)).collect(),
            edges: Vec::new(),
            unresolved: 0,
        },
        analysis: Analysis::default(),
    }
}

#[test]
fn get_section_stays_inside_the_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(temp.path().join("outside.txt"), "secret\n").unwrap();
    fs::write(root.join("inside.txt"), "one\ntwo\nthree\n").unwrap();
    std::os::unix::fs::symlink(temp.path().join("outside.txt"), root.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(temp.path(), root.join("dir")).unwrap();
    let root = root.canonicalize().unwrap();
    let stored = stored(&[
        "inside.txt",
        "../outside.txt",
        "link.txt",
        "dir/outside.txt",
        "/etc/passwd",
    ]);

    let ok = execute(
        "get_section",
        &root,
        &stored,
        json!({ "id": "inside.txt", "context": 0 }),
    )
    .unwrap();
    assert_eq!(ok["text"], "one\ntwo\n");
    for id in [
        "../outside.txt",
        "link.txt",
        "dir/outside.txt",
        "/etc/passwd",
    ] {
        let error = execute("get_section", &root, &stored, json!({ "id": id })).unwrap_err();
        assert!(
            error
                .downcast_ref::<grovekeeper::policy::Denied>()
                .is_some(),
            "{id}: {error:#}"
        );
    }
}

#[test]
fn affected_since_takes_only_commits() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.name", "T"]);
    git(&root, &["config", "user.email", "t@example.com"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "i"]);
    let root = root.canonicalize().unwrap();
    let stored = stored(&[]);

    let written = temp.path().join("written");
    let canary = temp.path().join("canary");
    fs::write(&canary, "x").unwrap();
    let output = format!("--output={}", written.display());
    for since in [
        output.as_str(),
        "HEAD; rm -rf /",
        "--no-index",
        "HEAD\n--output=/tmp/x",
    ] {
        let error = execute("affected", &root, &stored, json!({ "since": since })).unwrap_err();
        let failure = error
            .downcast_ref::<grovekeeper::graph::query::Failure>()
            .unwrap_or_else(|| panic!("{since}: {error:#}"));
        assert_eq!(failure.kind, "bad_ref", "{since}");
    }
    assert!(!written.exists());
    assert!(canary.exists());
    assert!(
        execute("affected", &root, &stored, json!({ "since": "HEAD" })).is_ok(),
        "a real commit is accepted"
    );
}

/// Run the binary for a memory action in an isolated environment; the parsed
/// stdout on success, the parsed error report otherwise.
fn memory(
    base: &Path,
    root: &Path,
    action: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_grovekeeper"))
        .args(["memory", action])
        .arg(root)
        .args(["--json", &args.to_string()])
        .env("HOME", base.join("home"))
        .env("XDG_CONFIG_HOME", base.join("config"))
        .env("XDG_STATE_HOME", base.join("state"))
        .env("XDG_DATA_HOME", base.join("data"))
        .env("GROVEKEEPER_MEMORY_VAULT", base.join("vault"))
        .env_remove("GROVEKEEPER_SESSION")
        .output()
        .unwrap();
    if output.status.success() {
        Ok(serde_json::from_slice(&output.stdout).unwrap())
    } else {
        Err(serde_json::from_slice(&output.stderr).unwrap())
    }
}

#[test]
fn memory_ids_and_links_stay_inside_the_vault() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("repo");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "grovekeeper.mode", "memory"]);
    let approval = |extra: serde_json::Value| {
        let mut args = json!({ "source": "s", "recorded_by": "manual",
                               "confirmed": true, "confirmation": "Example approval" });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let saved = memory(
        &base,
        &root,
        "save",
        approval(
            json!({ "kind": "fact", "title": "Example note", "content": "Example.",
                         "status": "accepted" }),
        ),
    )
    .unwrap();
    let id = saved["note"]["id"].as_str().unwrap().to_string();
    let note = std::path::PathBuf::from(saved["note"]["path"].as_str().unwrap());
    let memory_dir = note.parent().unwrap();

    // A valid note outside the vault, linked into the memory directory.
    let linked = "00000000-0000-4000-8000-000000000001";
    let outside = base.join("outside.md");
    let text = fs::read_to_string(&note).unwrap().replace(&id, linked);
    fs::write(&outside, &text).unwrap();
    std::os::unix::fs::symlink(&outside, memory_dir.join(format!("{linked}.md"))).unwrap();
    let before = fs::read_to_string(&note).unwrap();

    for bad in ["../x", "a/b", linked] {
        let error = memory(&base, &root, "get", json!({ "id": bad })).unwrap_err();
        assert_eq!(
            error["error"], "invalid_memory_request",
            "get {bad}: {error}"
        );
        for (target, replacement) in [(bad, id.as_str()), (id.as_str(), bad)] {
            let args = approval(json!({ "id": target, "replacement_id": replacement }));
            let error = memory(&base, &root, "supersede", args).unwrap_err();
            assert_eq!(
                error["error"], "invalid_memory_request",
                "supersede {target} by {replacement}: {error}"
            );
        }
    }
    assert_eq!(fs::read_to_string(&outside).unwrap(), text);
    assert_eq!(fs::read_to_string(&note).unwrap(), before);
    assert!(!base.join("x").exists() && !base.join("vault/x").exists());
}

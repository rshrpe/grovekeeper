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

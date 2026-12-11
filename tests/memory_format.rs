//! Memory notes are written exactly as the earlier Python tool
//! (`graphify-worktree`, grovekeeper 0.1) wrote them, so existing vaults keep
//! working.
//!
//! The golden files in tests/fixtures/memory/ were made once with that tool in
//! a scratch directory (SCRATCH=~/.cache/grovekeeper-dev; SAVE1 and SAVE2 are
//! the `SAVE1`/`SAVE2` constants below, written to save1.json/save2.json):
//!
//! ```sh
//! export WORKTREE_KNOWLEDGE_MEMORY_VAULT=$SCRATCH/vault-old
//! export XDG_CONFIG_HOME=$SCRATCH/old-xdg/config XDG_STATE_HOME=$SCRATCH/old-xdg/state XDG_DATA_HOME=$SCRATCH/old-xdg/data
//! git init -q -b main $SCRATCH/m1
//! git -C $SCRATCH/m1 config harness.knowledgeMode obsidian
//! A=$(graphify-worktree memory save $SCRATCH/m1 --input-file save1.json | jq -r .note.id)  # -> saved.md
//! jq -n --arg id "$A" '{id: $id, source: "Example acceptance source", recorded_by: "codex",
//!   confirmed: true, confirmation: "Example acceptance"}' > accept.json
//! graphify-worktree memory accept $SCRATCH/m1 --input-file accept.json                   # -> accepted.md
//! B=$(graphify-worktree memory save $SCRATCH/m1 --input-file save2.json | jq -r .note.id)  # -> superseding.md
//! jq -n --arg id "$A" --arg r "$B" '{id: $id, replacement_id: $r, source: "Example supersede source",
//!   recorded_by: "omp", confirmed: true, confirmation: "Example supersede approval"}' > supersede.json
//! graphify-worktree memory supersede $SCRATCH/m1 --input-file supersede.json             # -> superseded.md
//! graphify-worktree dashboard $SCRATCH/m1                                                # -> Memory.base
//! ```
//!
//! Each note file was copied after its step, then normalised with
//! `sed -E -e "s#$SCRATCH/m1#<WORKTREE>#g" -e "s/<sha256 id>/<REPOSITORY>/g"
//! -e "s/$A/<ID1>/g" -e "s/$B/<ID2>/g"
//! -e 's/[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z/<TIME>/g'
//! -e 's/^date: "[0-9-]{10}"$/date: "<DATE>"/'`. The test applies the same
//! normalisation to both sides. The dashboard header names the command, which
//! is now `grovekeeper dashboard`.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const SAVE1: &str = r##"{"kind": "decision", "title": "Example note: \"quoted\" café", "content": "Example note content.\n\nIt has two paragraphs, a tab\there and a backslash \\ too.\n", "source": "Example source", "recorded_by": "manual", "pr": "#1", "verify_by": "2099-01-01", "stale_after": "2099-06-01", "confirmed": true, "confirmation": "Example confirmation"}"##;
const SAVE2: &str = r#"{"kind": "fact", "title": "Replacement example", "content": "Replacement content.", "source": "Example replacement source", "recorded_by": "claude", "status": "accepted", "confirmed": true, "confirmation": "Example approval of the replacement"}"#;

struct Env {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("m1");
        let env = Env { dir, root };
        let status = env
            .cmd("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&env.root)
            .status()
            .unwrap();
        assert!(status.success());
        let status = env
            .cmd("git")
            .arg("-C")
            .arg(&env.root)
            .args(["config", "grovekeeper.mode", "memory"])
            .status()
            .unwrap();
        assert!(status.success());
        env
    }

    fn cmd(&self, program: &str) -> Command {
        let base = self.dir.path();
        let mut cmd = Command::new(program);
        cmd.env("HOME", base.join("home"))
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_STATE_HOME", base.join("state"))
            .env("XDG_DATA_HOME", base.join("data"))
            .env("GROVEKEEPER_MEMORY_VAULT", base.join("vault"))
            .env_remove("GROVEKEEPER_SESSION")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        cmd
    }

    fn gk(&self, args: &[&str]) -> Value {
        let output = self
            .cmd(env!("CARGO_BIN_EXE_grovekeeper"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn memory(&self, action: &str, args: &Value) -> Value {
        let root = self.root.to_str().unwrap();
        self.gk(&["memory", action, root, "--json", &args.to_string()])
    }
}

/// `dddd-dd-ddTdd:dd:ddZ` → `<TIME>`.
fn replace_times(text: &str) -> String {
    let shape = b"dddd-dd-ddTdd:dd:ddZ";
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        let matches = bytes.len() - i >= shape.len()
            && shape.iter().zip(&bytes[i..]).all(|(s, b)| match s {
                b'd' => b.is_ascii_digit(),
                _ => s == b,
            });
        if matches {
            out.extend_from_slice(b"<TIME>");
            i += shape.len();
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn normalise(text: &str, worktree: &Path, repository: &str, ids: &[&str]) -> String {
    let mut text = text.replace(worktree.to_str().unwrap(), "<WORKTREE>");
    if !repository.is_empty() {
        text = text.replace(repository, "<REPOSITORY>");
    }
    for (n, id) in ids.iter().enumerate() {
        text = text.replace(id, &format!("<ID{}>", n + 1));
    }
    replace_times(&text)
        .split_inclusive('\n')
        .map(|line| {
            if line.starts_with("date: \"") && line.ends_with("\"\n") {
                "date: \"<DATE>\"\n".to_string()
            } else {
                line.to_string()
            }
        })
        .collect()
}

#[test]
fn notes_and_dashboard_match_the_python_tool() {
    let env = Env::new();
    let fixture = |name: &str| {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/memory")
                .join(name),
        )
        .unwrap()
    };

    let saved = env.memory("save", &serde_json::from_str(SAVE1).unwrap());
    let a = saved["note"]["id"].as_str().unwrap().to_string();
    let repository = saved["repo"]["id"].as_str().unwrap().to_string();
    let memory = PathBuf::from(saved["note"]["path"].as_str().unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let check = |name: &str, id: &str, ids: &[&str]| {
        let written = std::fs::read_to_string(memory.join(format!("{id}.md"))).unwrap();
        let expected = normalise(&fixture(name), &env.root, &repository, ids);
        assert_eq!(
            normalise(&written, &env.root, &repository, ids),
            expected,
            "{name}"
        );
    };
    check("saved.md", &a, &[&a]);

    let accept = json!({ "id": a, "source": "Example acceptance source", "recorded_by": "codex",
                         "confirmed": true, "confirmation": "Example acceptance" });
    env.memory("accept", &accept);
    check("accepted.md", &a, &[&a]);

    let replacement = env.memory("save", &serde_json::from_str(SAVE2).unwrap());
    let b = replacement["note"]["id"].as_str().unwrap().to_string();
    check("superseding.md", &b, &[&a, &b]);

    let supersede = json!({ "id": a, "replacement_id": b, "source": "Example supersede source",
                            "recorded_by": "omp", "confirmed": true,
                            "confirmation": "Example supersede approval" });
    env.memory("supersede", &supersede);
    check("superseded.md", &a, &[&a, &b]);

    let dashboard = env.gk(&["dashboard", env.root.to_str().unwrap()]);
    assert_eq!(dashboard["state"], "created");
    let written = std::fs::read_to_string(dashboard["path"].as_str().unwrap()).unwrap();
    let expected =
        fixture("Memory.base").replace("`graphify-worktree dashboard`", "`grovekeeper dashboard`");
    assert_eq!(
        normalise(&written, &env.root, &repository, &[]),
        normalise(&expected, &env.root, &repository, &[])
    );
}

//! An incrementally updated graph equals a cold build of the same tree, files
//! that do not parse still appear, and an edit hidden by a racy timestamp is seen.

use grovekeeper::graph::{EdgeKind, store};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, UNIX_EPOCH};
use tempfile::TempDir;

struct Env {
    temp: TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            temp: tempfile::tempdir().unwrap(),
        }
    }

    fn command(&self, program: &str, dir: &Path) -> Command {
        let home = self.temp.path().join("home");
        let mut command = Command::new(program);
        command
            .current_dir(dir)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env_remove("GROVEKEEPER_SESSION");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(key);
            }
        }
        command.env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn git(&self, repo: &Path, args: &[&str]) {
        let output = self.command("git", repo).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    fn gk(&self, repo: &Path, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_grovekeeper"), repo)
            .args(args)
            .output()
            .unwrap()
    }

    /// A repository enabled for graphs, holding `files`, committed.
    fn repo(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let repo = self.temp.path().join(name);
        fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "-q"]);
        self.git(&repo, &["config", "user.name", "T"]);
        self.git(&repo, &["config", "user.email", "t@example.com"]);
        for (rel, text) in files {
            write(&repo, rel, text);
        }
        self.git(&repo, &["add", "-A"]);
        self.git(&repo, &["commit", "-q", "-m", "first"]);
        let output = self.gk(&repo, &["enable", "graph", "--no-backfill"]);
        assert!(output.status.success(), "{output:?}");
        repo
    }

    fn ensure(&self, repo: &Path) {
        let output = self.gk(repo, &["ensure"]);
        assert!(output.status.success(), "{output:?}");
    }

    /// The graph a fresh clone of nothing but these files builds: a new
    /// repository (so an empty fact cache) holding a copy of the working tree.
    fn cold(&self, repo: &Path, step: &str) -> Shape {
        let copy = self.temp.path().join(format!("cold-{step}"));
        copy_tree(repo, &copy);
        self.git(&copy, &["init", "-q"]);
        let output = self.gk(&copy, &["enable", "graph", "--no-backfill"]);
        assert!(output.status.success(), "{output:?}");
        self.ensure(&copy);
        shape(&copy)
    }
}

fn write(repo: &Path, rel: &str, text: &str) {
    let path = repo.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".git" || name == ".grovekeeper" {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[derive(Debug, PartialEq)]
struct Shape {
    nodes: Vec<String>,
    edges: Vec<(String, String, EdgeKind)>,
    unresolved: u32,
}

fn shape(repo: &Path) -> Shape {
    let graph = store::load(repo).expect("a stored graph").graph;
    let mut nodes: Vec<String> = graph.nodes.into_iter().map(|n| n.id).collect();
    nodes.sort();
    let mut edges: Vec<_> = graph
        .edges
        .into_iter()
        .map(|e| (e.from, e.to, e.kind))
        .collect();
    edges.sort();
    Shape {
        nodes,
        edges,
        unresolved: graph.unresolved,
    }
}

fn has_edge(shape: &Shape, from: &str, to: &str, kind: EdgeKind) -> bool {
    shape
        .edges
        .iter()
        .any(|(f, t, k)| f == from && t == to && *k == kind)
}

const FILES: &[(&str, &str)] = &[
    ("pkg/__init__.py", ""),
    (
        "pkg/util.py",
        "def helper(x):\n    return x\n\n\nclass Base:\n    def run(self):\n        return helper(1)\n",
    ),
    (
        "app.py",
        "from pkg.util import helper, Base\n\n\nclass App(Base):\n    def go(self):\n        return helper(2)\n\n\ndef main():\n    App().go()\n",
    ),
    (
        "src/com/x/Model.java",
        "package com.x;\n\npublic class Model {\n    public int value() { return 1; }\n}\n",
    ),
    (
        "src/com/x/Helper.java",
        "package com.x;\n\npublic class Helper {\n    public static int twice(int a) { return a * 2; }\n}\n",
    ),
    (
        "src/com/x/Service.java",
        "package com.x;\n\nimport com.x.Model;\n\npublic class Service {\n    private Model model;\n    public int total() { return model.value() + Helper.twice(2); }\n}\n",
    ),
    (
        "web/lib.ts",
        "export function format(n: number): string {\n  return String(n);\n}\n",
    ),
    (
        "web/main.ts",
        "import { format } from './lib';\n\nexport function show() {\n  return format(1);\n}\n",
    ),
];

#[test]
fn incremental_updates_equal_a_cold_build() {
    let env = Env::new();
    let repo = env.repo("repo", FILES);
    env.ensure(&repo);
    let first = shape(&repo);
    assert_eq!(first, env.cold(&repo, "initial"));
    // References cross files in each language.
    let service = "src/com/x/Service.java::com.x.Service.total";
    for (from, to, kind) in [
        ("app.py", "pkg/util.py", EdgeKind::Imports),
        ("app.py::App", "pkg/util.py::Base", EdgeKind::Inherits),
        ("app.py::App.go", "pkg/util.py::helper", EdgeKind::Calls),
        (
            service,
            "src/com/x/Model.java::com.x.Model.value",
            EdgeKind::Calls,
        ),
        (
            service,
            "src/com/x/Helper.java::com.x.Helper.twice",
            EdgeKind::Calls,
        ),
        ("web/main.ts", "web/lib.ts", EdgeKind::Imports),
        ("web/main.ts::show", "web/lib.ts::format", EdgeKind::Calls),
    ] {
        assert!(has_edge(&first, from, to, kind), "{from} -> {to}");
    }

    let steps: [(&str, &dyn Fn()); 5] = [
        ("edit", &|| {
            write(
                &repo,
                "pkg/util.py",
                "def helper(x):\n    return extra(x)\n\n\ndef extra(x):\n    return x\n\n\nclass Base:\n    def run(self):\n        return helper(1)\n",
            )
        }),
        ("add", &|| {
            write(
                &repo,
                "web/extra.ts",
                "import { show } from './main';\n\nexport const twice = () => show() + show();\n",
            )
        }),
        ("git-rm", &|| {
            env.git(&repo, &["rm", "-q", "src/com/x/Helper.java"]);
        }),
        ("rename", &|| {
            env.git(&repo, &["mv", "web/lib.ts", "web/format.ts"]);
        }),
        ("unstaged-rm", &|| {
            fs::remove_file(repo.join("pkg/util.py")).unwrap();
        }),
    ];
    for (step, change) in steps {
        change();
        env.ensure(&repo);
        assert_eq!(shape(&repo), env.cold(&repo, step), "after {step}");
    }
    let last = shape(&repo);
    assert!(!last.nodes.iter().any(|n| n.starts_with("pkg/util.py")));
    assert!(!last.nodes.iter().any(|n| n.starts_with("web/lib.ts")));
    assert!(last.nodes.iter().any(|n| n == "web/format.ts::format"));
    assert!(!has_edge(
        &last,
        "web/main.ts",
        "web/format.ts",
        EdgeKind::Imports
    ));
}

#[test]
fn files_that_do_not_parse_are_nodes_with_errors() {
    let env = Env::new();
    let repo = env.repo("repo", FILES);
    write(&repo, "broken.py", "def broken(:\n    pass\n");
    let line = "export function f(a) { return a + 1; }\n";
    write(&repo, "big.js", &line.repeat((2 << 20) / line.len() + 1));
    env.ensure(&repo);
    let graph = store::load(&repo).unwrap().graph;
    let error = |id: &str| {
        graph
            .nodes
            .iter()
            .find(|n| n.id == id)
            .unwrap_or_else(|| panic!("no node {id}"))
            .error
            .clone()
    };
    assert_eq!(error("broken.py").as_deref(), Some("parse_error"));
    assert_eq!(error("big.js").as_deref(), Some("too_large"));
    assert_eq!(error("app.py"), None);
}

#[test]
fn an_edit_at_the_build_start_time_is_detected() {
    let env = Env::new();
    let repo = env.repo("repo", FILES);
    env.ensure(&repo);
    let mut stored = store::load(&repo).unwrap();
    let rel = "src/com/x/Model.java";
    let path = repo.join(rel);
    let started = UNIX_EPOCH + Duration::from_nanos(stored.build_started_ns as u64);

    // Same size, same inode, mtime set to exactly the build start.
    let before = fs::read_to_string(&path).unwrap();
    let after = before.replace("return 1;", "return 2;");
    assert_eq!(before.len(), after.len());
    fs::write(&path, &after).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(started)
        .unwrap();
    // The index as a build would have recorded the old content at that mtime:
    // every stat field matches the file now, only the racy rule can tell.
    let meta = fs::metadata(&path).unwrap();
    let entry = stored.index.iter_mut().find(|e| e.rel == rel).unwrap();
    entry.mtime_ns = stored.build_started_ns;
    assert_eq!(
        (entry.size, entry.ino),
        (meta.len(), std::os::unix::fs::MetadataExt::ino(&meta))
    );
    store::save(&repo, &stored).unwrap();

    let output = env.gk(&repo, &["status"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["state"], "stale");
    assert_eq!(status["changed"], serde_json::json!([rel]));
}

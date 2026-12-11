use grovekeeper::policy::{self, Mode, SessionMode};
use std::path::Path;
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

//! Git hook shims keep the repository's own hooks working and leave its
//! configuration as they found it.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Env {
    _temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Env {
    fn new() -> Env {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let env = Env {
            _temp: temp,
            home,
            repo,
        };
        env.git(&["init", "-q"]);
        env.git(&["config", "user.name", "T"]);
        env.git(&["config", "user.email", "t@example.com"]);
        env.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        env
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GROVEKEEPER_SESSION");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") && key != "GIT_CONFIG_NOSYSTEM" {
                command.env_remove(key);
            }
        }
        command
    }

    fn git(&self, args: &[&str]) -> Output {
        self.command("git").args(args).output().unwrap()
    }

    fn gk(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_grovekeeper"))
            .args(args)
            .output()
            .unwrap()
    }

    fn hook(&self, dir: &Path, name: &str, exit: i32) -> PathBuf {
        let marker = self.home.join(format!("marker-{name}"));
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\necho ran >> '{}'\nexit {exit}\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        marker
    }

    /// `git config --list --show-origin` without grovekeeper's own keys.
    fn config_list(&self) -> String {
        let output = self.git(&["config", "--list", "--show-origin"]);
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter(|line| !line.contains("grovekeeper."))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Assert the shims are active: hooksPath points at them and status is clean.
    fn assert_shims_active(&self) {
        let path = self.git(&["config", "--get", "core.hooksPath"]);
        let expected = self
            .repo
            .join(".git")
            .canonicalize()
            .unwrap()
            .join("grovekeeper/hooks");
        assert_eq!(
            String::from_utf8_lossy(&path.stdout).trim(),
            expected.to_str().unwrap()
        );
        let status = self.gk(&["hooks", "status"]);
        assert!(status.status.success(), "{status:?}");
        let text = String::from_utf8_lossy(&status.stdout);
        assert!(text.contains("\"conflict\": null"), "{text}");
    }

    fn commits(&self) -> String {
        String::from_utf8(self.git(&["rev-list", "--count", "HEAD"]).stdout).unwrap()
    }
}

fn ran(marker: &Path) -> bool {
    marker.exists()
}

fn check_original_hooks(env: &Env, hooks_dir: &Path) {
    let pre_commit = env.hook(hooks_dir, "pre-commit", 0);
    let post_checkout = env.hook(hooks_dir, "post-checkout", 0);
    let before = env.config_list();

    let enabled = env.gk(&["enable", "graph", "--hooks", "--no-backfill"]);
    assert!(enabled.status.success(), "{enabled:?}");
    env.assert_shims_active();

    assert!(
        env.git(&["commit", "-q", "--allow-empty", "-m", "x"])
            .status
            .success()
    );
    assert!(ran(&pre_commit), "original pre-commit did not run");
    assert!(env.git(&["checkout", "-q", "-b", "other"]).status.success());
    assert!(ran(&post_checkout), "original post-checkout did not run");

    assert!(env.gk(&["enable", "off", "--no-backfill"]).status.success());
    assert_eq!(env.config_list(), before);
    assert!(!env.repo.join(".git/grovekeeper").exists());
}

#[test]
fn originals_run_and_config_is_restored() {
    let env = Env::new();
    check_original_hooks(&env, &env.repo.join(".git/hooks"));
}

#[test]
fn custom_hooks_path_is_chained_and_restored() {
    let env = Env::new();
    env.git(&["config", "core.hooksPath", ".husky"]);
    check_original_hooks(&env, &env.repo.join(".husky"));
    let value = env.git(&["config", "--get", "core.hooksPath"]);
    assert_eq!(String::from_utf8_lossy(&value.stdout).trim(), ".husky");
}

#[test]
fn failing_original_still_blocks_the_commit() {
    let env = Env::new();
    env.hook(&env.repo.join(".git/hooks"), "pre-commit", 1);
    assert!(
        env.gk(&["enable", "graph", "--hooks", "--no-backfill"])
            .status
            .success()
    );
    let before = env.commits();
    let commit = env.git(&["commit", "-q", "--allow-empty", "-m", "blocked"]);
    assert!(!commit.status.success());
    assert_eq!(env.commits(), before);
}

#[test]
fn missing_binary_falls_back_to_original() {
    let env = Env::new();
    let marker = env.hook(&env.repo.join(".git/hooks"), "pre-commit", 0);
    assert!(
        env.gk(&["enable", "graph", "--hooks", "--no-backfill"])
            .status
            .success()
    );
    env.assert_shims_active();
    let state = env.repo.join(".git/grovekeeper");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("hooks.json")).unwrap()).unwrap();
    let bin = manifest["bin"].as_str().unwrap().to_string();
    let missing = env.home.join("no-such-grovekeeper");
    for entry in fs::read_dir(state.join("hooks")).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace(&bin, missing.to_str().unwrap())).unwrap();
    }
    assert!(
        env.git(&["commit", "-q", "--allow-empty", "-m", "x"])
            .status
            .success()
    );
    assert!(ran(&marker), "original pre-commit did not run");
}

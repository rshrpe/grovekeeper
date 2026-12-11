//! `install` and `uninstall` leave someone else's harness configuration as they
//! found it: their entries survive install, and uninstall restores every file.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const START: &str = "<!-- grovekeeper:start -->";

const CLAUDE_RULES: &str = "# My rules\n\nAlways write tests first.\n";
const CODEX_RULES: &str = "# Codex rules\n\nPrefer small diffs.\n";
const OMP_RULES: &str = "# OMP rules\n\nBe brief.\n";
/// Four-space indentation, keys not sorted, a hook entry of the user's own.
const CLAUDE_SETTINGS: &str = r#"{
    "theme": "dark",
    "hooks": {
        "SessionStart": [
            {
                "matcher": "startup",
                "hooks": [
                    {
                        "type": "command",
                        "command": "echo hello"
                    }
                ]
            }
        ]
    },
    "alwaysThinkingEnabled": false,
    "env": {
        "Z_VAR": "1",
        "A_VAR": "2"
    }
}
"#;
const CODEX_CONFIG: &str = r#"# my codex settings
model = "some-model"

[mcp_servers.other]
command = "other-server"
args = ["--flag"]
"#;
const CODEX_HOOKS: &str = r#"{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {
            "type": "command",
            "command": "my-guard"
          }
        ]
      }
    ]
  }
}
"#;
const OMP_MCP: &str = r#"{
  "mcpServers": {
    "other": {
      "command": "other-server"
    }
  }
}
"#;
const ANTIGRAVITY_MCP: &str = r#"{
  "mcpServers": {
    "other": {
      "command": "other-server",
      "disabled": true
    }
  }
}
"#;

#[derive(Debug, PartialEq, Eq)]
enum Item {
    Dir,
    File(Vec<u8>, u32),
    Link(PathBuf),
}

struct Env {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    vault: PathBuf,
}

impl Env {
    /// A home with configuration for all four harnesses and a vault
    /// configured outside grovekeeper's data directory.
    fn new() -> Env {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        let env = Env {
            _temp: temp,
            vault: root.join("vault"),
            home: home.clone(),
            root,
        };
        env.write(".claude/CLAUDE.md", CLAUDE_RULES);
        env.write(".claude/settings.json", CLAUDE_SETTINGS);
        env.write(".codex/AGENTS.md", CODEX_RULES);
        env.write(".codex/config.toml", CODEX_CONFIG);
        env.write(".codex/hooks.json", CODEX_HOOKS);
        env.write(".omp/agent/RULES.md", OMP_RULES);
        env.write(".omp/agent/mcp.json", OMP_MCP);
        env.write(".gemini/config/mcp_config.json", ANTIGRAVITY_MCP);
        fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
        symlink("../.codex/AGENTS.md", home.join(".gemini/AGENTS.md")).unwrap();

        fs::create_dir_all(env.vault.join("Notes")).unwrap();
        fs::write(env.vault.join("Notes/a.md"), "# A note\n").unwrap();
        let config = env.root.join("xdg/config/grovekeeper");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            format!("[paths]\nmemory_vault = \"{}\"\n", env.vault.display()),
        )
        .unwrap();

        // Records its arguments; keeps `~/.claude.json` the way `claude mcp` would.
        let bin = env.root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("claude");
        fs::write(
            &fake,
            "#!/bin/sh\n\
             echo \"$*\" >> \"$FAKE_CLAUDE_LOG\"\n\
             case \"$1 $2\" in\n\
             \"mcp add-json\") printf '{\"mcpServers\":{\"%s\":%s}}\\n' \"$5\" \"$6\" > \"$HOME/.claude.json\" ;;\n\
             \"mcp remove\") printf '{}\\n' > \"$HOME/.claude.json\" ;;\n\
             esac\n",
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        env
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.home.join(relative)).unwrap()
    }

    fn state(&self) -> PathBuf {
        self.root.join("xdg/state/grovekeeper")
    }

    fn data(&self) -> PathBuf {
        self.root.join("xdg/data/grovekeeper")
    }

    fn gk(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_grovekeeper"));
        command
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.root.join("xdg/config"))
            .env("XDG_STATE_HOME", self.root.join("xdg/state"))
            .env("XDG_DATA_HOME", self.root.join("xdg/data"))
            // The fake first; never a real `claude` from the user's PATH.
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("FAKE_CLAUDE_LOG", self.root.join("claude.log"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GROVEKEEPER_SESSION")
            .env_remove("GROVEKEEPER_MEMORY_VAULT");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_")
                && key != "GIT_CONFIG_NOSYSTEM"
                && key != "GIT_CONFIG_GLOBAL"
            {
                command.env_remove(key);
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "grovekeeper {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn claude_log(&self) -> String {
        fs::read_to_string(self.root.join("claude.log")).unwrap_or_default()
    }
}

/// Every directory, file (bytes and mode) and link under `dir`, links not
/// followed. `~/.claude.json` is left out: Claude Code's own CLI writes it.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Item> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Item>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(base).unwrap().to_path_buf();
            if relative == Path::new(".claude.json") {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                out.insert(relative, Item::Link(fs::read_link(&path).unwrap()));
            } else if meta.is_dir() {
                out.insert(relative, Item::Dir);
                walk(base, &path, out);
            } else {
                let mode = meta.permissions().mode() & 0o7777;
                out.insert(relative, Item::File(fs::read(&path).unwrap(), mode));
            }
        }
    }
    let mut out = BTreeMap::new();
    if dir.exists() {
        walk(dir, dir, &mut out);
    }
    out
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn install_keeps_theirs_and_uninstall_restores_every_file() {
    let env = Env::new();
    let before = snapshot(&env.home);

    env.gk(&["install", "--recall"]);
    let installed = snapshot(&env.home);

    // Ours present, theirs intact.
    for (file, theirs) in [
        (".claude/CLAUDE.md", CLAUDE_RULES),
        (".codex/AGENTS.md", CODEX_RULES),
        (".omp/agent/RULES.md", OMP_RULES),
    ] {
        let text = env.read(file);
        assert!(text.starts_with(theirs), "{file}: {text}");
        assert_eq!(text.matches(START).count(), 1, "{file}: {text}");
    }
    let settings = env.read(".claude/settings.json");
    assert!(settings.contains("\n    \"theme\": \"dark\""), "{settings}");
    let value = json(&settings);
    let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["theme", "hooks", "alwaysThinkingEnabled", "env"]);
    let env_keys: Vec<&String> = value["env"].as_object().unwrap().keys().collect();
    assert_eq!(env_keys, ["Z_VAR", "A_VAR"]);
    let start = value["hooks"]["SessionStart"].as_array().unwrap();
    assert_eq!(start[0]["hooks"][0]["command"], "echo hello");
    assert!(settings.contains("grovekeeper session-start --harness claude --recall"));
    assert!(settings.contains("grovekeeper session-end"));
    let codex_hooks = env.read(".codex/hooks.json");
    assert!(codex_hooks.contains("my-guard"));
    assert!(codex_hooks.contains("session-start --harness codex"));
    let config = env.read(".codex/config.toml");
    assert!(config.starts_with(CODEX_CONFIG), "{config}");
    assert!(config.contains("[mcp_servers.grovekeeper]"), "{config}");
    for file in [".omp/agent/mcp.json", ".gemini/config/mcp_config.json"] {
        let servers = &json(&env.read(file))["mcpServers"];
        assert_eq!(servers["other"]["command"], "other-server", "{file}");
        assert_eq!(servers["grovekeeper"]["args"], json(r#"["mcp"]"#), "{file}");
    }
    assert!(
        fs::symlink_metadata(env.home.join(".gemini/AGENTS.md"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::read_link(env.home.join(".claude/skills/grovekeeper"))
            .unwrap()
            .join("SKILL.md")
            .is_file()
    );
    assert!(
        env.claude_log()
            .contains("mcp add-json --scope user grovekeeper")
    );

    // Install again: no file changes; then (installed twice, no edits) uninstall.
    env.gk(&["install", "--recall"]);
    assert_eq!(snapshot(&env.home), installed);
    assert_eq!(env.claude_log().matches("mcp add-json").count(), 1);
    env.gk(&["uninstall"]);
    assert_eq!(snapshot(&env.home), before);
    assert!(
        env.claude_log()
            .contains("mcp remove --scope user grovekeeper")
    );
    assert!(!env.data().join("skills").exists());
}

#[test]
fn uninstall_after_an_edit_removes_only_our_block() {
    let env = Env::new();
    let before = snapshot(&env.home);
    env.gk(&["install"]);
    let edited = format!("A line the user added.\n{}", env.read(".claude/CLAUDE.md"));
    env.write(".claude/CLAUDE.md", &edited);
    env.gk(&["install"]);
    env.gk(&["uninstall"]);

    assert_eq!(
        env.read(".claude/CLAUDE.md"),
        format!("A line the user added.\n{CLAUDE_RULES}")
    );
    let mut after = snapshot(&env.home);
    let mut expected = before;
    after.remove(Path::new(".claude/CLAUDE.md"));
    expected.remove(Path::new(".claude/CLAUDE.md"));
    assert_eq!(after, expected);
}

#[test]
fn a_symlinked_settings_file_stays_a_link() {
    let env = Env::new();
    env.write("dotfiles/claude-settings.json", CLAUDE_SETTINGS);
    let settings = env.home.join(".claude/settings.json");
    fs::remove_file(&settings).unwrap();
    symlink("../dotfiles/claude-settings.json", &settings).unwrap();
    let before = snapshot(&env.home);

    env.gk(&["install"]);
    assert_eq!(
        fs::read_link(&settings).unwrap(),
        Path::new("../dotfiles/claude-settings.json")
    );
    assert!(
        env.read("dotfiles/claude-settings.json")
            .contains("session-start")
    );

    env.gk(&["uninstall"]);
    assert_eq!(snapshot(&env.home), before);
}

#[test]
fn dry_run_writes_nothing() {
    let env = Env::new();
    let before = snapshot(&env.root);
    let output = env.gk(&["install", "--recall", "--nudge", "--dry-run"]);
    assert!(String::from_utf8_lossy(&output.stdout).contains("nothing was written"));
    assert_eq!(snapshot(&env.root), before);
    assert_eq!(env.claude_log(), "");
}

#[test]
fn purge_never_touches_the_configured_vault() {
    let env = Env::new();
    let home = snapshot(&env.home);
    let vault = snapshot(&env.vault);
    env.gk(&["install"]);
    assert!(env.state().exists() && env.data().exists());

    env.gk(&["uninstall", "--purge"]);
    assert_eq!(snapshot(&env.vault), vault);
    assert_eq!(snapshot(&env.home), home);
    assert!(!env.state().exists());
    assert!(!env.data().exists());
}

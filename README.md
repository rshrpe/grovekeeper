# grovekeeper

Code graphs, project memory and session metrics for coding agents, kept on your machine and switched on one repository at a time.

`grovekeeper` is a single binary. It is the command-line tool, the MCP server your agents call (`grovekeeper mcp`), the optional Git hooks, and the installer that registers it with your agent harnesses.

## What it does

- **A code graph per worktree.** Each Git worktree gets a graph of its files, classes, functions and methods with their imports, calls, inheritance and type uses, parsed with tree-sitter. Agents ask it structural questions: where is this defined, what calls it, what does a change affect, how do two worktrees differ. Every query first brings the graph up to date from the current files, uncommitted edits included, and a result is withheld if sources or consent change while it runs. Parsed facts are cached by content and shared by all worktrees of a clone, so a new worktree's first query reuses them.
- **Project memory.** In `memory` mode, agents can search and read decisions, facts and lessons kept as Markdown notes in a vault, and save, accept, supersede or verify a note only after you approve that exact change. Notes are never deleted. The vault is plain Markdown; [Obsidian](https://obsidian.md) is a good viewer but is not required.
- **Session metrics.** For enabled repositories, grovekeeper reads the harnesses' own session files and keeps counts only (tokens, turns, tool calls and errors, checks run, edited file extensions), per session and per branch, so you can compare how sessions went. Prompts and code are never stored, and locations outside enabled repositories only as hashes. See [PRIVACY.md](PRIVACY.md) for everything it reads and keeps, including the copies of your harness configuration files that `install` keeps for undo.
- **Opt-in at every level.** Installing enables no repository. Each repository is off until you choose `graph` or `memory`, and a single session can opt out. Session-start recall, the pre-tool nudge and Git hooks are separate opt-ins.

Languages: Java, Python, TypeScript, TSX, JavaScript, Astro, C and Rust.

## Platforms and harnesses

- Linux and macOS, on x86_64 and arm64. Windows is not supported. The Linux release builds are made on Ubuntu 22.04 and need a glibc-based distribution with glibc 2.35 or newer; on older glibc they fail with `GLIBC_2.xx not found`, and on musl distributions such as Alpine they do not run. There, build with `cargo install` (below).
- Git 2.31 or newer.
- Agent harnesses: Claude Code, Codex CLI, OMP (oh-my-pi) and Antigravity CLI. `grovekeeper install` sets up each one it finds under your home directory.

| | Claude Code | Codex | OMP | Antigravity |
|---|---|---|---|---|
| Graph and memory tools (MCP) | yes | yes | yes | yes |
| Rules block | yes | yes | yes | yes |
| Session metrics | yes | yes | yes, collected by another harness's hook or `metrics collect` | no (its records have no working directory) |
| Session-start recall (`--recall`) | yes | yes | no (it runs no shell-command hooks) | yes |
| Pre-tool nudge (`--nudge`) | yes | yes | no | no (its pre-tool hooks cannot add advice) |

Optional: [`gh`](https://cli.github.com), logged in, adds pull request data to the metrics of repositories hosted on GitHub. It is the only network use; `[metrics] gh = false` turns it off.

## Install

With the release installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/rshrpe/grovekeeper/releases/latest/download/grovekeeper-installer.sh | sh
```

What the script does, plainly:

- It downloads the archive for your platform from the latest GitHub release and checks it against the SHA-256 checksum written into the script. The check runs only if the `sha256sum` command exists; otherwise the script prints that it is skipping the check and installs anyway. A Mac without `sha256sum` therefore gets no check: use the manual route below.
- It puts `grovekeeper` in `~/.cargo/bin` (`$CARGO_HOME/bin` if you set `CARGO_HOME`).
- **If that directory is not already on your `PATH`, it edits your shell profiles.** It writes `~/.cargo/env` and `~/.cargo/env.fish`, and adds a line that sources `~/.cargo/env` to `~/.profile`, to whichever of `~/.bashrc`, `~/.bash_profile` and `~/.bash_login` exist, and to `~/.zshrc` (or `~/.zshenv`). It also creates `~/.config/fish/conf.d/grovekeeper.env.fish`, even if you do not use fish. To prevent all of this, run it as `... | GROVEKEEPER_NO_MODIFY_PATH=1 sh` and add the directory to `PATH` yourself.
- **It records the install in `~/.config/grovekeeper/grovekeeper-receipt.json`** (under `$XDG_CONFIG_HOME` if set): the install directory, the version and the GitHub repository it came from. grovekeeper itself never reads it. To skip it, run the script with `GROVEKEEPER_DISABLE_UPDATE=1` as well.

Then open a new shell (or run `. ~/.cargo/env`) so `grovekeeper` is on your `PATH` before the next step.

To read the script first, download it and run it with `sh`. Or take the archive and its `.sha256` file for your platform from the [releases page](https://github.com/rshrpe/grovekeeper/releases), check it with `sha256sum -c` on Linux or `shasum -a 256 -c` on macOS, and unpack it wherever you like.

Or build it with Cargo (Rust 1.95 or newer and a C compiler):

```sh
cargo install --locked --git https://github.com/rshrpe/grovekeeper
```

Each release archive holds the binary, this README, [PRIVACY.md](PRIVACY.md), the [LICENSE](LICENSE) and `THIRD_PARTY_LICENSES.md`.

## Set up your agents

```sh
grovekeeper install --dry-run      # show every change, write nothing
grovekeeper install                # register with every harness found
grovekeeper install --recall --nudge
```

For each harness it finds (or only those named with `--harness claude,codex,omp,antigravity`), `install`:

- writes the skill to `~/.local/share/grovekeeper/skills/grovekeeper/SKILL.md` and links it into the harness's skill directory where it has one (`~/.claude/skills/`, and `~/.codex/skills/` if that exists);
- adds a short block between `<!-- grovekeeper:start -->` and `<!-- grovekeeper:end -->` markers to the harness's rules file (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.omp/agent/RULES.md`, `~/.gemini/AGENTS.md`). A rules file that is a symlink is edited at its target, once even when several harnesses share it;
- registers the MCP server `grovekeeper` (Claude Code through `claude mcp add-json --scope user`, Codex in `~/.codex/config.toml`, OMP in `~/.omp/agent/mcp.json`, Antigravity in `~/.gemini/config/mcp_config.json`);
- adds its hook entries (Claude Code `~/.claude/settings.json`, Codex `~/.codex/hooks.json`, Antigravity `~/.gemini/config/hooks.json`). By default these are a session-start hook and, for Claude Code, a session-end hook that record metrics. `--recall` makes the session-start hook also list accepted memory titles in `memory`-mode repositories. `--nudge` adds a pre-tool hook that suggests the graph tools when an agent searches source by hand. `--no-metrics` leaves out the metrics part: the session-start hook is then installed only with `--recall` (as `session-start --no-metrics`), and the session-end hook not at all.

It changes only its own block, server entry, hook entries and links. JSON keeps its key order and indentation, and TOML its formatting and comments. Before changing a file it saves a copy under `~/.local/state/grovekeeper/backups/` (the last five runs are kept). It writes nothing into your projects and enables no repository. Running it again with the same options changes nothing.

**`install` is declarative: the hook entries follow the options of each run.** Running `grovekeeper install` without `--recall` or `--nudge` removes those hooks if an earlier run added them, and prints `removed: …` for each. Always pass the options you want to keep.

Things `install` cannot do for you, which it prints when they apply:

- **OMP:** add `~/.local/share/grovekeeper/skills` to `skills.customDirectories` in `~/.omp/agent/config.yml` so OMP finds the skill.
- **Codex:** run `/hooks` in Codex once and trust the new hooks; Codex skips hooks it does not trust.
- **Claude Code without the `claude` command on `PATH`:** run the printed `claude mcp add-json` command yourself.
- **A rules file whose grovekeeper markers are damaged** (one is missing, doubled or out of order) is left untouched with a note. Fix the markers by hand and run `install` again.

Restart running agent sessions afterwards so they load the skill and the MCP server.

## Enable a repository

```sh
cd your/repository
grovekeeper enable graph           # code graph and session metrics
grovekeeper enable memory          # the same, plus project memory
grovekeeper enable graph --hooks   # also install Git hooks (below)
grovekeeper enable off             # turn it off again
```

| Mode | Code graph | Session metrics | Project memory |
|---|---|---|---|
| not set (default) | no | no | no |
| `off` | no | no | no |
| `graph` | yes | yes | no |
| `memory` | yes | yes | yes |

- The mode is saved as `grovekeeper.mode` in the repository's own Git config, so every worktree of the clone and every harness shares it. A separate clone decides separately. Global Git config and includes are never read for it.
- `enable` prints in plain words what it turns on. For `graph` and `memory` it imports the repository's past sessions for metrics right away, with progress; `--no-backfill` skips that.
- The graph is written to `.grovekeeper/` in each worktree. That folder holds a `.gitignore` of `*`, so it is never committed and no ignore file of yours is edited. The shared fact cache goes to `grovekeeper/` in the common Git directory (`.git/grovekeeper/` in a normal clone). To leave a subtree out of the graph, list it in `.grovekeeperignore` at the worktree root, in `.gitignore` syntax. Files over 1 MiB and files that do not parse appear as nodes without contents.
- `enable off` removes the repository's graphs, fact cache and Git hooks and stops recording metrics. Metrics already recorded are kept until you run `grovekeeper metrics forget --repo PATH`.
- `grovekeeper general-memory on|off` allows or forbids, for this repository, memory notes shared by all repositories (`General/Memory/` in the vault). It is off by default.

**Git hooks** (`--hooks`) keep graphs current after `git checkout`, `git worktree add`, `git merge` and rebases, so the next query has little to do. Without them, the first query after such a change brings the graph up to date instead. The hooks point `core.hooksPath` at shims in `.git/grovekeeper/hooks/` that also run the hooks the repository already had, including a hooks path set by tools such as Husky or Lefthook. They never delay Git by more than 2 seconds, and if the `grovekeeper` binary is missing they run only your original hooks. `grovekeeper hooks status` shows whether they work. A hook you add to the repository after `--hooks` is forwarded only once you run `grovekeeper enable <mode> --hooks` again (`hooks status` lists it under `unforwarded`); the same command repairs the shims after the repository moved. To remove the hooks, run `grovekeeper enable off` (which also removes the graphs, which rebuild) and enable again without `--hooks`.

**One session or one operation.** `GROVEKEEPER_SESSION=off` in an agent's environment, or the MCP tool `knowledge_session` with `{"mode": "off"}`, turns graph, memory and metrics off for that session without changing the saved mode. `--once` on a command (`allow_once` on an MCP call) permits a single graph or memory operation in a repository that is off or not set. It never overrides a session that is off.

## Using it by hand

Your agents follow the skill; you rarely need these. Commands work on the repository containing the current directory unless you give a path. Most print JSON; `enable` prints plain lines, `doctor` prints text (JSON with `--json`) and `metrics evidence` prints Markdown.

```sh
grovekeeper policy                 # the consent decision for this repository
grovekeeper status                 # graph fresh, stale or missing (exit 0, 3, 4; 5 denied)
grovekeeper ensure                 # bring the graph up to date
grovekeeper query_graph . --json '{"question": "session parser"}'
grovekeeper affected . --json '{"since": "origin/main"}'    # what a branch's changes affect
grovekeeper memory search --json '{"query": "retry policy"}'
grovekeeper dashboard              # an Obsidian Bases view of this repository's notes
grovekeeper metrics summary        # totals and medians per harness, the newest 50 sessions (--limit, up to 200)
grovekeeper metrics evidence --path . --branch my-branch   # one Markdown row per session
grovekeeper metrics collect        # read new session files now (and refresh PR data with gh)
grovekeeper config                 # the effective configuration and where each value came from
grovekeeper doctor                 # how everything is set up, and what looks wrong
grovekeeper --help
```

The graph tools are `query_graph`, `get_node`, `get_neighbors`, `get_community`, `god_nodes`, `graph_stats`, `shortest_path`, `import_cycles`, `affected`, `get_section` and `diff`, and each needs the worktree path. The memory actions are `search`, `get`, `save`, `accept`, `supersede`, `verify` and `lint`. `grovekeeper --help` lists their arguments, and the skill describes them in full. Errors print `{"error": kind, "reason": text}` and exit non-zero.

## Configuration

Optional, in `~/.config/grovekeeper/config.toml` (`$XDG_CONFIG_HOME/grovekeeper/config.toml`). grovekeeper never writes this file, and every key is optional:

```toml
[paths]
memory_vault = "~/Notes/Engineering"   # default: ~/.local/share/grovekeeper/vault

[metrics]
enabled = true    # false: record no session metrics anywhere, and leave out the metrics hooks at the next install
gh = true         # false: never call gh; pull request fields stay empty

[setup]
extra_paths = ["~/notes/agent-workflow.md"]   # more instruction or skill files whose versions are tracked
```

- Paths must be absolute or start with `~/`.
- Unknown keys are reported as notices by `grovekeeper config` and `doctor`, not errors. This covers 0.1's `graph_vault_root` and `obsidian_cli`, which are no longer used.
- Malformed TOML, a value of the wrong type, or a config path that is not a regular file is an error, never a reason to pick another vault.
- The environment variable `GROVEKEEPER_MEMORY_VAULT`, when set and not empty, overrides `memory_vault`.

Other environment variables: `GROVEKEEPER_SESSION=off` opts the process and its session out. The standard `XDG_CONFIG_HOME`, `XDG_STATE_HOME` and `XDG_DATA_HOME` (absolute paths only) move grovekeeper's configuration, its state (default `~/.local/state/grovekeeper`) and its data (default `~/.local/share/grovekeeper`).

## Upgrading

Install the new binary the way you installed the old one (run the installer again, or `cargo install --locked --git https://github.com/rshrpe/grovekeeper` again). Then re-run `grovekeeper install` **with the same options as before** (`--recall`, `--nudge`, `--no-metrics`, `--harness`). It updates the skill, the rules block, the MCP registration, the hook entries and the Git hook shims of every enabled repository to the new binary. Restart running agent sessions.

Graphs and fact caches are rebuilt automatically when a new version changes their format. The metrics database is migrated forward, and an older binary refuses a newer database rather than change it.

## Upgrading from 0.1 (Python)

0.1 was a Python package (`graphify-worktree`) built on Graphify and uv. 0.2 is a rewrite: graphs are built in-process with tree-sitter, nothing needs Python, uv or Graphify, and the names changed (the command `grovekeeper`, the MCP server `grovekeeper`, the skill `grovekeeper`, the Git config key `grovekeeper.mode`, the session switch `GROVEKEEPER_SESSION`, the graph folder `.grovekeeper/`). 0.2 does not read or remove 0.1's registrations, so remove 0.1 first:

1. **Note each repository's 0.1 settings** before removing anything: in each repository, `git config --get harness.knowledgeMode` (`graph` or `obsidian`) and `git config --get harness.generalMemory`. Step 5 needs them, and `grovekeeper doctor` later offers to delete these keys.
2. **Remove 0.1's Git hooks** in each repository where you installed them: `graphify-worktree hooks uninstall PATH`.
3. **Run 0.1's `uninstall.sh`** from the `v0.1.0-python` tag: preferably in the 0.1 checkout you installed from, or in a clone of this repository after `git checkout v0.1.0-python -- uninstall.sh`. It needs uv, and it removes 0.1's harness registrations and its uv tool. It removes 0.1's `worktree-knowledge` skill link in your shared skills directory only if the link points into the checkout the script runs from; otherwise delete that link by hand, or agents may keep loading the old skill.
4. **Install 0.2** as above and run `grovekeeper install`, adding `--recall` and `--nudge` if you used 0.1's session recall or nudge.
5. **Re-enable each repository:** `grovekeeper enable graph` where 0.1's mode was `graph`, and `grovekeeper enable memory` where it was `obsidian`. Run `grovekeeper general-memory on` where general memory was on.
6. **Point 0.2 at your vault.** 0.2's default vault is `~/.local/share/grovekeeper/vault`, not 0.1's `~/Obsidian/Engineering`. If you used 0.1's default, set `[paths] memory_vault = "~/Obsidian/Engineering"`; a `memory_vault` key already in your configuration file keeps working (the `WORKTREE_KNOWLEDGE_*` variables are no longer read). Existing notes are read as they are: the note format and each repository's notes folder are unchanged.

What 0.1 leaves behind, which 0.2 does not use: `graphify-out/` folders in your worktrees, `harness.*` keys in repositories' Git config, the `graphify-out/` line in your global Git ignore file, 0.1's generated vaults, and its `retirement/` records and `backups/` in `~/.local/state/grovekeeper/` and `~/.local/share/grovekeeper/`. `grovekeeper doctor` run in a repository lists that repository's leftovers with the command to remove each. Make sure a `graphify-out/` folder holds nothing you want to keep before deleting it.

## Uninstalling

```sh
grovekeeper uninstall              # undo install and remove the Git hooks of every enabled repository
grovekeeper uninstall --purge      # also turn grovekeeper off everywhere and delete its data
```

`uninstall` restores each harness file that `install` changed byte for byte if nothing else changed it since, and otherwise removes only grovekeeper's block, server entry and hook entries from it. It removes the skill and its links, and the Git hooks of every enabled repository. If a step fails it carries on with the others, reports each failure, and exits non-zero at the end; fix the cause and run it again. Without `--purge`, repositories stay enabled (it prints the `grovekeeper enable off` command for each) and recorded data stays.

`--purge` also turns grovekeeper off in every enabled repository (removing graphs, caches and `grovekeeper.*` Git config keys) and deletes what 0.2 created in `~/.local/state/grovekeeper/` and `~/.local/share/grovekeeper/`: the registry, the install manifest with its copies of your harness files as they were before install, the backups, the metrics database with its opt-out markers, and the skill. It does this only if every other step succeeded. It finds repositories through the registry, which lists only those enabled with `grovekeeper enable`: in a repository used only with `--once` (`allow_once`), or whose mode was set with `git config` by hand, run `grovekeeper enable off PATH` to remove its `.grovekeeper/` and fact cache. `enable off` deletes only the files grovekeeper wrote in `.grovekeeper/` and says so when it leaves anything else there, or a `.grovekeeper/` that Git tracks.

- It **never deletes the memory vault**, wherever it is, and it keeps your configuration file.
- Any other entry in those directories is kept and named, with the command to delete it. That includes `nudge/` in the state directory (0.1 and 0.2 write the same files there) and 0.1's `retirement/` and `backups/`, so the directories may remain.
- A repository you had already turned `off` keeps `grovekeeper.mode = off` in its Git config; remove it with `git config --unset grovekeeper.mode` in that repository.
- Purge deletes the opt-out markers. [PRIVACY.md](PRIVACY.md) explains what that means if you install again later.

Last, delete the binary (`uninstall` prints its path and these leftovers; use `cargo uninstall grovekeeper` if you installed it with Cargo). If you used the release installer:

- If it edited your shell profiles, remove the line that sources `~/.cargo/env` from them and delete `~/.config/fish/conf.d/grovekeeper.env.fish`. `~/.cargo/env` and `~/.cargo/env.fish` stay; keep them if other programs in `~/.cargo/bin` (for example a rustup install) use them, otherwise delete them too.
- Delete its install record `~/.config/grovekeeper/grovekeeper-receipt.json`, and then the directory if it is empty (`--purge` keeps the configuration directory).

## Troubleshooting

```sh
grovekeeper doctor            # in the repository in question
grovekeeper doctor --json     # the same, for an issue report
```

`doctor` changes nothing. It reports the version and binary; the configuration and where each value came from; each harness's rules block, MCP registration, hook entries and skill links; the repository's mode, Git hooks and graph state; the enabled repositories; and the metrics database with the last collection. Problems are listed under `findings`, each with what to do. For example:

- An MCP server or hook runs a binary that no longer exists, or not this one: re-run `grovekeeper install` with your usual options.
- The rules markers are damaged: fix them by hand.
- Git hooks stopped working because the repository moved: run `grovekeeper enable <mode> --hooks` in it. Because another tool reset `core.hooksPath`: run `grovekeeper enable off` first (the graphs and caches are deleted and rebuild), then `grovekeeper enable <mode>` with or without `--hooks`.
- "session line(s) not recognised": a harness changed its session format. Please open an issue with the `doctor --json` output. It holds counts and paths, not session content; check the paths before you post it.

If a tool answers `denied`, run `grovekeeper policy`: the repository is off or not set, or the session opted out.

## Building and contributing

```sh
cargo build --release --locked
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo deny check
```

Releases are built by [`dist`](https://github.com/axodotdev/cargo-dist) when a version tag such as `v0.2.0` is pushed: archives for the four targets with SHA-256 checksums, the shell installer, and `THIRD_PARTY_LICENSES.md` generated with [`cargo-about`](https://github.com/EmbarkStudios/cargo-about). Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## License

MIT. See [LICENSE](LICENSE).

# Privacy

grovekeeper runs on your machine only. It has no telemetry, makes no LLM calls, and never asks for or uses credentials. It does keep copies of the harness configuration files that `install` changes, so `uninstall` can undo it (`<state>/install/pristine/` and `<state>/backups/`, below). Those copies hold whatever the files hold, including API keys or tokens that other tools keep there, until `uninstall --purge` deletes them. The one network use is described under [Network](#network).

Nothing happens in a repository until you enable it (`grovekeeper enable graph` or `grovekeeper enable memory`). The one exception is a single operation you or an agent request explicitly with `--once` (MCP `allow_once`): a graph operation then builds the graph in `.grovekeeper/` and the fact cache in the common Git directory, as it would in an enabled repository, but records no metrics. Such a repository is not registered, so `uninstall --purge` does not find it; `grovekeeper enable off PATH` there removes those files. Installing grovekeeper registers it with your coding-agent harnesses and enables no repository.

## What it reads

- **Source files of enabled repositories**, to build the code graph: tracked files and untracked files that are not ignored. Files over 1 MiB are not parsed.
- **Memory notes** in the configured vault, for repositories in `memory` mode.
- **Git metadata** of enabled repositories: branches, commits, merges, reverts and the repository's own Git configuration. grovekeeper never fetches or pushes.
- **The harnesses' own session files**, to record session metrics:
  - Claude Code: `~/.claude/projects/`
  - Codex: `~/.codex/sessions/`
  - OMP: `~/.omp/agent/sessions/`

  Antigravity's session records carry no working directory, so they are not read. A session file is parsed in full, but only the parts whose working directory is inside an enabled repository are recorded (see below).
- **Setup files**, so sessions can be compared across setup versions: each installed harness's rules file (such as `~/.claude/CLAUDE.md`), the `SKILL.md` files in its skill directories, the files listed in `[setup] extra_paths`, and `CLAUDE.md` and `AGENTS.md` at the root of each worktree of an enabled repository. Only their paths and content hashes are kept, never their text.
- **The harnesses' configuration files** under your home directory, when you run `grovekeeper install`, `uninstall` or `doctor`.
- **Hook input** from the harnesses: the session id, working directory and, for Claude Code's session end, the path of the transcript that just finished. The pre-tool nudge hook (`--nudge`) also reads the tool's name and input (the search command, or the path of the file being read) to decide whether to suggest the graph tools. None of the hook input is stored, except a hash of the session id for the nudge counters.

Metrics are read when you enable a repository (its past sessions are imported then; `--no-backfill` skips that), when a session starts in a harness with a session-start hook (at most 0.5 s, skipping files written to in the last 5 minutes), when a Claude Code session ends (only that transcript), and when you run `grovekeeper metrics collect`. `grovekeeper install` reads no session files.

## What it records about sessions

Only for session parts attributed to an enabled repository, only when `[metrics] enabled` is not `false`, and never for a session that opted out:

- harness, session id, model and effort setting
- the repository (the path of its common Git directory), the worktree path and the branch
- start and end times
- token counts (input, output, cache) and model turns
- counts of tool calls, tool errors and tool errors that were corrected
- recognised build, test and lint checks: the program label (for example `cargo test`) and whether each run passed
- the extensions of edited files (for example `.rs`), not their names
- which setup snapshot was active

Per branch with sessions (a "work item"): whether it was merged, is open or is gone, its merge commit and reverts, and, with `gh`, the pull request number, when the pull request was opened and merged, the state of its checks, the number of review findings and rework counts. Events recorded through `grovekeeper metrics record` or the `metrics_record` tool (`task_category`, `review_findings`) have fixed schemas with no free text.

It never records prompts, responses, code, file contents, file names, command lines (beyond the check label), or tool input and output.

**Locations outside enabled repositories are kept only as hashes.** Session files are remembered by a hash of their path (with size and modification time), so they are not parsed again needlessly. A working directory that is not in an enabled repository is remembered only as a hash, so enabling that repository later can import its past sessions. No path outside an enabled repository is stored in readable form, except the harness-level setup file paths above.

### Opting a session out

Set `GROVEKEEPER_SESSION=off` in the environment of the agent, or have the agent call the MCP tool `knowledge_session` with `{"mode": "off"}`. Graph, memory and metrics then stop for that session. grovekeeper records an opt-out marker (a session id, or a hash of the worktree root with a time interval) in `<state>/metrics/optout/`, deletes anything already recorded for that session, and never records it again. Claude Code, Codex and OMP sessions that called `knowledge_session` off are also recognised from their session files.

## Where it stores things, with which permissions

grovekeeper's own directories are created `0700` and its files `0600`.

| What | Where |
|---|---|
| Configuration (you write it; grovekeeper never does) | `$XDG_CONFIG_HOME/grovekeeper/config.toml` (default `~/.config/grovekeeper/config.toml`) |
| The release installer's install record: install directory, version and source repository (written by the installer script, not by grovekeeper, and with your default permissions; `GROVEKEEPER_DISABLE_UPDATE=1` skips it) | `$XDG_CONFIG_HOME/grovekeeper/grovekeeper-receipt.json` |
| Metrics database | `<state>/metrics/metrics.sqlite` |
| Opt-out markers | `<state>/metrics/optout/` |
| Enabled repositories and their worktree paths | `<state>/repos.json` |
| What `install` changed: a hash of its last write to each harness file, and a byte-for-byte copy of each file as it was before the first change | `<state>/install/manifest.json`, copies in `<state>/install/pristine/` |
| Copies of harness files before `install` or `uninstall` changed them (the last 5 runs) | `<state>/backups/` |
| Pre-tool nudge counters, keyed by a hash of the session id | `<state>/nudge/` |
| The skill | `<data>/skills/grovekeeper/SKILL.md` |
| Fact cache and Git hook shims of a repository | `<common Git directory>/grovekeeper/` |
| Code graph of a worktree (contains a `.gitignore` of `*`) | `<worktree>/.grovekeeper/` |
| Mode and general-memory setting | `grovekeeper.mode` and `grovekeeper.generalMemory` in the repository's own Git config |
| Memory notes, the dashboard and weekly reports (`memory` mode) | the vault (default `<data>/vault`) |

`<state>` is `$XDG_STATE_HOME/grovekeeper` (default `~/.local/state/grovekeeper`) and `<data>` is `$XDG_DATA_HOME/grovekeeper` (default `~/.local/share/grovekeeper`).

The weekly report for a `memory`-mode repository is written into the vault at `Projects/<name>-<id>/Reports/weekly.md`, and an aggregate of the repositories with general memory on at `General/Reports/weekly.md`. It contains the counts above. If you sync or share the vault, these reports go with it.

`grovekeeper install` also writes into the harnesses' configuration under your home directory: a marked block in each rules file, the `grovekeeper` MCP server entry, its hook entries and links to the skill. It changes nothing else in those files.

## Network

The only network use is `gh`, GitHub's own command-line tool, running under your existing `gh` login. grovekeeper calls it to read pull request data (number, checks, reviews and review threads) for branches with recorded sessions, which sends GitHub the repository's owner and name and each branch name. It writes nothing to GitHub.

- It runs only during a full `grovekeeper metrics collect` and `grovekeeper metrics evidence`, never from a hook or the MCP server.
- Only for repositories with a GitHub remote, and only if `gh` is installed.
- `[metrics] gh = false` in the configuration turns it off. Pull request fields then stay empty.

Downloading grovekeeper with the release installer is a separate network use by that script; see the README.

## Stopping and deleting

- **`grovekeeper enable off [PATH]`** stops recording for that repository and removes its graphs, fact cache and Git hooks. It keeps what was already recorded.
- **`grovekeeper metrics forget --repo PATH`** deletes the recorded sessions, work items, events and repository setup files of one repository; **`grovekeeper metrics forget`** deletes them for every repository. Sessions of a repository that is still enabled are imported again when their files change, so run `enable off` first. Some records are not tied to one repository and stay until `uninstall --purge`: the paths and hashes of harness-level setup files, and the list of session files already read (path hashes with size and modification time, and hashes of working directories that were not recorded). Weekly reports already written to the vault stay until you delete them.
- **`[metrics] enabled = false`** stops all metrics recording everywhere: nothing is collected, no events are recorded, no work items are refreshed (so `gh` is not called), and no weekly report is written. `metrics summary` and `metrics evidence` still show what was recorded before, and `metrics forget` still deletes it. The next `grovekeeper install` leaves out the metrics hooks.
- **`grovekeeper uninstall --purge`** turns grovekeeper off in every registered repository (graphs, caches, Git hooks and `grovekeeper.*` keys) and deletes the entries in `<state>` and `<data>` that this version creates: the registry, the install manifest with its copies of your harness files, the backups, the metrics database with the opt-out markers, and the skill. It never deletes the memory vault, and it keeps your configuration file. Any other entry in those directories is left in place and named, with the command to delete it; this includes `<state>/nudge/` (grovekeeper 0.1 writes the same files there) and grovekeeper 0.1's `<state>/retirement/` and `<data>/backups/`.

**Purge deletes the opt-out markers too.** A session that was opted out only through `GROVEKEEPER_SESSION=off` leaves no trace in its own session file, so if you later install grovekeeper again and enable the same repository, that session would be imported again. Sessions opted out through `knowledge_session` off are recognised from their session files and stay excluded.

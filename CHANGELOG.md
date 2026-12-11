# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.2.0] - Unreleased

A rewrite in Rust: one `grovekeeper` binary replaces the Python package. It does not read 0.1's names or registrations; README's "Upgrading from 0.1 (Python)" lists the steps.

### Changed
- **One binary, no Python.** `grovekeeper` is the CLI, the MCP server (`grovekeeper mcp`, stdio), the Git hook dispatcher, the harness hook commands and the installer. Python, uv and Graphify are no longer used. The skill, rules block and hook shim are embedded, so `grovekeeper install` works from a downloaded binary.
- **New names throughout:** command `grovekeeper` (was `graphify-worktree` and `graphify-worktree-mcp`), MCP server `grovekeeper` (was `graphify`), skill `grovekeeper` (was `worktree-knowledge`), Git config `grovekeeper.mode` and `grovekeeper.generalMemory` (were `harness.knowledgeMode` and `harness.generalMemory`), session opt-out `GROVEKEEPER_SESSION=off` (was `HARNESS_KNOWLEDGE_MODE=off`), graph folder `.grovekeeper/` (was `graphify-out/`), Git hook shims in `<common Git dir>/grovekeeper/hooks/`.
- **Mode `memory` replaces `obsidian`.** The vault is plain Markdown; Obsidian is a viewer, not a requirement. The note format and each repository's notes folder are unchanged, so existing vaults keep working.
- **`enable off|graph|memory [PATH]` replaces `configure`.** It prints what it turns on, imports the repository's past sessions for metrics (`--no-backfill` skips that), and installs Git hooks only with `--hooks`. `enable off` removes the repository's graphs, fact cache and hooks; recorded metrics stay until `metrics forget`. `general-memory on|off` replaces `configure --general-memory`.
- **The graph is built in-process with tree-sitter** (Java, Python, TypeScript, TSX, JavaScript, Astro, C, Rust). Per-file facts are cached by content hash in the clone's common Git directory and shared by all its worktrees, so a new worktree's first query builds its graph from the cache; every update is incremental, and `configure --incremental` is gone. Freshness compares the file set and content (stat data, hashing only what changed); HEAD and branch are shown, not compared. A file over 1 MiB, one that does not parse, or one whose parse takes over 200 ms stays a file node without contents. References that resolve to nothing in the repository are dropped and counted as `unresolved`.
- **Subtrees are excluded with `.grovekeeperignore`** (gitignore syntax) instead of `--scope`.
- **Git hooks act on `post-checkout`, `post-merge` and `post-rewrite`** (`post-commit` is ignored), run `ensure` within 2 seconds, start no background work, and run only the original hook when the binary is missing.
- **`get_pr_impact` is `affected` with `since: <ref>`.**
- **Configuration:** `[paths] memory_vault` (default now `$XDG_DATA_HOME/grovekeeper/vault`), `[metrics] enabled`, `[metrics] gh` and `[setup] extra_paths`. Unknown keys, including 0.1's `graph_vault_root` and `obsidian_cli`, are notices instead of errors. `GROVEKEEPER_MEMORY_VAULT` is the only location variable; the `WORKTREE_KNOWLEDGE_*` variables are not read.
- **Installer:** `grovekeeper install [--harness …] [--dry-run] [--recall] [--nudge] [--no-metrics]` replaces `install.sh` and its variables. It plans the whole run before writing, edits only its own marker block, MCP entry, hook entries and skill links, keeps JSON key order and TOML formatting, follows symlinked rules files, and is declarative: hook entries follow each run's options, so a run without `--recall` or `--nudge` removes those hooks (`removed: …`). A rules file with damaged markers is left untouched with a note.

### Added
- **Session metrics** for repositories in `graph` or `memory` mode, from the harnesses' own session files (Claude Code, Codex, OMP; Antigravity is reported as unsupported): tokens, turns, tool calls and errors, recognised checks and whether their first run passed, edited file extensions and the setup version, per session and per branch, with merge and revert outcomes from Git and, through `gh`, pull request data. Collected at enable, at session start (0.5 s budget), at Claude Code session end and by `grovekeeper metrics collect`. Read with `metrics summary`, `metrics evidence` and the `metrics_summary` MCP tool; events recorded with `metrics record` and `metrics_record`; `metrics forget` deletes. A weekly report is written into the vault for `memory`-mode repositories. Nothing is stored for a session that opted out, and opting out afterwards deletes what was recorded. `[metrics] enabled = false` stops all of it (collection, events, work-item refresh and `gh` calls, weekly reports); recorded data stays readable and deletable.
- **`grovekeeper uninstall [--purge]`.** Restores each harness file byte for byte when nothing else changed it since install, otherwise removes only grovekeeper's entries; removes Git hooks everywhere; continues past a failed step and exits non-zero at the end. `--purge` turns grovekeeper off everywhere and deletes only what 0.2 created in its state and data directories, keeping other entries (0.1's `retirement/` and `backups/`, `nudge/`) with a note, and never deletes a memory vault.
- **`grovekeeper doctor [--json]`**: versions, configuration, harness registrations, the repository's mode, hooks and graph, enabled repositories, metrics health, and 0.1 leftovers with the command to remove each.
- **`PRIVACY.md`**: what is read and stored, where, with which permissions, and how to delete it.
- **Release pipeline:** `dist` builds archives for x86_64 and arm64 Linux and macOS with SHA-256 checksums and a shell installer, on version tags. Archives include `LICENSE`, `README.md`, `PRIVACY.md` and `THIRD_PARTY_LICENSES.md` (generated with `cargo-about`). CI runs `cargo deny` for licences and advisories.

### Removed
- Generated Obsidian exports (`export`, `export --open`, `--wiki`), the Obsidian CLI setting and `graph_vault_root`.
- Export retirement (`retire` and its grants, receipts and quarantine).
- Upstream work memory (`learning save-result`, `learning reflect`), `list_prs` and `triage_prs`.
- `WORKTREE_KNOWLEDGE_DEBUG`, `WORKTREE_KNOWLEDGE_SKILL_DIR` and the deprecated `WORKTREE_KNOWLEDGE_GENERAL_MEMORY` and `WORKTREE_KNOWLEDGE_INCREMENTAL` variables.

### Performance
Median of five runs of the release binary on an 8-core, 16-thread desktop CPU (Linux, btrfs on NVMe, warm page cache), on three small repositories of 61–117 source files (one Java, one Python, one TypeScript/TSX). Each value is measured against its target, with 0.1 in brackets where known:
- Freshness check (`status`, nothing changed): 11–14 ms, target ≤ 30 ms [470 ms].
- Cold build (fact cache and graph removed): 28–58 ms, target ≤ 1 s [5.7 s].
- New worktree from the warm fact cache, first `graph_stats`: 33–55 ms, target ≤ 1 s.
- `query_graph` on a fresh graph: 18–25 ms, target ≤ 50 ms.
- Process start (`--version`): 2.7 ms, target ≤ 10 ms [67 ms].
- Large repository, not a target (shallow `microsoft/vscode`, 17,314 source files, 279k nodes): cold build 8.9 s, `ensure` after a one-file edit 5.4 s, `status` 0.53 s, `query_graph` 1.16 s.

## [0.1.0-python]

The Python package, tagged `v0.1.0-python`. Entries below are as they were written during its development.

### Added: Antigravity CLI as a fourth harness
- **Detected by `~/.gemini`**, skipped when it is absent, like the other harnesses. Claude Code, Codex and OMP wiring is unchanged.
- **MCP:** `mcpServers.graphify` in `~/.gemini/config/mcp_config.json` with `command` and `"timeoutSeconds": 600` (Antigravity's defaults are 180 s per call and 300 s to connect; the key replaces both). Other servers and keys (`disabled`, `env`, ...) are kept, the file is backed up before a rewrite, and uninstall removes only the `graphify` entry.
- **Rules:** the section goes into `~/.gemini/AGENTS.md`. When that file is a symlink to another rules file the installer manages (such as `~/.codex/AGENTS.md`), it is left alone, so the section is not written twice and the link stays. A link to any other file under HOME is edited at its target; a dangling link or one leaving HOME is reported and skipped. Uninstall mirrors this.
- **Session-start recall:** with `WORKTREE_KNOWLEDGE_SESSION_RECALL=1`, a `SessionStart` handler under the hook name `grovekeeper` in `~/.gemini/config/hooks.json` (other hook names such as `orca-status` are kept) runs the new `graphify-worktree recall --format antigravity`. It takes the directory from the payload's `cwd`, reads stdin only until one JSON value is complete (at most one second), and prints `{"injectSteps": [{"systemMessage": {"systemMessage": ...}}]}`, or `{}` when silent. Plain `recall` output is unchanged.
- **No nudge for Antigravity:** its `PreToolUse` output is a required permission decision with no advisory-context field, and its tool names differ (`read_file`, `run_command`, `call_mcp_tool`). `WORKTREE_KNOWLEDGE_NUDGE=1` reports it as not supported there.
- **Skill:** no extra link; `agy` 1.5.28 lists skills from `~/.agents/skills`.
- **`doctor`** reports Antigravity's MCP entry (with `disabled` and `timeout_seconds`) and recall hook, with findings for a missing, foreign, disabled or short-timeout registration and for a recall hook whose executable is missing.
- **Memory:** `recorded_by` accepts `antigravity`. This adds one value to the `recorded_by` enum of `memory_save`, `memory_accept`, `memory_supersede` and `memory_verify` (`tests/fixtures/mcp_tools.json` updated); earlier versions reject notes recorded this way.

### Changed: graphifyy 0.9.124
- **Pinned `graphifyy[mcp,sql]==0.9.124`** (was 0.9.93); the lock adds pyyaml 6.0.4. Every private upstream touchpoint in `test_upstream_contract.py` still matches.
- **Python ≥ 3.11.5 is required** (was 3.11), because upstream raised its floor to clear soupsieve advisories.
- **Three more MCP tools are proxied:** `affected` (reverse dependencies of a node), `import_cycles` and `get_section` (a Markdown section read from its source file, confined to the worktree). `query_graph` gains `seeds` and `demote_docs`. All go through the same consent and freshness gates as the other graph tools.
- **YAML files count as code.** Code-only graphs and the freshness manifest now include `.yaml`/`.yml`, so the first rebuild after upgrading reports changed sources. Upstream also bumped its AST cache schema, so that rebuild is a full extraction.

### Fixed: graphs that upstream's dedup would change on reload
- **The report and Obsidian export load `graph.json` as written.** They used `build_from_json`, which reruns upstream's dedup. That pass is not idempotent on its own output: in a monorepo with a `@jo/logging` package it folded the external `logging` node into the package, and the report then failed with `KeyError('logging')` against communities computed on the original graph. The graph is now loaded with `graphify.paths.load_node_link_graph`, so the published `graph.json`, its communities and `GRAPH_REPORT.md` describe the same nodes. Community members missing from `graph.json` are now named in the error instead of failing inside report generation.
- **Failed builds say what failed and only claim a retained graph when there is one.** Incomplete-output errors name the exception type and message (for example `KeyError: 'logging'`), and "previous graph retained" is added only when a previous `graph.json` exists.

### Changed: smaller memory results and a note word limit
- **Search results are snippets without provenance.** `memory_search` (and `memory search`) results keep `id`, `status`, `kind`, `title`, `path`, applicability, `scope`, `freshness` and the snippet, but no longer carry `provenance`; read it with `memory_get`. On four real notes a search went from about 7,900 to 4,100 characters, and a read from 5,300 to 3,200.
- **`memory_get` leaves out the metadata block by default.** It returns the content, provenance and applicability; the `metadata` block (which repeats the provenance and holds the full audit history) needs the new `include_audit: true` (CLI `--include-audit`). Write results are unchanged.
- **Note content is limited to 250 words.** `memory_save` refuses longer content (`invalid_memory_request`, CLI exit 1) and asks for one topic per note. This also applies to a replacement saved for a supersede. Existing notes are not checked and stay readable.
- **Why:** every coordinator and worker that searches or opens a note pays for it in context, so result size should not grow with provenance or note length.

### Added for the Orca workflow pilot (needs sign-off)
- **Persistent location settings: `~/.config/grovekeeper/config.toml`.** An optional `[paths]` table with `memory_vault`, `graph_vault_root` and `obsidian_cli`, read at call time from `$XDG_CONFIG_HOME/grovekeeper/config.toml` when `XDG_CONFIG_HOME` is absolute, otherwise `~/.config/grovekeeper/config.toml`, with the standard library's `tomllib` (no new dependency).
  - **Precedence:** a nonempty `WORKTREE_KNOWLEDGE_*` variable, then the TOML key, then the unchanged default. An empty variable now falls through to the file.
  - **Errors, not fallbacks:** a missing file is normal. Malformed TOML, a top-level key other than `paths`, an unknown key, a value that is not a nonempty string or not an absolute/`~` path, or a config path that is not a regular file (a symlink to one is followed) raises `SettingsError` (exit 1) instead of selecting another vault.
  - **Why:** variables exported while running `install.sh` were never persisted, and variables set only in a harness's MCP `env` left the CLI and recall on other paths. One file now serves the CLI, recall and every MCP server.
  - The file only selects paths: it grants no participation, session access, general memory or cleanup permission. `WORKTREE_KNOWLEDGE_SKILL_DIR` remains an environment-only installer option. Nothing creates the file.
- **`doctor` reports the configuration** under a new `configuration` key: the file path, whether it exists and each location's source (`environment`, `config` or `default`). A broken file is one finding, not one per location. A bounded `retirement` summary reports up to 50 registered export publication states without checking eligibility or touching vaults; no files or locks are created.
- **Generated exports record exactly what they own.** Every export incarnation gets an export UUID and an external record in `$XDG_STATE_HOME/grovekeeper/retirement/exports/<EXPORT_UUID>/record.json` (worktree, common Git and administrative directories with directory identities, including the worktree's parent; host; vault; generation; per-file size and SHA-256). The vault marker gains an independently versioned `export_manifest`; the code-graph provenance schema is unchanged.
  - Output is rendered into private staging and published only over files that still match a previous trusted export. Edited generated files and unowned files at generated paths make the export fail instead of being overwritten; authored notes and `.obsidian` stay untouched.
  - **Behaviour change:** wildcard pruning (stale community index pages, the previous `--wiki` pages) is replaced by ownership- and hash-based pruning. A previously generated file you edited now blocks the export instead of being deleted, and files no record owns (including pages left by an earlier version) stay in place.
  - File replacements are atomic with a durable publication record; an interrupted publication stays marked incomplete. The vault as a whole is not one atomic transaction.
  - Exports from earlier versions have no record. A re-export adopts only byte-identical regenerated files and refuses if any generated path differs.
- **`graphify-worktree retire`** (`prepare`, `reconcile`, `restore`, `policy show|grant|revoke`): retires the generated exports of removed linked worktrees into a recoverable same-filesystem quarantine (`.grovekeeper-quarantine/<EXPORT_UUID>/<OPERATION_UUID>/`, journal first, receipt after). CLI only; the MCP tool surface is unchanged.
  - Every command previews by default and creates nothing. `reconcile --all --apply` is rejected; an apply names one export UUID and its current `plan_sha256`, authorized by exactly one of `--grant` or `--confirmation`.
  - `prepare --apply` records a candidate and inventories local learning and unknown files under `graphify-out/` by hash; it exits 1 until that data is empty or covered by an inventory-bound `--local-data-approval` (discard, or verified retention outside the checkout). It never removes anything.
  - `reconcile` proves retirement from recorded identities and current Git/filesystem state: absent worktree under its unchanged parent, same common Git directory, no Git registration or administrative directory, matching manifest. Grovekeeper never fetches, prunes, deletes branches or worktrees, or stops workers.
  - Standing authorization is a separate grant (`retirement/grants/<GRANT_UUID>.json`) bound to this host, clone and explicit export roots, covering only unchanged manifest-owned generated files. It is independent of the coordinator's worktree-removal policy, and neither authorizes memory writes or local-learning loss. The default is report-only.
  - `restore` puts quarantined files back only into absent paths. A restored export can only be quarantined again with `--confirmation`.
  - The `retire` commands skip the Graphify/MCP version-pin check (metadata, files and Git only) but honour session opt-out. Reconcile previews can exit 0 with blocked candidates; operation errors (including an unknown grant), blocked prepare guards and applied blocked/partial operations exit 1; usage 2, denial 5, interrupt 130 naming the journal or lifecycle state to resume from. Retirement currently requires Linux `/etc/machine-id` and Git 2.36 or newer; unsupported hosts fail closed.
  - **Parent identity:** new export records save the worktree's parent directory identity, so their worktree can be retired after a skipped archive hook or UI removal; that preview warns `local graphify-out learning was not inventoried`. A record written before the parent was saved gains it at its next completed export of the same worktree; one neither re-exported nor prepared before removal stays blocked as `parent_identity_unrecorded`.
  - Reconciliation also warns when a worktree was removed despite a blocked preparation guard: export quarantine does not imply approved protection of checkout-local learning.
- **`orca.yaml`** for this repository: setup runs `uv sync --frozen --python 3.12` before agents start, and the archive script runs `graphify-worktree retire prepare . --apply` before removal. The hook can be skipped, so it only records candidates and early blockers.
- **Coordinator-boundary reconciliation, documented.** Whichever harness coordinates (Claude Code, Codex or OMP) runs `retire reconcile --all --dry-run` at startup/resume, after a completed worktree removal and at task completion, and applies eligible plans individually only under an approved grant. There is no daemon: nothing runs while every coordinator is closed, and a grant does not schedule work.

### Documentation corrected for the Orca workflow pilot
- INSTALL no longer claims every changed file is backed up. `~/.claude.json` (written by Claude's CLI) and the global Git ignore file are not; INSTALL now shows how to copy them first. The executable backup copies the entry itself (a symlink stays a symlink), not the uv environment behind it.
- README and INSTALL document the configuration file, its precedence and errors in place of the advice to set vault variables in each MCP server environment; INSTALL gains a "Configure locations" section (later sections renumbered).
- Uninstall lists what it leaves: the config file, retirement records, grants and receipts, and quarantine folders. Rollback starts with retirement: stop the archive hook and coordinator retirement, revoke grants, preview and approve restores, then uninstall.
- README states which commands skip the version-pin refusal.
- OMP skill-discovery guidance recognizes `skills.enableAgentsUser=true`. The installer's custom-directory hint is not proof of failed native discovery; verify a fresh session before changing settings.

### Changed after the 2026-10-22 review (needs sign-off)
- **Git hooks survive moving or renaming the repository.** `hooks install` records `core.hooksPath` as an absolute path, so after a move Git ran no hooks at all, including the user's own `pre-commit`, and `hooks install`/`uninstall` refused with "invalid owned hook manifest". A manifest whose paths differ from the real location only by the common Git directory prefix is now recognised as moved:
  - `hooks status` reports `state: "relocated"` with `moved_from` and exits 1, like a conflict.
  - `hooks install` re-homes it: shims, manifest and `core.hooksPath` are rewritten for the new location (an original hooks directory inside the old Git directory moves with it), so the original hooks run again. The result adds `moved_from`. If anything fails before the new `core.hooksPath` is published, the previous shims and manifest are put back.
  - `hooks uninstall` restores the saved original `core.hooksPath` (re-homed the same way) and removes the state.
  - A shim that Git runs against a moved manifest still exits 1 rather than guess, now with a message to run `hooks install`.
  - Unchanged: every other manifest mismatch is still refused, and nothing changes until the user runs `hooks install` or `hooks uninstall`.
- **Session-start recall also runs when a session is resumed or forked.** The `SessionStart` matcher of the opt-in recall hook is now `startup|resume|clear|compact|fork` (was `startup|clear|compact`), so Claude Code `--resume`, `--continue`, `/resume` and forked sessions, and resumed Codex sessions, get the same list as a fresh start. Codex has no `fork` source, so that part never matches there. An existing registration keeps its old matcher until `WORKTREE_KNOWLEDGE_SESSION_RECALL=1 ./install.sh` is run again; a plain `./install.sh` leaves it as it is.
- **Duplicate-refusal reasons quote titles as JSON.** A refused or warned `memory_save` names each matching note as `ID "title" (status)` with the title JSON-escaped. A title containing quotes, backslashes or a line break can no longer break the line structure of the `reason` (or the warning) the agent reads. Ordinary titles read exactly as before, and the structured `duplicates` list is unchanged.
- **`graphify-worktree doctor [PATH]` (addition):** a read-only report in JSON that always exits 0, also with mismatched pins. It covers the package and installed versus pinned versions; the vault roots (exist, pass through a symlink) and the Obsidian CLI; for each present harness, whether the `graphify` MCP server is registered and points at this installation, plus the recall and nudge hook entries (missing executable, outdated matcher); the session switches; and the repository's policy, settings and `hooks status`. Problems are listed under `findings`. It writes nothing and runs nothing but git. CLI only; the MCP tool surface is unchanged.
- **`memory_<unknown>` returns `unknown_tool`.** An MCP call to a `memory_` name that is not one of the seven memory tools now returns `unknown_tool`, like any other name the server does not offer, instead of `invalid_memory_request`. It is rejected before any consent check or argument validation. The tool listing is unchanged.
- **`WORKTREE_KNOWLEDGE_STATE_DIR` is removed; the nudge's state follows `XDG_STATE_HOME`.** The pre-tool nudge keeps its per-session counters in `$XDG_STATE_HOME/grovekeeper/nudge/`. With `XDG_STATE_HOME` unset that is `~/.local/state/grovekeeper/nudge/`, the unchanged default. An empty or relative `XDG_STATE_HOME` is ignored, as the XDG specification requires. `WORKTREE_KNOWLEDGE_STATE_DIR` is no longer read: if you set it, set `XDG_STATE_HOME` instead or drop it. Counters left in the old directory are harmless and can be deleted.
- **Large-graph Canvas paging is one level.** For graphs above 5,000 nodes, `graph.canvas` links up to 100 index pages of up to 100 community notes each, with the same file names as before. An export that would need more than 10,000 community notes now fails with exit 1 (`GraphError` naming the count) and writes no index pages, instead of building a second index level that was never exercised. The community and symbol notes from upstream's export are already written by then and stay in the vault. Graphs up to 10,000 communities export exactly as before.
- **Documentation corrected** (review §4): recall lists titles by the latest save, accept or verify event, not by creation; `memory lint` takes `--once`; uninstall leaves the nudge's counters in `~/.local/state/grovekeeper/` and the repository settings; `uninstall.sh` no longer claims current hook shims fail without the tool (only pre-Phase-2 shims do); README's layout no longer calls `cli.py` the only exit-code mapper; a duplicated phrase is gone.
- **CLI JSON keeps non-ASCII characters.** Every `graphify-worktree` command now prints its JSON through one emitter with `ensure_ascii=False`, as `memory` already did, so a path or title with non-ASCII characters appears as itself instead of `\uXXXX` escapes. `hooks` error and denial results are now indented like every other result. The JSON values are unchanged. As with `memory` output before, a terminal whose locale cannot encode such a character fails to print it.
- **Incremental rebuilds and general memory are repository settings.** They were environment variables, read per process, so the CLI and the MCP server could silently disagree. A build by a process without `WORKTREE_KNOWLEDGE_INCREMENTAL=1` deleted the seed, and general notes saved from the CLI were invisible through MCP.
  - **Where they live:** `harness.knowledgeIncremental` and `harness.generalMemory` in the common Git config, read without includes in the same `git config` call as `harness.knowledgeMode`. Every worktree, harness and process of a clone agrees.
  - **Setting them:** `graphify-worktree configure --incremental on|off` and `--general-memory on|off`. MODE becomes optional when one of these is given (`configure --incremental on PATH`), and setting them never changes the knowledge mode. A directory named like a mode is refused as ambiguous (`./graph` works).
  - **Reporting:** `policy` (and the `policy` object in denials) always includes `incremental` and `general_memory`. An invalid or conflicting value counts as off and is named in `invalid_settings`.
  - **General memory is now per repository:** general lessons are saved and searched only in repositories that turned it on. The refusal message names the `configure` command.
  - **Migration:** while a repository's key is unset, `WORKTREE_KNOWLEDGE_INCREMENTAL=1` / `WORKTREE_KNOWLEDGE_GENERAL_MEMORY=1` still count for one release. `policy` then lists the variable under `deprecated_environment`. Run the `configure` command in each repository that relied on a variable, then remove it.
- **Diagnostics (additions; nothing changes without `WORKTREE_KNOWLEDGE_DEBUG`):**
  - `WORKTREE_KNOWLEDGE_DEBUG=1` prints to stderr the traceback that `recall` and `nudge` swallow (they stay silent on stdout and exit 0), and the cause behind MCP `graph_unavailable` and `memory_operation_failed` results.
  - `graphify-worktree --version` and `graphify-worktree-mcp --version` print the package version and the installed versus pinned Graphify and MCP versions, and exit 0 even when they mismatch.
  - The MCP server writes one line to stderr at start: versions, vault roots, `HARNESS_KNOWLEDGE_MODE`, any deprecated setting variables in use, and whether debug is on.
  - An upstream MCP query that has not finished after 600 s returns `graph_unavailable` and releases the server's call lock. Before, a hung upstream handler kept that lock, and every later call waited forever. If the handler is still blocking upstream's event loop, later graph calls now time out the same way instead of hanging.

### Internal
- `policy._session` is the one place where an inherited `HARNESS_KNOWLEDGE_MODE=off` beats an in-process session mode; the copies of that rule in the memory service and in `learning` are gone.
- `memory.store.scan()` is the one loop over a memory directory's notes (filename order, unreadable notes yielded with their error). Search, the duplicate check, lint and session-start recall use it instead of four copies.
- `memory.service.handle` keeps consent, validation, scope and the directory lock; each write action is one function (`_save`, `_accept`, `_verify`, `_supersede`) dispatched from `WRITES`, and a test checks that every registered write action has one. The `memory/schema.py` docstring now says what adding an action involves.
- Tests share one `git()` helper and a `make_repo` factory in `tests/conftest.py`; the `repo` fixture takes its name, mode, files and commit from a `@pytest.mark.repo(...)` marker. Fourteen local `git()` copies and their near-identical `repo` fixtures are gone.
- `tests/test_upstream_contract.py` pins the upstream contract: every private function `upstream.py` calls, with the parameters the call sites pass, the stat-index state it resets, the MCP request-handler table, the `_learning_overlay` graph attribute, and, after one tiny real extract, the `.graphify_analysis.json` keys, `graph.json`/`manifest.json` shape, the report line `extract.py` rewrites and the Obsidian manifest that Canvas paging reads. INSTALL.md says to run it first after a pin bump.
- The installer's opt-in hooks are listed once, in `harness.HOOKS`. Each `HookSpec` names its install option, and install, uninstall and the installer's `--session-recall`/`--nudge` flags iterate that tuple, so adding a hook touches one place.
- CI runs `tests/e2e/install_uninstall.sh` on Ubuntu and macOS. It runs `install.sh` (with both opt-in hooks), a plain reinstall and `uninstall.sh` under a disposable HOME, `UV_TOOL_DIR` and `UV_TOOL_BIN_DIR`, with fake `~/.claude`, `~/.codex` and `~/.omp/agent` and a stand-in `claude` CLI. It checks that the tool, skill links, rules, MCP registrations and hooks appear, that the reinstall changes nothing, and that uninstall removes them all and keeps the ignore line.

### Fixed
- **Security review (2026-10-22):** extraction starts Python in isolated mode, so a checkout's `graphify.py`, `sitecustomize.py` or `PYTHONPATH` cannot replace the installed extractor. Incremental seeds reject symlinks and special files before any move or manifest rewrite. Individual work-memory notes, analysis/learning sidecars, native Obsidian manifest/config paths and Canvas temporary files cannot redirect reads or writes through pre-existing symlinks. Focused regressions cover these boundaries; this is not a filesystem sandbox against concurrent same-user modification.
- **Certificate trust:** require uv ≥0.13.4 and require and lock `certifi>=2026.10.19`, including for installations that do not consume `uv.lock`. Update the installer/runtime's own trust bundle separately; a dependency update does not change an already-running MCP process.
- **`install.sh` could install stale code.** uv reuses its cached wheel of a local project until `pyproject.toml` changes, so re-running the installer after a source-only change kept the previous code. It now passes `--reinstall-package grovekeeper`, which rebuilds the package on every install. Dependencies are still taken from the lock file and are not re-resolved.

### Added in Phase 3: opt-in general-scope lessons (needs sign-off)
- **`WORKTREE_KNOWLEDGE_GENERAL_MEMORY=1` enables lessons shared by every repository** (now a per-repository setting, `configure --general-memory`; see above), stored in `General/Memory/` of the memory vault. Unset or any other value: general notes are neither saved nor read, and memory behaves exactly as before.
- **Saving:** `memory_save` takes `scope` (`repository` by default, or `general`). A general note must be saved as `accepted` (explicit cross-repository approval). Its originating repository, worktree, branch and commit are still recorded, and the frontmatter gains `scope: "general"`. Repository notes and their files are byte-identical to before.
- **Reading:**
  - Search returns the current repository's notes first, then general lessons, within one `limit`; general results carry `scope: "general"`.
  - Get, verify and supersede find a general note by id from any repository.
  - A supersede replacement must be in the same scope.
  - The near-duplicate check compares within the same scope.
- **Isolation:** the expected scope is checked on every load. A general note found in a repository's folder, or a repository note copied into `General/Memory`, is rejected like any foreign note, and search names it in `warnings`.
- **Consent:** reading or writing general notes needs Obsidian consent in the current repository, like all memory. Session-start recall, `memory_lint` and the dashboard stay repository-only.
- **MCP tool surface:** `memory_save` gains only the optional `scope` property.

### Added in Phase 3: worktree graph diff (needs sign-off)
- **`graphify-worktree diff A B [--limit N] [--once]`** compares two worktrees' graphs of the same repository.
  - **Freshness:** each side is made fresh and read under its own `guarded_graph`, one after the other: consent, worktree lock, rebuild if needed, result withheld if that side changes during its read.
  - **Matching:** nodes by id (checkout-independent), edges by (source, target, relation).
  - **Reports:** counts of added, removed, moved (source file or location changed) and unchanged nodes, and of added and removed edges. Each category gets up to N examples (default 20; `truncated` says when more exist), plus both sides' worktree, branch, HEAD, generation and scope.
  - **Warnings:** it warns when the two scopes differ.
- **Refusals:** the same worktree twice and two different repositories exit 1. A negative `--limit` is a usage error (exit 2). Without graph consent it exits 5, before any graph is built.
- It is read-only apart from the rebuilds any graph query may do. CLI only, so the MCP tool surface is unchanged.

### Added in Phase 3: `export --wiki` (needs sign-off)
- **`graphify-worktree export PATH --wiki`** also writes upstream Graphify's wiki (`graphify.wiki.to_wiki`, through `upstream.py`) to `_graphify-worktree/wiki/` in the worktree's generated vault.
  - It produces `index.md` plus one article per community and per hub (god) node, with relative Markdown links that resolve inside that folder.
  - It has the same gates as `export`: Obsidian consent and a fresh graph. A stale or missing graph exports nothing, wiki included.
  - It never writes the authored vault.
  - The result adds `wiki_path` and `wiki_articles`.
- **Upstream owns `wiki/` outright** and deletes pages it didn't produce, so the wiki gets its own directory. A symlinked `wiki/` is refused by every export.
- **Without `--wiki`**, export is unchanged except that it removes the `.md` pages of a wiki left by an earlier `--wiki` export (and the folder if nothing else is in it), so a stale wiki never sits beside a fresh export. This only affects vaults where `--wiki` was used.

### Added in Phase 3: memory dashboard (needs sign-off)
- **`graphify-worktree dashboard PATH [--once]`** writes `Projects/<repository>/Memory.base` in the authored memory vault, beside that repository's `Memory/` folder. Bases only query notes in their own vault.
  - It is scoped with `file.inFolder("Projects/<repository>/Memory")` and has five table views: Current (grouped by status), By kind, Proposals by branch, Needs review (a `review` formula over `verify_by`/`stale_after`), and History (superseded).
  - It needs Obsidian consent; `--once` works and session off wins.
  - It never creates the Memory folder or any note, and writes symlink-safely through directory descriptors.
  - A re-run reports `unchanged`. A copy that differs (for example after editing views in Obsidian) is never overwritten: the command exits 1 and keeps it. Delete the file to get the current template.
- CLI only and explicit. It isn't an MCP tool, so the MCP tool surface is unchanged.
- The generated YAML was validated with PyYAML, outside the project's dependencies: four top-level keys, every referenced formula defined. It was not opened in the Obsidian app.

### Changed in Phase 3: near-duplicate check on memory save (needs sign-off)
- **`memory_save` refuses a near-duplicate title** unless the request has `duplicate_ok: true` (new optional boolean, default false). The check runs under the save's exclusive memory lock, against every readable, non-superseded note of the repository, including proposals on other branches.
  - **Titles are compared word by word,** with the search scorer's tokenization. They match when the words are identical, or when at least two words are shared, the shared words are at least half of all words and at least three quarters of the shorter title. So "Retry ceiling is three" matches "Retry ceiling is 3", but "Use three retries" doesn't match "Use three workers", and "Retry policy" doesn't match "Retry policy for webhooks differs".
  - **A refusal writes nothing.** MCP returns `invalid_memory_request` with a new `duplicates` list (id, title, status, applicable, applicability, path). The CLI exits 1 and names them on stderr.
  - **With `duplicate_ok: true`** the note is saved and `warnings` names the matches.
  - Unreadable notes never block a save.
- **Behaviour change:** a save that used to succeed now fails when a current note has a nearly identical title. That includes the replacement in a save-then-supersede flow, which passes `duplicate_ok: true` for the note it replaces (as the memory smoke now does).
- **`memory_lint`** also reports each pair of current notes with nearly the same title (`near_duplicate`, with `duplicate_of`).
- **MCP tool surface:** `memory_save` gains only the optional `duplicate_ok` property.

### Added in Phase 3: memory review dates, verify and lint (needs sign-off)
- **Review dates.** `memory_save` takes optional `verify_by` and `stale_after` UTC dates (`YYYY-MM-DD`; not in the past; `stale_after` not before `verify_by`). They are stored as optional frontmatter properties of schema version 1 and are only written when set.
  - Search and get add `freshness` (`verify_by`, `stale_after`, `state`: `current`, `verify_due` or `stale`) only for notes that have a date, so results and files for existing notes are byte-identical.
  - Search still returns due and stale notes, flagged; ranking and applicability are unchanged.
  - An older grovekeeper reading a note that has these properties skips it with a warning, like any note it cannot read.
- **`memory_verify`** (CLI `memory verify PATH --input-file FILE`) is confirmation-gated, like the other writes. It records that the user re-verified a current note, sets exactly the given review dates (omitted ones are cleared) and appends a `verify` audit event. Content and provenance are never changed, and superseded notes cannot be verified.
- **`memory_lint`** (CLI `memory lint PATH`) is read-only, changes nothing and creates nothing. It reports:
  - unreadable notes;
  - `verify_due` and `stale` notes;
  - superseded notes whose replacement is missing, unreadable or not accepted;
  - proposals whose branch no longer exists.

  It needs Obsidian consent like every memory action, and exits 0 with the findings in JSON.
- **MCP tool surface:** `memory_verify` and `memory_lint` are added after `memory_supersede`, and `memory_save` gains only the two optional date properties. Every other tool entry is byte-identical.

### Added in Phase 3: opt-in incremental rebuilds (needs sign-off)
- **`WORKTREE_KNOWLEDGE_INCREMENTAL=1` makes rebuilds incremental** (now a repository setting, `configure --incremental`; see above). It must be set for the CLI and in the environment the harness starts the MCP server with. Unset or any other value: rebuilds are the same full extractions as before, with no seed and no new provenance field.
- **How it works:**
  - Each build keeps upstream's raw output (`manifest.json`, AST cache, `graph.json` before citations are rebased) as a seed in `graphify-out/.graphify-worktree-seed/<token>/`, named in provenance `build.seed`.
  - The next rebuild moves that seed into the staged workspace and runs `graphify extract --code-only` without `--force`.
  - Upstream trusts an unchanged mtime (`detect.detect_incremental`), so before the run every file whose content hash differs between the seed's generation and now is dropped from the seed manifest. A test shows a same-mtime, same-size edit would otherwise be published as fresh with the old symbols.
- **Unchanged:** the content-fingerprint snapshot before and after extraction, consent checks and the staged owned-artifact publish.
- **Full extract on any doubt**, with the reason recorded in provenance `build.reason`:
  - the seed is missing or incomplete, or comes from another worktree;
  - the Graphify version, scope or nested-checkout exclusions changed;
  - the incremental run or its report failed;
  - nine incremental builds have run in a row.
- **Turning it off** removes the seed on the next rebuild. Seeds are about the size of upstream's AST cache (32 MB for 583 Python files).
- **Why not upstream `update`, as the review proposed:** in 0.9.93 it has no `--out`, `--exclude` or `--code-only` (`cli.py:2781-2800`). It ingests every Markdown file, including `graphify-out/memory/*.md` (+926 nodes on a 97-file test repo). It also doesn't write `.graphify_analysis.json`, which report and export need. Seeded `extract` keeps the graph code-only.
- **Measured** on a disposable copy of `networkx` (583 files, about 11,400 nodes), whole `graphify-worktree refresh` including both content snapshots:

  | Change | Incremental | Full |
  |---|---|---|
  | one file | 8.45 s | 10.28 s |
  | ten files | 8.95 s | 10.59 s |
  | branch switch (25 files) | 8.89 s | 10.46 s |

  The extract step alone takes 4.65 s instead of 7.87 s; snapshots, clustering and the report are unchanged.
- **Known limitation:** an incremental merge can give an unresolved external reference (for example `typing.Mapping` as a base class) in a re-extracted file a global node id (`mapping`) where a full build gives a file-scoped one, and its edge follows. Measured: identical graphs for one changed file; 2 of about 11,400 nodes and 2 edges for 10 and 25 changed files. No other node attribute differs. The periodic full extract bounds this.

### Added in Phase 3: consent-aware pre-tool nudge (needs sign-off)
- **`graphify-worktree nudge`** reads a Claude Code or Codex `PreToolUse` payload on stdin. It is modelled on upstream `graphify hook-guard` and is advisory only.
  - **When it speaks:** before a search (Grep, Glob, or a Bash command that actually runs grep/rg/find/fd/ag/...; upstream's own parser through `upstream.py`) or a Read of a source file that code-only extraction indexes (upstream's code extensions, not its docs list), it may add `additionalContext` suggesting the managed graph tools with the worktree's `project_path`.
  - **Softer when stale:** the wording is softer when no graph is built or it looks out of date (HEAD or branch moved, Git event marker, or the read file is newer than the build). These checks are cheap: no lock, no content scan.
  - **Never strict:** it never returns a permission decision, never says "mandatory", and always exits 0 (exempt from the version-pin refusal, like `recall`).
- **Consent:** silent unless the effective mode is `graph` or `obsidian`: unconfigured, off, invalid, non-repository and `HARNESS_KNOWLEDGE_MODE=off` are silent. It observes `mcp__graphify__knowledge_session` calls, so an MCP session opt-out silences it until `mode: default`.
- **Budget, as upstream:** at most 5 per agent per session (session id plus `agent_id`, so subagents count separately), and silent for 1800 s after that agent called a managed graph tool. Without a session id it is silent.
- **Fail-open:** malformed payloads, a busy or unwritable state file, or any error mean silence.
- **Where its state lives:** `~/.local/state/grovekeeper/nudge/`, set by the new `WORKTREE_KNOWLEDGE_STATE_DIR` (replaced by `XDG_STATE_HOME` after the 2026-10-22 review), cleaned after 24 h. Unlike upstream it never writes into the repository and never creates `graphify-out`.
- **Opt-in registration:** `WORKTREE_KNOWLEDGE_NUDGE=1 ./install.sh` (or `--nudge on`) adds a `PreToolUse` hook (matcher `^(Grep|Glob|Read|Bash|mcp__graphify__.*)$`, timeout 5 s) to `~/.claude/settings.json` and `~/.codex/hooks.json`. `=0` removes it, and unset leaves it unchanged. `uninstall.sh` removes it. Not registered for OMP, which has no shell-command hooks.
- **Cost:** measured with process start, about 50 ms per non-search call and about 90 ms per nudge-eligible call.
- Internal: the installer's hook helpers are now one generic `HookSpec`-based pair (`upsert_hook`/`remove_hook`) shared by the recall and nudge hooks. Recall registration is unchanged.

### Added in Phase 3: upstream work memory (needs sign-off)
- **`learning_save_result` and `learning_reflect` MCP tools; `graphify-worktree learning save-result|reflect PATH --input-file FILE [--once]`.** They route upstream `graphify save-result` and `reflect --if-stale` (called in-process through `upstream.py`) behind the graph tools' gates: graph consent or `allow_once`/`--once`, session off wins, worktree lock, fresh graph ensured first. Both are writes and require `confirmed: true` plus a `confirmation`. Saving a result also refreshes the lessons. Reflect skips when `LESSONS.md` is newer than the saved results and the graph and the overlay exists.
- Work memory is per worktree: `graphify-out/memory/`, `graphify-out/reflections/LESSONS.md`, `graphify-out/.graphify_learning.json`. Writes refuse symlinked paths. A test verifies that publishing a rebuilt graph leaves all three byte- and mtime-identical.
- Managed `query_graph` shows the overlay as `learning=<status>[:stale]`. Two changes make that reliable:
  - **After reflecting, graph.json's mtime is advanced** (content unchanged, so freshness is unaffected). Upstream servers cache a graph by mtime and size and read the overlay only on reload. Without this, a running server, or one in another process after a CLI write, never shows new lessons.
  - **`upstream.py` carries the overlay through upstream's context filter.** In 0.9.93 `serve._filter_graph_by_context` (`serve.py:994-1008`) rebuilds the graph without its attributes, so any question implying a filter ("who calls X", "imports") lost every `learning=` tag. Only that one attribute is copied; upstream behaviour is otherwise unchanged.
- New MCP error code `invalid_learning_request`. Consent failures stay `knowledge_policy_denied`, and build or freshness failures stay `graph_unavailable`. CLI exit codes follow the existing table: 0, 1 for invalid input or failure, 5 for denied.
- **MCP tool surface:** `tests/fixtures/mcp_tools.json` gains exactly these two tools, appended. The existing 16 entries are byte-identical.

### Added in Phase 3: session-start recall (needs sign-off)
- **`graphify-worktree recall [PATH]`** prints a list of accepted memory titles and IDs, most recently changed first (by the note's latest save, accept or verify), for a session-start hook. It is capped at 1,000 characters (titles at 100) and framed as untrusted evidence that must be fetched with `memory_get` and verified. It runs the cheap policy check first and prints nothing unless the effective mode is `obsidian`: unconfigured, off, graph-only, invalid preferences, outside a repository and `HARNESS_KNOWLEDGE_MODE=off` are all silent. It also stays silent when nothing is accepted, when a writer holds the memory lock (it does not wait), or when listing takes over two seconds. It reads notes only and never creates directories. Proposed and superseded notes and malformed notes are left out.
- **Opt-in hook registration.** `WORKTREE_KNOWLEDGE_SESSION_RECALL=1 ./install.sh` (or `python -m graphify_worktree.harness install --session-recall on`) adds a `SessionStart` hook (matcher `startup|clear|compact`, extended to `resume` and `fork` after the 2026-10-22 review; timeout 5 s) to `~/.claude/settings.json` and `~/.codex/hooks.json`. `=0` / `off` removes it. Without the variable an install leaves any existing hook unchanged. Codex runs it only after the user trusts it with `/hooks`. OMP is not registered: it has no shell-command hooks, only TypeScript extensions.
- `./uninstall.sh` also removes the hook entries that run this installation's `graphify-worktree recall`.

### Changed in Phase 3 (needs sign-off)
- **`recall` is exempt from the version-pin startup refusal.** It uses no Graphify or MCP API, and a hook must never fail a session start, so with mismatched pins it still runs and exits 0. Every other command still exits 1 on a mismatch. `recall` exits 0 in every case, including unexpected errors.
- Unchanged: consent semantics, every other exit code, the MCP tool surface (`tests/fixtures/mcp_tools.json`), and existing registrations unless the variable is set.

### Added
- Project and package name **grovekeeper** (uv tool `grovekeeper`, backups under `~/.local/share/grovekeeper/`). The skill (`worktree-knowledge`), the commands (`graphify-worktree`, `graphify-worktree-mcp`), the MCP server id (`graphify`), the environment variables (`WORKTREE_KNOWLEDGE_*`) and the rules markers are unchanged. `install.sh` removes a uv tool installed under the earlier name `worktree-knowledge` before installing. Git hooks installed while the tool had that name fall back to running only the original hook until `hooks install` is re-run.
- GitHub Actions CI: unit and integration tests on Ubuntu and macOS with Python 3.11 and 3.12.
- Python package (`src/graphify_worktree`) with console scripts `graphify-worktree` and `graphify-worktree-mcp`. It requires Python ≥ 3.11 and pins `graphifyy[mcp,sql]==0.9.93` and `mcp==2.3.0` exactly.
- `upstream.py` is the only module that imports Graphify or the MCP SDK. Both entry points check the pinned versions at startup.
- `settings.py`: vault roots, the Obsidian CLI path and the skill directory can be overridden through `WORKTREE_KNOWLEDGE_*` environment variables, with defaults unchanged.
- `install.sh` / `uninstall.sh` and `python -m graphify_worktree.harness`: uv tool install from the lock file, skill links, MCP registration for Claude Code, Codex and OMP, global rules rendered from one template, and the global `graphify-out/` ignore line. All are idempotent and back up anything they replace.
- README, INSTALL, LICENSE (MIT), this changelog.
- Tests: pytest unit tests (errors, gitutil, policy, freshness classification, frontmatter, memory registry and service, hooks, MCP serializer, installer) and integration tests. The integration tests run the three smokes under a disposable HOME, pin the served MCP tool surface to a fixture, and cover `--scope`, `ensure --once`, `export --open`, `memory --limit` and `hooks status`.
- Package layout from the review: `errors`, `gitutil` (one `RepoIdentity`), `artifacts`, `freshness`, `extract`, `publish`, `guard`, `obsidian_export`, `memory/{schema,store,service}`. One memory action registry drives validation, CLI flags and MCP schemas. `guarded_graph` is built around a `Generation` value and checks consent at five named boundaries; it no longer re-inspects after a rebuild. Upstream MCP handlers run on one persistent event-loop thread instead of a nested `asyncio.run` per call.

### Changed (needs sign-off)
- **New startup refusal:** both executables exit 1 with a message when the installed `graphifyy` or `mcp` version differs from the pins. Before, a different version ran and could fail or misbehave inside private APIs. Consent, freshness and memory semantics are unchanged.
- **Global rules files gain marker comments:** the "Worktree knowledge" sections in `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md` and `~/.omp/agent/RULES.md` are wrapped in `<!-- worktree-knowledge:start/end -->` so the installer can update them in place. The text inside is byte-identical to the previous hand-maintained sections.

### Changed in the Phase 2 restructure (needs sign-off)
Requested in the Phase 2 brief:
- **Hook shims only where needed.** `hooks install` shims the four event hooks (`post-checkout`, `post-commit`, `post-merge`, `post-rewrite`) plus each hook the original hooks directory already contains, instead of all 28 Git hooks. A hook added to the original directory later is not forwarded until `hooks install` is re-run, which adds the missing shims; `hooks status` lists such hooks under a new `unforwarded` key. Installations made by earlier versions are still recognised, kept and removable unchanged.
- **Shims fall back to the original hook.** When the tool's Python or `hooks.py` is gone, a shim runs only the original hook (or exits 0 if there is none). Before, it failed, and a failing `pre-commit` shim blocked commits.
- **Memory search tolerates a malformed note.** It skips the unreadable note and lists it in `warnings`, instead of failing the whole search with `invalid_memory_request`/exit 1. `memory get` of that note still fails.
- **Event marking takes the worktree lock.** `mark_event` waits up to five seconds for the lock and otherwise skips the hint. Skipping is safe because every query re-checks source content.
- **MCP cancellation.** A cancelled request returns immediately. Its worker stops at the next guard boundary (before publishing a rebuild or before running the upstream query) and releases the locks when it stops. Before, the worker ran the whole query and the lock was held until then.

Side effects of the restructure:
- **Generated vault folder name** is the repository name shared with the memory namespace (path-safe: characters outside letters, digits, `_`, `.` and `-` become `-`). It differs from before only for repository directories with other characters (for example spaces) and for `--separate-git-dir` checkouts, which now use the Git directory's name. An existing vault at the old path is left alone and the next export creates the new one. Memory namespaces are unchanged.
- **MCP memory tools:** an unexpected internal failure now returns `memory_operation_failed`. Before, anything other than OSError/RuntimeError escaped and was reported as `graph_unavailable`.
- **CLI:** programming errors (`KeyError`, `TypeError`, unexpected `ValueError`) now end with a traceback instead of a one-line message. The exit code stays 1. Expected failures and their exit codes are unchanged.
- **Wording of reasons only:** memory enum errors read "kind must be one of: decision, fact, lesson". A stale source change reports `changed: fingerprint` instead of `changed: manifest, fingerprint`. Missing or invalid provenance reports "missing or unsupported provenance schema" or "provenance field X is missing or invalid".

### Changed
- Graphify extraction runs as `python -m graphify` from the package's own environment, with the same pinned version, instead of `~/.local/bin/graphify`.
- New `hooks install` shims reference the installed package's `hooks.py` and run it with `python -P`, so the package directory is never put first on `sys.path`. The hook manifest is schema 2: it records which hooks are shimmed.
- The integration smokes moved to `tests/smoke/`. They run against the executables next to their Python (or `GRAPHIFY_WORKTREE_BIN`) and write vaults to a disposable directory instead of `~/Obsidian`.
- SKILL.md now lists all ten proxied upstream tools and discloses that the PR tools may run `gh` and use the network. It documents every CLI exit code and MCP error code, the `--once`/`allow_once` limits (overrides a saved `off`, never session off), `memory search --limit/--include-history`, per-clone memory identity, the global ignore as an install prerequisite, and the new install and verification steps.

### Removed
- User-specific shebangs, `sys.path` home-directory inserts and the sibling-file module loader.
- Shipped artifacts: screenshots of a private project's graph, `installation-result.json`, smoke result files, `__pycache__` and empty `assets/`/`references/` directories.

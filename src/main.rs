use clap::{Parser, Subcommand, ValueEnum};
use grovekeeper::policy::{self, Denied, Mode, SessionMode};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "grovekeeper", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the effective configuration with the source of each value.
    Config,
    /// Print the consent policy for a repository.
    Policy {
        path: Option<PathBuf>,
        /// Treat this one operation as permitted.
        #[arg(long)]
        once: bool,
    },
    /// Set the repository mode (off, graph or memory).
    Enable {
        mode: ModeArg,
        path: Option<PathBuf>,
        /// Install Git hook shims that chain to the repository's own hooks.
        #[arg(long)]
        hooks: bool,
        /// Skip the metrics backfill.
        #[arg(long)]
        no_backfill: bool,
    },
    /// Git hook shims.
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Run by the Git hook shims.
    #[command(hide = true)]
    HookDispatch {
        state: PathBuf,
        hook: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Developer diagnostics.
    #[command(hide = true)]
    Debug {
        #[command(subcommand)]
        action: DebugAction,
    },
    /// Report whether the worktree's graph is fresh, stale or missing (exit 0, 3, 4).
    Status {
        path: Option<PathBuf>,
        /// Treat this one operation as permitted.
        #[arg(long)]
        once: bool,
    },
    /// Bring the worktree's graph up to date (exit 0 fresh, 3 stale, 4 missing).
    Ensure {
        path: Option<PathBuf>,
        /// Treat this one operation as permitted.
        #[arg(long)]
        once: bool,
    },
    /// Graph tools: search the graph by words (args: question, limit).
    #[command(name = "query_graph")]
    QueryGraph(ToolArgs),
    /// Graph tools: one node and its edges (args: id_or_name).
    #[command(name = "get_node")]
    GetNode(ToolArgs),
    /// Graph tools: nodes around a node (args: id, direction, edge_kinds, depth, limit).
    #[command(name = "get_neighbors")]
    GetNeighbors(ToolArgs),
    /// Graph tools: members of a community (args: id_or_node).
    #[command(name = "get_community")]
    GetCommunity(ToolArgs),
    /// Graph tools: the most connected nodes (args: limit).
    #[command(name = "god_nodes")]
    GodNodes(ToolArgs),
    /// Graph tools: counts and build information.
    #[command(name = "graph_stats")]
    GraphStats(ToolArgs),
    /// Graph tools: shortest undirected path (args: from, to, max_depth).
    #[command(name = "shortest_path")]
    ShortestPath(ToolArgs),
    /// Graph tools: import cycles between files.
    #[command(name = "import_cycles")]
    ImportCycles(ToolArgs),
    /// Graph tools: what a change affects (args: paths, since, depth).
    Affected(ToolArgs),
    /// Graph tools: source lines of a node (args: id, context).
    #[command(name = "get_section")]
    GetSection(ToolArgs),
    /// Graph tools: compare with another worktree of the clone (args: other_path, limit).
    Diff(ToolArgs),
    /// Memory vault tools (args as --json): search {query, limit, include_history},
    /// get {id, include_audit}, save, accept, supersede, verify (writes need
    /// confirmed and confirmation), lint.
    Memory {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(grovekeeper::memory::ACTIONS))]
        action: String,
        path: Option<PathBuf>,
        /// Treat this one operation as permitted.
        #[arg(long)]
        once: bool,
        /// Action arguments as a JSON object.
        #[arg(long)]
        json: Option<String>,
    },
    /// Write the Obsidian Bases dashboard of this repository's memory notes;
    /// never overwrites a changed copy.
    Dashboard {
        path: Option<PathBuf>,
        /// Treat this one operation as permitted.
        #[arg(long)]
        once: bool,
    },
    /// Session metrics recorded for enabled repositories.
    Metrics {
        #[command(subcommand)]
        action: MetricsAction,
    },
    /// Allow or forbid memory notes that are not about this repository.
    GeneralMemory {
        setting: Switch,
        path: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct ToolArgs {
    path: PathBuf,
    /// Treat this one operation as permitted.
    #[arg(long)]
    once: bool,
    /// Tool arguments as a JSON object.
    #[arg(long)]
    json: Option<String>,
}

#[derive(Subcommand)]
enum DebugAction {
    /// Print the extracted facts of one source file as JSON.
    Facts { file: PathBuf },
    /// Print one node of the stored graph with its edges.
    Node { path: PathBuf, id: String },
    /// Print the stored analysis (communities, hub nodes, import cycles) as JSON.
    Analysis { path: Option<PathBuf> },
}

#[derive(Subcommand)]
enum MetricsAction {
    /// Read new and changed session files and record what enabled repositories allow.
    Collect {
        /// Only these session files (with the other files of their sessions).
        #[arg(long = "path", value_name = "FILE")]
        paths: Vec<PathBuf>,
    },
    /// Record an event for a branch or session of an enabled repository.
    Record {
        /// task_category or review_findings.
        #[arg(long)]
        kind: String,
        #[arg(long)]
        path: PathBuf,
        /// Defaults to the checked-out branch when no session is given.
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        session: Option<String>,
        /// The event's fields as a JSON object.
        #[arg(long)]
        json: String,
    },
    /// One Markdown row per recorded session of a branch.
    Evidence {
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        branch: String,
    },
    /// Recorded sessions with totals and medians per harness.
    Summary {
        /// Only this repository.
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Only this harness.
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(grovekeeper::harness::NAMES))]
        harness: Option<String>,
        /// Only sessions started on or after this date (YYYY-MM-DD, UTC).
        #[arg(long)]
        since: Option<String>,
    },
    /// Delete recorded metrics: of one repository, or all.
    Forget {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum HooksAction {
    /// Show whether the shims are installed and working.
    Status { path: Option<PathBuf> },
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Off,
    Graph,
    Memory,
}

#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}

/// The exit code on success.
fn run(cli: Cli, started: std::time::Instant) -> anyhow::Result<u8> {
    match cli.command {
        Command::Config => {
            let config = grovekeeper::config::load()?;
            println!("{}", serde_json::to_string_pretty(&config)?);
        }
        Command::Policy { path, once } => {
            let policy = grovekeeper::policy::get(&path_or_cwd(path), SessionMode::Default, once)?;
            println!("{}", serde_json::to_string_pretty(&policy)?);
        }
        Command::Enable {
            mode,
            path,
            hooks,
            no_backfill,
        } => {
            let mode = match mode {
                ModeArg::Off => Mode::Off,
                ModeArg::Graph => Mode::Graph,
                ModeArg::Memory => Mode::Memory,
            };
            let report = grovekeeper::enable::set(&path_or_cwd(path), mode, hooks, !no_backfill)?;
            println!("{}", report.message);
        }
        Command::Hooks {
            action: HooksAction::Status { path },
        } => {
            let root = grovekeeper::git::root(&path_or_cwd(path))?;
            let status = grovekeeper::hooks::status(&root)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            if status.conflict.is_some() {
                std::process::exit(1);
            }
        }
        Command::HookDispatch { state, hook, args } => {
            std::process::exit(grovekeeper::hooks::dispatch(&state, &hook, &args, started));
        }
        Command::Debug {
            action: DebugAction::Facts { file },
        } => {
            let name = file.to_string_lossy();
            let lang = grovekeeper::graph::lang::from_path(&name)
                .ok_or_else(|| anyhow::anyhow!("unsupported file type"))?;
            let facts = grovekeeper::graph::lang::extract(lang, &std::fs::read(&file)?);
            println!("{}", serde_json::to_string_pretty(&facts)?);
        }
        Command::Debug {
            action: DebugAction::Node { path, id },
        } => {
            let policy = policy::require_graph(&path, SessionMode::Default, false)?;
            grovekeeper::graph::store::check_untracked(&policy.worktree_root)?;
            let stored = grovekeeper::graph::store::load(&policy.worktree_root)
                .ok_or_else(|| anyhow::anyhow!("no graph; run grovekeeper ensure"))?;
            let graph = &stored.graph;
            let node = graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .ok_or_else(|| anyhow::anyhow!("no node {id}"))?;
            let edges = |pick: &dyn Fn(&grovekeeper::graph::Edge) -> Option<&String>| {
                graph
                    .edges
                    .iter()
                    .filter_map(|e| pick(e).map(|other| serde_json::json!([e.kind, other])))
                    .collect::<Vec<_>>()
            };
            let out = edges(&|e| (e.from == id).then_some(&e.to));
            let incoming = edges(&|e| (e.to == id).then_some(&e.from));
            let report = serde_json::json!({ "node": node, "out": out, "in": incoming });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::Debug {
            action: DebugAction::Analysis { path },
        } => {
            let policy = policy::require_graph(&path_or_cwd(path), SessionMode::Default, false)?;
            grovekeeper::graph::store::check_untracked(&policy.worktree_root)?;
            let stored = grovekeeper::graph::store::load(&policy.worktree_root)
                .ok_or_else(|| anyhow::anyhow!("no graph; run grovekeeper ensure"))?;
            println!("{}", serde_json::to_string_pretty(&stored.analysis)?);
        }
        Command::Status { path, once } => {
            let policy = policy::require_graph(&path_or_cwd(path), SessionMode::Default, once)?;
            let status = grovekeeper::graph::status(&policy.worktree_root)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            return Ok(status.state.exit_code());
        }
        Command::Ensure { path, once } => {
            let policy = policy::require_graph(&path_or_cwd(path), SessionMode::Default, once)?;
            let report = grovekeeper::graph::ensure(&policy.worktree_root, None)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(report.state.exit_code());
        }
        Command::QueryGraph(a) => tool("query_graph", a)?,
        Command::GetNode(a) => tool("get_node", a)?,
        Command::GetNeighbors(a) => tool("get_neighbors", a)?,
        Command::GetCommunity(a) => tool("get_community", a)?,
        Command::GodNodes(a) => tool("god_nodes", a)?,
        Command::GraphStats(a) => tool("graph_stats", a)?,
        Command::ShortestPath(a) => tool("shortest_path", a)?,
        Command::ImportCycles(a) => tool("import_cycles", a)?,
        Command::Affected(a) => tool("affected", a)?,
        Command::GetSection(a) => tool("get_section", a)?,
        Command::Diff(a) => tool("diff", a)?,
        Command::Memory {
            action,
            path,
            once,
            json,
        } => {
            let args = match json {
                Some(text) => serde_json::from_str(&text).map_err(|e| {
                    anyhow::Error::from(grovekeeper::memory::RequestError {
                        reason: format!("input is not valid JSON: {e}"),
                        duplicates: Vec::new(),
                    })
                })?,
                None => serde_json::Value::Null,
            };
            let result = grovekeeper::memory::handle(
                &action,
                &path_or_cwd(path),
                args,
                SessionMode::Default,
                once,
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Command::Dashboard { path, once } => {
            let result = grovekeeper::memory::dashboard::write(
                &path_or_cwd(path),
                SessionMode::Default,
                once,
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Command::Metrics { action } => metrics(action)?,
        Command::GeneralMemory { setting, path } => {
            grovekeeper::enable::general_memory(&path_or_cwd(path), matches!(setting, Switch::On))?;
        }
    }
    Ok(0)
}

fn metrics(action: MetricsAction) -> anyhow::Result<()> {
    use grovekeeper::metrics;
    let mut store = metrics::store::Store::open()?;
    let value = match action {
        MetricsAction::Collect { paths } => {
            let opts = metrics::CollectOpts {
                paths: (!paths.is_empty()).then_some(paths),
                ..metrics::CollectOpts::default()
            };
            let full = opts.paths.is_none();
            let report = metrics::collect(&mut store, opts)?;
            metrics::warn_unreadable_markers(&report);
            let mut value = serde_json::to_value(report)?;
            if full {
                // Only a full collect (never a hook) runs Git and `gh` and writes reports.
                value["work_items"] = metrics::workitems::refresh_all(&mut store)?.into();
                value["reports"] = metrics::report::weekly(&store)?
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .into();
            }
            value
        }
        MetricsAction::Record {
            kind,
            path,
            branch,
            session,
            json,
        } => {
            let payload: serde_json::Value = serde_json::from_str(&json)
                .map_err(|e| anyhow::anyhow!("--json is not valid JSON: {e}"))?;
            let policy = policy::require_graph(&path, SessionMode::Default, false)?;
            let repo = grovekeeper::memory::Repo::of(&policy.worktree_root)?;
            let branch =
                match (&branch, &session) {
                    (Some(branch), _) => Some(branch.clone()),
                    (None, Some(_)) => None,
                    (None, None) => Some(repo.branch.clone().ok_or_else(|| {
                        anyhow::anyhow!("detached HEAD: give --branch or --session")
                    })?),
                };
            for (name, value) in [("branch", &branch), ("session", &session)] {
                if let Some(value) = value
                    && (value.is_empty()
                        || value.len() > 255
                        || value.chars().any(char::is_control))
                {
                    anyhow::bail!("--{name} must be 1 to 255 printable characters");
                }
            }
            store.record_event(
                &kind,
                &repo.common_git_dir,
                branch.as_deref(),
                session.as_deref(),
                &payload,
            )?;
            serde_json::json!({ "recorded": kind, "branch": branch, "session": session })
        }
        MetricsAction::Evidence { path, branch } => {
            let root = grovekeeper::git::root(&path)?;
            let key = grovekeeper::git::common_dir(&root)?
                .to_string_lossy()
                .into_owned();
            metrics::workitems::refresh(&mut store, &key, grovekeeper::config::load()?.metrics_gh)?;
            print!("{}", metrics::workitems::evidence(&store, &key, &branch)?);
            return Ok(());
        }
        MetricsAction::Summary {
            repo,
            harness,
            since,
        } => {
            let filter = metrics::SummaryFilter {
                repo,
                harness,
                since: since.as_deref().map(metrics::parse_date).transpose()?,
            };
            metrics::summary(&store, &filter)?
        }
        MetricsAction::Forget { repo } => {
            let deleted = metrics::forget(&mut store, repo.as_deref())?;
            serde_json::json!({
                "sessions_deleted": deleted,
                "note": "sessions in a repository that is still enabled are imported again when \
                         their files change; run `grovekeeper enable off` first to stop recording",
            })
        }
    };
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

/// Run a graph tool and print its answer.
fn tool(name: &str, args: ToolArgs) -> anyhow::Result<()> {
    let value = match args.json {
        Some(text) => serde_json::from_str(&text).map_err(|e| {
            anyhow::Error::from(grovekeeper::graph::query::Failure {
                kind: "bad_args",
                reason: format!("--json is not valid JSON: {e}"),
            })
        })?,
        None => serde_json::Value::Null,
    };
    let session = SessionMode::Default;
    let answer = grovekeeper::graph::query::run(name, &args.path, value, session, args.once)?;
    println!("{}", serde_json::to_string_pretty(&answer)?);
    Ok(())
}

fn path_or_cwd(path: Option<PathBuf>) -> PathBuf {
    path.unwrap_or_else(|| Path::new(".").to_path_buf())
}

fn main() -> ExitCode {
    let started = std::time::Instant::now();
    match run(Cli::parse(), started) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let denied = error.downcast_ref::<Denied>().is_some();
            let memory = error.downcast_ref::<grovekeeper::memory::RequestError>();
            let kind = match error.downcast_ref::<grovekeeper::graph::query::Failure>() {
                Some(failure) => failure.kind,
                None if denied => "denied",
                None if memory.is_some() => "invalid_memory_request",
                None => "error",
            };
            let mut report = serde_json::json!({ "error": kind, "reason": format!("{error:#}") });
            if let Some(memory) = memory.filter(|m| !m.duplicates.is_empty()) {
                report["duplicates"] = memory.duplicates.clone().into();
            }
            eprintln!("{report}");
            if denied {
                ExitCode::from(5)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

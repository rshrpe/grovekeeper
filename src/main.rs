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
    /// Allow or forbid memory notes that are not about this repository.
    GeneralMemory {
        setting: Switch,
        path: Option<PathBuf>,
    },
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
fn run(cli: Cli) -> anyhow::Result<u8> {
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
            std::process::exit(grovekeeper::hooks::dispatch(&state, &hook, &args));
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
        Command::GeneralMemory { setting, path } => {
            grovekeeper::enable::general_memory(&path_or_cwd(path), matches!(setting, Switch::On))?;
        }
    }
    Ok(0)
}

fn path_or_cwd(path: Option<PathBuf>) -> PathBuf {
    path.unwrap_or_else(|| Path::new(".").to_path_buf())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let denied = error.downcast_ref::<Denied>().is_some();
            let kind = if denied { "denied" } else { "error" };
            let report = serde_json::json!({ "error": kind, "reason": format!("{error:#}") });
            eprintln!("{report}");
            if denied {
                ExitCode::from(5)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

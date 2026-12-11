use clap::{Parser, Subcommand, ValueEnum};
use grovekeeper::policy::{Denied, Mode, SessionMode};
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

fn run(cli: Cli) -> anyhow::Result<()> {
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
        Command::GeneralMemory { setting, path } => {
            grovekeeper::enable::general_memory(&path_or_cwd(path), matches!(setting, Switch::On))?;
        }
    }
    Ok(())
}

fn path_or_cwd(path: Option<PathBuf>) -> PathBuf {
    path.unwrap_or_else(|| Path::new(".").to_path_buf())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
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

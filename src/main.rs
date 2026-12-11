use clap::{Parser, Subcommand, ValueEnum};
use grovekeeper::policy::{Denied, Mode, SessionMode};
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
        /// Install Git hooks (not yet available).
        #[arg(long)]
        hooks: bool,
        /// Skip the metrics backfill.
        #[arg(long)]
        no_backfill: bool,
    },
    /// Allow or forbid memory notes that are not about this repository.
    GeneralMemory {
        setting: Switch,
        path: Option<PathBuf>,
    },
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

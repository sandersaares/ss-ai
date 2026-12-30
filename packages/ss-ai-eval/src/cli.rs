//! Command-line parsing for the evaluator scaffold.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use ohno::AppError;
use ss_ai_runtime::{ErrorKind, fail};

use crate::check;
use crate::waza::Context;
use crate::{cargo_tidy, mutant_test};

/// Runs the eval tool command-line contract.
pub fn run_cli(arguments: impl IntoIterator<Item = OsString>) -> Result<(), AppError> {
    let cli = Cli::try_parse_from(arguments).map_err(|error| {
        fail(
            ErrorKind::InvalidInput,
            format!("Invalid eval tool arguments: {error}"),
        )
    })?;
    match cli.command {
        Command::Check(args) => check::execute_file(&args.spec),
        Command::CargoTidy(args) => {
            let context = Context::load()?;
            cargo_tidy::grade(&context.workspace_dir, &args.spec)
        }
        Command::MutantTest(args) => {
            let context = Context::load()?;
            mutant_test::grade(&context.workspace_dir, &args.spec)
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "ss-ai-eval", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Runs a generic declarative check specification.
    Check(CheckArgs),
    /// Grades Cargo dependency tidy behavior.
    CargoTidy(CheckArgs),
    /// Grades a mutation-testing decision.
    MutantTest(CheckArgs),
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Declarative specification or expectation JSON file.
    #[arg(long, required = true)]
    spec: PathBuf,
}

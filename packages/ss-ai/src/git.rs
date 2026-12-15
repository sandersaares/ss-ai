//! CLI translation for local Git comparisons and diff parsing.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{PathBuf, absolute};

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Parser, Subcommand};
use ohno::AppError;
use ss_ai_runtime::{DEFAULT_OUTPUT_BUDGET_BYTES, Process, caused_by, emit_bounded_json};

use crate::validation::require_directory_arg;

/// Keeps local Git syntax independent of provider operations.
#[derive(Debug, Parser)]
#[command(name = "ss-ai git", about = "Inspect exact Git changes")]
struct GitCli {
    #[command(subcommand)]
    command: GitCommand,
}

/// Selects complete immutable comparisons or diff interpretation.
#[derive(Debug, Subcommand)]
enum GitCommand {
    /// Compare exact immutable commits already available in a local repository.
    Diff {
        /// Path for repository path.
        #[arg(long)]
        repository_path: PathBuf,
        /// Old commit value.
        #[arg(long)]
        old_commit: String,
        /// New commit value.
        #[arg(long)]
        new_commit: String,
        /// Optional path for spill dir.
        #[arg(long)]
        spill_dir: Option<PathBuf>,
    },
    /// Parse complete unified diff text from UTF-8 standard input.
    Parse {
        /// Optional path for input path.
        #[arg(long)]
        input_path: Option<PathBuf>,
        /// Optional path for spill dir.
        #[arg(long)]
        spill_dir: Option<PathBuf>,
    },
    /// Normalize a quoted or service-facing Git path.
    Path {
        /// Value value.
        #[arg(long)]
        value: String,
        /// Enables side prefix behavior.
        #[arg(long)]
        side_prefix: bool,
    },
}

/// Produces the same JSON record without constructing provider state.
pub fn run<I, T>(arguments: I, process: &dyn Process) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match GitCli::try_parse_from(crate::command::namespace_arguments(arguments, "git")) {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
            ) =>
        {
            return Ok(error.to_string());
        }
        Err(error) => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid command arguments",
                error,
            )
            .into());
        }
    };
    let value = match cli.command {
        GitCommand::Diff {
            repository_path,
            old_commit,
            new_commit,
            spill_dir,
        } => {
            require_directory_arg("--repository-path", &repository_path)?;
            let value = serde_json::to_value(ss_ai_git::compare(
                process,
                &repository_path,
                &old_commit,
                &new_commit,
            )?)?;
            return emit_git_result(&value, spill_dir.as_deref(), "git-diff");
        }
        GitCommand::Parse {
            input_path,
            spill_dir,
        } => {
            let text = if let Some(path) = input_path {
                fs::read_to_string(absolute(path)?)?
            } else {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text)?;
                text
            };
            let value = serde_json::json!({"files": ss_ai_git::parse(&text)?});
            return emit_git_result(&value, spill_dir.as_deref(), "git-parse");
        }
        GitCommand::Path { value, side_prefix } => {
            serde_json::json!({"path": ss_ai_git::normalize_path(&value, side_prefix)?})
        }
    };
    Ok(serde_json::to_string(&value)?)
}

fn emit_git_result(
    value: &serde_json::Value,
    spill_dir: Option<&std::path::Path>,
    prefix: &str,
) -> Result<String, AppError> {
    let spill_dir = match spill_dir {
        Some(path) => absolute(path)?,
        None => std::env::temp_dir(),
    };
    emit_bounded_json(value, &spill_dir, prefix, DEFAULT_OUTPUT_BUDGET_BYTES)
}

//! Local bounded reader for files delivered by oversized-output responses.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::Parser;
use clap::error::ErrorKind as ClapErrorKind;
use ohno::AppError;
use ss_ai_runtime::{DEFAULT_SPILL_READ_BYTES, read_spill};

/// Parses the spill reader without constructing provider dependencies.
#[derive(Debug, Parser)]
#[command(name = "ss-ai read-spill", about = "Read a bounded UTF-8 spill chunk")]
struct ReadSpillCli {
    /// Path for path.
    #[arg(long)]
    path: PathBuf,
    /// Offset value used by this command.
    #[arg(long, default_value_t = 0)]
    offset: u64,
    /// Max bytes value used by this command.
    #[arg(long, default_value_t = DEFAULT_SPILL_READ_BYTES)]
    max_bytes: usize,
}

/// Validates spill-reader arguments without opening a file.
pub(crate) fn parse_command_args<I, T>(arguments: I) -> Result<(), String>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    crate::command::parsed_command(ReadSpillCli::try_parse_from(
        crate::command::namespace_arguments(arguments, "read-spill"),
    ))
}

/// Runs the read-only spill command with native argument handling.
pub fn run<I, T>(arguments: I) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match ReadSpillCli::try_parse_from(crate::command::namespace_arguments(
        arguments,
        "read-spill",
    )) {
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
            return Err(ss_ai_runtime::caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid command arguments",
                error,
            )
            .into());
        }
    };
    read_spill(&cli.path, cli.offset, cli.max_bytes)
}

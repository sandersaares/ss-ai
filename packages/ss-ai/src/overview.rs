//! CLI composition for the initial review overview publication.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf, absolute};

use clap::Parser;
use clap::error::ErrorKind as ClapErrorKind;
use ohno::AppError;
use serde_json::to_string;
use ss_ai_review::{OverviewInput, publish_overview};
use ss_ai_review_context::read_capture;
use ss_ai_runtime::{Clock, Process, caused_by, fail};

use crate::Http;
use crate::validation::require_directory_arg;

/// Parses the overview command separately to keep clap's stack use bounded.
#[derive(Debug, Parser)]
#[command(
    name = "ss-ai review publish-overview",
    about = "Publish the initial review content overview comment to a pull request"
)]
struct OverviewCli {
    /// Immutable pr-context.json capture for the target pull request.
    #[arg(long)]
    context_path: PathBuf,
    /// Validated overview Markdown to publish.
    #[arg(long)]
    overview_path: PathBuf,
    /// Directory receiving the publication transaction result.
    #[arg(long)]
    output_directory: PathBuf,
    /// Existing installed ss-review skill directory.
    #[arg(long)]
    skill_root: PathBuf,
    /// UTF-8 file containing the optional comment attribution prefix.
    #[arg(long)]
    comment_prefix_path: PathBuf,
    /// Azure DevOps OAuth tenant used for this invocation.
    #[arg(long)]
    tenant: Option<String>,
}

/// Validates overview arguments without opening publication inputs.
pub(crate) fn parse_command_args(arguments: &[OsString]) -> Result<(), String> {
    let arguments = std::iter::once(OsString::from("ss-ai review publish-overview"))
        .chain(arguments.iter().skip(3).cloned());
    crate::command::parsed_command(OverviewCli::try_parse_from(arguments))
}

/// Validates capture input before composing the provider transaction.
pub(crate) fn run(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let arguments = std::iter::once(OsString::from("ss-ai review publish-overview"))
        .chain(arguments.iter().skip(3).cloned());
    let cli = match OverviewCli::try_parse_from(arguments) {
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
    let context_path = path(&cli.context_path)?;
    let overview_path = path(&cli.overview_path)?;
    let output_directory = path(&cli.output_directory)?;
    let skill_root = path(&cli.skill_root)?;
    require_directory_arg("--skill-root", &skill_root)?;
    let prefix_path = path(&cli.comment_prefix_path)?;
    let capture = read_capture(&context_path, clock)?;
    let prefix = read_prefix(&prefix_path)?;
    let input = OverviewInput {
        capture: &capture,
        overview_path: &overview_path,
        output_directory: &output_directory,
        skill_root: &skill_root,
        comment_prefix: &prefix,
        tenant: cli.tenant.as_deref(),
    };
    let result = publish_overview(&input, process, http, clock)?;
    Ok(to_string(&result)?)
}

/// Makes paths absolute relative to this process without losing Unicode.
fn path(value: &Path) -> Result<PathBuf, AppError> {
    let path = absolute(value)?;
    if path.to_str().is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Overview paths must be Unicode",
        ));
    }
    Ok(path)
}

/// Limits attribution input while preserving every accepted UTF-8 byte.
fn read_prefix(path: &Path) -> Result<String, AppError> {
    // Match the publication boundary's discretionary attribution bound.
    const MAX_PREFIX_BYTES: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_PREFIX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PREFIX_BYTES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Overview comment prefix is too large",
        ));
    }
    String::from_utf8(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Overview comment prefix is not UTF-8",
            error,
        )
        .into()
    })
}

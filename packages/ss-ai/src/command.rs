//! Routes command namespaces to local and provider-backed operations.

use std::ffi::OsString;
use std::path::Path;

use clap::error::ErrorKind as ClapErrorKind;
use ohno::AppError;

use crate::{
    Clock, Http, Process, cargo, context, final_review, overview, run_test_audit, tracker, workflow,
};

/// Runs a complete command with injected external boundaries.
pub fn run(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    dispatch(arguments, process, http, clock, None)
}

/// Runs a command with an explicit directory for provider-owned state.
pub fn run_in(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    directory: &Path,
) -> Result<String, AppError> {
    dispatch(arguments, process, http, clock, Some(directory))
}

/// Validates command syntax through the production clap parsers without effects.
///
/// The dispatcher mirrors execution routing, so contract tests reject retired
/// namespaces and flags while never touching providers or workflow state.
///
/// # Errors
///
/// Returns a diagnostic when the command is unknown or clap rejects an argument.
pub fn parse_command_args<I, T>(arguments: I) -> Result<(), String>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let arguments = arguments.into_iter().map(Into::into).collect::<Vec<_>>();
    match arguments.get(1).and_then(|argument| argument.to_str()) {
        Some("cargo") => cargo::parse_command_args(local_arguments(&arguments)),
        Some("read-spill") => crate::read_spill::parse_command_args(local_arguments(&arguments)),
        Some("context") => context::parse_command_args(local_arguments(&arguments)),
        Some("workflow") => workflow::parse_command_args(local_arguments(&arguments)),
        Some("test-audit") => crate::test_audit::parse_command_args(local_arguments(&arguments)),
        Some("review")
            if arguments
                .get(2)
                .is_some_and(|argument| argument == "publish-final-review") =>
        {
            final_review::parse_command_args(&arguments)
        }
        Some("review")
            if arguments
                .get(2)
                .is_some_and(|argument| argument == "publish-tracker-items") =>
        {
            tracker::parse_command_args(&arguments)
        }
        Some("review")
            if arguments
                .get(2)
                .is_some_and(|argument| argument == "publish-overview") =>
        {
            overview::parse_command_args(&arguments)
        }
        Some("review" | "reviewer" | "autoreapprove") => {
            ss_ai_review::parse_command_args(&arguments).map_err(|error| error.to_string())
        }
        Some(namespace) => Err(format!("Unknown ss-ai command namespace: {namespace}")),
        None => Err("The command line is missing an ss-ai namespace".to_owned()),
    }
}

/// Converts clap parsing output into the side-effect-free dispatcher contract.
pub(crate) fn parsed_command<T>(result: Result<T, clap::Error>) -> Result<(), String> {
    match result {
        Ok(_) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Routes local commands independently of the provider-backed workflows.
fn dispatch(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    directory: Option<&Path>,
) -> Result<String, AppError> {
    if arguments.len() == 2
        && arguments
            .get(1)
            .is_some_and(|argument| argument == "--help" || argument == "-h")
    {
        return Ok(top_level_help().to_owned());
    }
    if arguments.len() == 3
        && arguments
            .get(1)
            .is_some_and(|argument| argument == "review")
        && arguments
            .get(2)
            .is_some_and(|argument| argument == "--help" || argument == "-h")
    {
        return Ok(review_help().to_owned());
    }
    if arguments.get(1).is_some_and(|argument| argument == "cargo") {
        return cargo::run(local_arguments(arguments), clock);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "read-spill")
    {
        return crate::read_spill::run(local_arguments(arguments));
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "context")
    {
        if arguments
            .get(2)
            .is_some_and(|argument| argument == "create")
        {
            return context::run_with_providers(local_arguments(arguments), clock, process, http);
        }
        return context::run(local_arguments(arguments), clock);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "workflow")
    {
        return workflow::run(local_arguments(arguments), process, clock);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "test-audit")
    {
        return run_test_audit(local_arguments(arguments), process, clock);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "review")
        && arguments
            .get(2)
            .is_some_and(|argument| argument == "publish-final-review")
    {
        return final_review::run(arguments, process, http, clock);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "review")
        && arguments
            .get(2)
            .is_some_and(|argument| argument == "publish-tracker-items")
    {
        return tracker::run(arguments, process, http, clock);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "review")
        && arguments
            .get(2)
            .is_some_and(|argument| argument == "publish-overview")
    {
        return overview::run(arguments, process, http, clock);
    }
    if arguments.iter().skip(1).any(|argument| {
        argument == "--help" || argument == "-h" || argument == "--version" || argument == "-V"
    }) {
        return ss_ai_review::command_help(arguments);
    }
    match directory {
        Some(directory) => ss_ai_review::run_in(arguments, process, http, clock, directory),
        None => ss_ai_review::run(arguments, process, http, clock),
    }
}

/// Keeps full command discovery on a bounded stack.
///
/// The provider command tree is deliberately not constructed just to list the
/// local publication commands that the outer dispatcher owns.
fn top_level_help() -> &'static str {
    "Shared native operations for ss-ai skills\n\n\
Usage: ss-ai <COMMAND>\n\n\
Commands:\n  \
autoreapprove  Assess and publish eligible reapprovals\n  \
review         Select, prepare, and publish reviews\n  \
reviewer       Register participation without casting a verdict\n  \
cargo          Inspect Cargo workspaces\n  \
context        Inspect captured review evidence\n  \
workflow       Manage local review workflow data\n  \
test-audit     Inspect tests and assertions, then record an audit\n  \
read-spill     Read a bounded UTF-8 spill chunk\n\n\
Run a command with --help for detailed input and constraint help.\n\n\
Local commands: ss-ai cargo --help; ss-ai context --help; \
ss-ai workflow --help; ss-ai test-audit --help; ss-ai read-spill --help"
}

/// Lists reservation and composed publication commands without expanding all provider arguments.
fn review_help() -> &'static str {
    "Select and confirm a cooperative review reservation\n\n\
Usage: ss-ai review <COMMAND>\n\n\
Commands:\n  \
select                  Claim an eligible pull request\n  \
confirm                 Confirm the prepared reservation\n  \
check                   Verify ownership before publication\n  \
abandon                 Release an active reservation\n  \
complete                Complete a submitted review\n  \
publish-overview        Publish the initial review overview\n  \
publish-final-review    Validate and publish a final review\n  \
publish-tracker-items   Validate and publish approved tracker items\n\n\
Publication commands: ss-ai review publish-overview --help; \
ss-ai review publish-final-review --help; \
ss-ai review publish-tracker-items --help"
}

/// Retains the executable name while removing the selected command namespace.
fn local_arguments(arguments: &[OsString]) -> impl Iterator<Item = &OsString> {
    arguments
        .first()
        .into_iter()
        .chain(arguments.iter().skip(2))
}

/// Keeps the selected namespace in clap's usage without losing the executable name.
pub(crate) fn namespace_arguments<I, T>(
    arguments: I,
    namespace: &str,
) -> impl Iterator<Item = OsString>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut arguments = arguments.into_iter();
    let executable = arguments.next().map(|argument| {
        let mut executable = argument.into();
        executable.push(" ");
        executable.push(namespace);
        executable
    });
    executable.into_iter().chain(arguments.map(Into::into))
}

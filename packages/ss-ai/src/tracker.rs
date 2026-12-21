//! Composes local tracker validation with the provider publication transaction.

use std::ffi::OsString;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf, absolute};

use clap::{Args, Parser, error::ErrorKind as ClapErrorKind};
use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json, to_string};
use ss_ai_review::{
    TrackerAcceptance, TrackerPublicationInput, publish_tracker_items, resolve_tracker_target,
    tracker_publication_check_prior, validate_tracker_arguments,
};
use ss_ai_review_workflow::tracker_publication_plan;
use ss_ai_runtime::{Clock, FileTransaction, Process, caused_by, fail};

use crate::Http;
use crate::final_review::{FixedClock, probe_output, reject_alias};

/// Parses this operation separately from the review command hierarchy.
#[derive(Debug, Parser)]
#[command(
    name = "ss-ai review publish-tracker-items",
    about = "Validate and publish approved findings to a GitHub or Azure DevOps tracker",
    after_help = "GitHub rejects Azure metadata. Azure DevOps requires --work-item-type and a project-rooted --area-path. Acceptance of a paused rewrite requires --accept-stored-rewrite, --accept-work-item-id, --accept-expected-body-hash, and --accept-stored-body-hash together."
)]
struct TrackerCli {
    #[command(flatten)]
    destination: Destination,
    #[command(flatten)]
    files: Files,
    #[command(flatten)]
    metadata: Metadata,
    #[command(flatten)]
    acceptance: Acceptance,
    /// Optional tenant value.
    #[arg(long)]
    tenant: Option<String>,
    /// Optional now utc value.
    #[arg(long)]
    now_utc: Option<Timestamp>,
}

/// Tracker coordinates are independent of the reviewed pull request.
#[derive(Debug, Args)]
struct Destination {
    /// Pull request or tracker URL used to infer provider coordinates.
    #[arg(long)]
    url: Option<String>,
    /// Provider: gitHub or azureDevOps.
    #[arg(long)]
    platform: Option<String>,
    /// GitHub owner or Azure DevOps organization.
    #[arg(long)]
    organization: Option<String>,
    /// Azure DevOps project.
    #[arg(long)]
    project: Option<String>,
    /// Target repository.
    #[arg(long)]
    repository: Option<String>,
}

/// Local artifacts supply the approved plan and checked evidence.
#[derive(Debug, Args)]
struct Files {
    /// Approved findings JSON to file.
    #[arg(long)]
    approved_findings_path: PathBuf,
    /// Existing focus-area cache diagnostics JSON used during preflight.
    #[arg(long)]
    cache_diagnostics_path: PathBuf,
    /// Directory receiving tracker-publication-result.json.
    #[arg(long)]
    output_directory: PathBuf,
    /// Optional PR capture supplying tracked review links.
    #[arg(long)]
    context_path: Option<PathBuf>,
}

/// Azure metadata identifies the requested work item representation.
#[derive(Debug, Args)]
struct Metadata {
    /// Required Azure DevOps work item type; rejected by GitHub.
    #[arg(long)]
    work_item_type: Option<String>,
    /// Required project-rooted Azure DevOps area path; rejected by GitHub.
    #[arg(long)]
    area_path: Option<String>,
    /// Azure DevOps description field name; rejected by GitHub.
    #[arg(long)]
    description_field: Option<String>,
    /// Optional Azure DevOps parent work item identifier; rejected by GitHub.
    #[arg(long)]
    parent_work_item_id: Option<NonZeroU32>,
}

/// An explicit human decision names the exact paused rewrite.
#[derive(Debug, Args)]
struct Acceptance {
    /// Accept the exact paused stored-body rewrite identified by all coordinates.
    #[arg(
        long = "accept-stored-rewrite",
        requires_all = ["work_item_id", "expected_body_hash", "stored_body_hash"]
    )]
    stored_rewrite: bool,
    /// Tracker work item ID from the paused rewrite.
    #[arg(long = "accept-work-item-id", requires = "stored_rewrite")]
    work_item_id: Option<String>,
    /// Expected body hash from the paused rewrite.
    #[arg(long = "accept-expected-body-hash", requires = "stored_rewrite")]
    expected_body_hash: Option<String>,
    /// Stored body hash from the paused rewrite.
    #[arg(long = "accept-stored-body-hash", requires = "stored_rewrite")]
    stored_body_hash: Option<String>,
}

/// Validates tracker arguments without resolving or publishing tracker state.
pub(crate) fn parse_command_args(arguments: &[OsString]) -> Result<(), String> {
    match parse(arguments) {
        Ok(Ok(_) | Err(_)) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Leaves help separate from execution and rejects malformed command syntax.
fn parse(arguments: &[OsString]) -> Result<Result<TrackerCli, String>, AppError> {
    let args = std::iter::once(OsString::from("ss-ai review publish-tracker-items"))
        .chain(arguments.iter().skip(3).cloned());
    match TrackerCli::try_parse_from(args) {
        Ok(cli) => Ok(Ok(cli)),
        Err(error)
            if matches!(
                error.kind(),
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
            ) =>
        {
            Ok(Err(error.to_string()))
        }

        Err(error) => Err(caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid command arguments",
            error,
        )
        .into()),
    }
}

/// Resolves and validates the destination before any provider access.
fn resolve_inputs(cli: &TrackerCli) -> Result<(Value, Value), AppError> {
    let target = resolve_tracker_target(&json!({
        "url": cli.destination.url,
        "platform": cli.destination.platform,
        "organization": cli.destination.organization,
        "project": cli.destination.project,
        "repository": cli.destination.repository
    }))?;
    let metadata = json!({
        "workItemType": cli.metadata.work_item_type,
        "areaPath": cli.metadata.area_path,
        "descriptionField": cli.metadata.description_field,
        "parentWorkItemId": cli.metadata.parent_work_item_id
    });
    validate_tracker_arguments(&target, &metadata)?;
    Ok((target, metadata))
}

/// Requires an explicit decision and all coordinates of the paused rewrite.
fn acceptance(input: &Acceptance) -> Result<Option<TrackerAcceptance<'_>>, AppError> {
    let coordinates = [
        input.work_item_id.as_deref(),
        input.expected_body_hash.as_deref(),
        input.stored_body_hash.as_deref(),
    ];
    if !input.stored_rewrite {
        if coordinates.iter().any(Option::is_some) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Acceptance coordinates require --accept-stored-rewrite",
            ));
        }
        return Ok(None);
    }
    match coordinates {
        [Some(item_id), Some(expected), Some(stored)]
            if [item_id, expected, stored]
                .iter()
                .all(|value| !value.trim().is_empty()) =>
        {
            Ok(Some(TrackerAcceptance {
                item_id,
                expected_body_hash: expected,
                stored_body_hash: stored,
            }))
        }
        _ => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Accepting a rewrite requires the item ID and both body hashes",
        )),
    }
}

/// Retains the result lock across local preparation and provider publication.
pub(crate) fn run(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let cli = match parse(arguments)? {
        Ok(cli) => cli,
        Err(help) => return Ok(help),
    };
    let fixed = FixedClock {
        timestamp: cli.now_utc,
        clock,
    };
    let clock: &dyn Clock = &fixed;
    let (target, metadata) = resolve_inputs(&cli)?;
    let acceptance = acceptance(&cli.acceptance)?;
    let output = absolute(&cli.files.output_directory)?;
    fs::create_dir_all(&output)?;
    let result_path = output.join("tracker-publication-result.json");
    for input in [
        &cli.files.approved_findings_path,
        &cli.files.cache_diagnostics_path,
    ]
    .into_iter()
    .chain(cli.files.context_path.iter())
    {
        reject_alias(&result_path, input)?;
    }
    if let Some(context) = &cli.files.context_path {
        let mut sidecar = context.as_os_str().to_os_string();
        sidecar.push(".authorship.json");
        reject_alias(&result_path, Path::new(&sidecar))?;
    }
    let mut journal = FileTransaction::open(&result_path, clock)?;
    tracker_publication_check_prior(&mut journal, &target, acceptance.as_ref())?;
    probe_output(&output)?;
    let platform = target
        .get("platform")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Tracker platform is missing",
            )
        })?;
    let plan = tracker_publication_plan::prepare(
        &cli.files.approved_findings_path,
        &cli.files.cache_diagnostics_path,
        cli.files.context_path.as_deref(),
        platform,
        clock,
    )?;
    let input = TrackerPublicationInput {
        target: &target,
        metadata: &metadata,
        plan: &plan,
        acceptance: acceptance.as_ref(),
        tenant: cli.tenant.as_deref(),
    };
    let result = publish_tracker_items(&mut journal, &result_path, &input, process, http, clock)?;
    Ok(to_string(&result)?)
}

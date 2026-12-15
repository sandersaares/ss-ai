//! CLI translation for local captured review evidence.

use std::ffi::OsString;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use crate::{Http, Process};
use clap::builder::OsStringValueParser;
use clap::error::ErrorKind as ClapErrorKind;
use clap::{Args, Parser, Subcommand};
use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review::{capture_target, collect_capture};
use ss_ai_review_context::{
    SavedRequestAction, decode_file_text, increment_diagnostic, normalize_options, parse_text,
    prepare, prepare_capture, prepare_failure, query, read_capture, read_diagnostics, read_saved,
    write_comment_authorship_current,
};
use ss_ai_runtime::{Clock, caused_by, fail};

/// Keeps local evidence operations independent of provider initialization.
#[derive(Parser)]
#[command(name = "ss-ai context", about = "Inspect captured review evidence")]
struct ContextCli {
    #[command(subcommand)]
    command: ContextCommand,
}

/// Exposes direct and saved queries, preparation, and diagnostic records.
#[derive(Subcommand)]
enum ContextCommand {
    /// Capture provider evidence into a new immutable local document.
    Create {
        /// Pull request URL used to infer provider coordinates.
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
        /// Repository name or identifier.
        #[arg(long)]
        repository: Option<String>,
        /// Positive provider pull request identifier.
        #[arg(long)]
        pull_request_id: Option<NonZeroU32>,
        /// Azure DevOps collection URL.
        #[arg(long)]
        collection_url: Option<String>,
        /// Existing or new directory receiving the immutable capture.
        #[arg(long)]
        output_directory: PathBuf,
        /// Optional prefix prepended to pr-context.json.
        #[arg(long, default_value = "")]
        output_prefix: String,
        /// Earlier capture used to calculate changes.
        #[arg(long)]
        compare_path: Option<PathBuf>,
        /// Azure DevOps OAuth tenant used for this invocation.
        #[arg(long)]
        tenant: Option<String>,
        /// Optional timestamp override for deterministic capture metadata.
        #[arg(long)]
        now_utc: Option<String>,
    },
    /// Record classifications for a captured discussion.
    SetAuthorship {
        /// Existing PR capture JSON.
        #[arg(long)]
        path: PathBuf,
        /// Inline JSON array of comment classifications.
        #[arg(
            long,
            conflicts_with = "classification_path",
            required_unless_present = "classification_path"
        )]
        classification: Option<String>,
        /// UTF-8 or BOM-marked JSON file containing classifications.
        #[arg(
            long,
            conflicts_with = "classification",
            required_unless_present = "classification"
        )]
        classification_path: Option<PathBuf>,
    },
    /// Read a page directly from a capture.
    #[command(
        after_help = "Selector rules: metadata requires exactly one --field; search requires --text; changes requires --compare-path; comments requires --thread-id, --authorship, a file selector, or --scope global. --index-only, --thread-id, --comment-id, and --authorship apply only to comments."
    )]
    Read {
        /// Existing pr-context.json capture.
        #[arg(long)]
        path: PathBuf,
        #[command(flatten)]
        options: QueryOptions,
        /// Inline nonempty JSON array of repository-relative file selectors.
        #[arg(long, conflicts_with = "files_path")]
        files_json: Option<String>,
        /// File containing a nonempty JSON array of repository-relative selectors.
        #[arg(
            long,
            value_parser = OsStringValueParser::new(),
            conflicts_with = "files_json"
        )]
        files_path: Option<OsString>,
        /// Earlier capture required by --query changes and invalid otherwise.
        #[arg(long)]
        compare_path: Option<PathBuf>,
        /// Opaque continuation cursor returned by the previous page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Read or advance a saved request.
    #[command(
        after_help = "--next advances the cursor; --restart rebuilds the query from the current capture. The switches are mutually exclusive."
    )]
    ReadSaved {
        /// Saved request JSON created by context prepare.
        #[arg(long)]
        request_path: PathBuf,
        /// Advance to the next saved page.
        #[arg(long, conflicts_with = "restart")]
        next: bool,
        /// Restart the saved query against the current capture.
        #[arg(long, conflicts_with = "next")]
        restart: bool,
    },
    /// Create a saved request.
    #[command(
        after_help = "--query metadata requires exactly one --field per request. Prepare another request for each additional field. Search requires --text or --text-path; changes requires --compare-path; comments requires --thread-id, --authorship, a file selector, or --scope global. Malformed semantic selectors are recorded in input-diagnostics.json."
    )]
    Prepare {
        /// Existing pr-context.json capture.
        #[arg(long)]
        path: PathBuf,
        /// Output path for the resumable request.
        #[arg(long)]
        request_path: PathBuf,
        /// Private input-diagnostics.json counter file created or updated by this command.
        #[arg(long)]
        input_diagnostics_path: PathBuf,
        #[command(flatten)]
        options: QueryOptions,
        /// Repository-relative file selector; repeat for multiple files.
        #[arg(long)]
        file: Vec<String>,
        /// Text file used as the literal selector for --query search.
        #[arg(long)]
        text_path: Option<PathBuf>,
        /// Earlier capture required by --query changes and invalid otherwise.
        #[arg(long)]
        compare_path: Option<PathBuf>,
    },
    /// Read or increment input diagnostics.
    Diagnostics {
        /// input-diagnostics.json file to read or update.
        #[arg(long)]
        path: PathBuf,
        /// Diagnostic counter to increment.
        #[arg(long)]
        record: Option<String>,
        /// Positive increment applied with --record; defaults to one.
        #[arg(long, requires = "record")]
        count: Option<NonZeroU32>,
    },
}

/// Carries selectors in the same shape as persisted query requests.
#[derive(Args)]
struct QueryOptions {
    /// Query type: metadata, threads, comments, search, or changes (case-insensitive).
    #[arg(long, value_name = "QUERY")]
    query: String,
    /// One metadata field; required for --query metadata.
    #[arg(
        long,
        value_name = "FIELD",
        help = "One metadata field; required for --query metadata. Repeat this command, rather than repeating --field, to select another field."
    )]
    field: Option<String>,
    /// Selector scope: all, files, or global (case-insensitive).
    #[arg(long, default_value = "all")]
    scope: String,
    /// Thread kind: text, reviewSummary, refUpdate, reviewersUpdated, or system.
    #[arg(long, value_name = "KIND")]
    kind: Option<String>,
    /// Thread resolution: active, resolved, or indeterminate.
    #[arg(long, value_name = "RESOLUTION")]
    resolution: Option<String>,
    /// Discussion thread ID; valid for --query comments.
    #[arg(long)]
    thread_id: Option<String>,
    /// Comment ID within --thread-id; valid for --query comments.
    #[arg(long)]
    comment_id: Option<String>,
    /// Comment authorship: agent, human, or indeterminate.
    #[arg(long, value_name = "AUTHORSHIP")]
    authorship: Option<String>,
    /// Return comment indexes without comment bodies; valid for comments.
    #[arg(long)]
    index_only: bool,
    /// Literal text searched by --query search.
    #[arg(long)]
    text: Option<String>,
    /// Page size from 1 through 50.
    #[arg(long, default_value_t = 20)]
    page_size: i32,
}

impl QueryOptions {
    /// Builds the shared query representation before validation.
    fn value(&self, files: &Value, text: Option<&str>) -> Value {
        json!({
            "query": self.query, "field": self.field.as_deref().unwrap_or(""),
            "files": files, "scope": self.scope,
            "kind": self.kind.as_deref().unwrap_or(""),
            "resolution": self.resolution.as_deref().unwrap_or(""),
            "threadId": self.thread_id.as_deref().unwrap_or(""),
            "commentId": self.comment_id.as_deref().unwrap_or(""),
            "authorship": self.authorship.as_deref().unwrap_or(""),
            "indexOnly": self.index_only, "text": text.unwrap_or(""),
            "pageSize": self.page_size
        })
    }
}

/// Runs local commands without constructing an HTTP client.
pub fn run<I, T>(arguments: I, clock: &dyn Clock) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_inner(arguments, clock, None)
}

/// Routes capture creation with injected provider effects.
pub(crate) fn run_with_providers<I, T>(
    arguments: I,
    clock: &dyn Clock,
    process: &dyn Process,
    http: &dyn Http,
) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_inner(arguments, clock, Some((process, http)))
}

/// Keeps local context commands usable without initializing provider effects.
fn run_inner<I, T>(
    arguments: I,
    clock: &dyn Clock,
    providers: Option<(&dyn Process, &dyn Http)>,
) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli =
        match ContextCli::try_parse_from(crate::command::namespace_arguments(arguments, "context"))
        {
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
    match cli.command {
        ContextCommand::Create {
            url,
            platform,
            organization,
            project,
            repository,
            pull_request_id,
            collection_url,
            output_directory,
            output_prefix,
            compare_path,
            tenant,
            now_utc,
        } => {
            let (process, http) = providers.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Capture requires provider boundaries",
                )
            })?;
            let input = json!({"url":url,"platform":platform,"organization":organization,"project":project,"repository":repository,"pullRequestId":pull_request_id,"collectionUrl":collection_url});
            let mut input = input;
            if pull_request_id.is_none() {
                input
                    .as_object_mut()
                    .expect("input is an object")
                    .shift_remove("pullRequestId");
            }
            let target = capture_target(&input)?;
            let output = output_directory.join(format!("{output_prefix}pr-context.json"));
            let url = target
                .get("webUrl")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Capture target requires a URL",
                    )
                })?;
            let time = now_utc
                .as_deref()
                .map(str::parse::<Timestamp>)
                .transpose()
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid --now-utc timestamp",
                        error,
                    )
                })?
                .unwrap_or_else(|| clock.now());
            let fetched = capture_timestamp(time);
            let prepared = prepare_capture(&output, compare_path.as_deref(), url, clock)?;
            let context = collect_capture(&target, tenant.as_deref(), process, http, clock)?;
            Ok(serde_json::to_string(
                &prepared.publish(&context, &fetched)?,
            )?)
        }
        ContextCommand::SetAuthorship {
            path,
            classification,
            classification_path,
        } => {
            let text = match classification_path {
                Some(path) => decode_file_text(&fs::read(path)?),
                None => classification.unwrap_or_default(),
            };
            let value = parse_text(&text).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid classification JSON",
                    error,
                )
            })?;
            if !value.is_array() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Classifications must be a JSON array",
                ));
            }
            Ok(serde_json::to_string(&write_comment_authorship_current(
                &path, &value, clock,
            )?)?)
        }
        ContextCommand::Read {
            path,
            options,
            files_json,
            files_path,
            compare_path,
            cursor,
        } => {
            let files = match (files_json, files_path) {
                (Some(_), Some(_)) => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supply either --files-json or --files-path, not both.",
                    ));
                }
                (Some(text), None) => {
                    if text.trim().is_empty() {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "--files-json requires a nonempty JSON array of strings.",
                        ));
                    }
                    parse_files(&text)?
                }
                (None, Some(path)) => {
                    if path.is_empty() || path.to_str().is_some_and(|text| text.trim().is_empty()) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "--files-path requires a nonempty file path.",
                        ));
                    }
                    parse_files(&read_utf8(Path::new(&path))?)?
                }
                (None, None) => json!([]),
            };
            let options = normalize_options(&options.value(&files, options.text.as_deref()))?;
            let document = read_capture(&path, clock)?;
            let previous = compare_path
                .as_deref()
                .map(|path| read_capture(path, clock))
                .transpose()?;
            query(&document, &options, previous.as_ref(), cursor.as_deref())
        }
        ContextCommand::ReadSaved {
            request_path,
            next,
            restart,
        } => {
            let action = match (next, restart) {
                (true, true) => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "--next and --restart are mutually exclusive",
                    ));
                }
                (true, false) => SavedRequestAction::Next,
                (false, true) => SavedRequestAction::Restart,
                (false, false) => SavedRequestAction::Replay,
            };
            read_saved(&request_path, action, clock)
        }
        ContextCommand::Prepare {
            path,
            request_path,
            input_diagnostics_path,
            options,
            file,
            text_path,
            compare_path,
        } => {
            let text = match (&options.text, text_path) {
                (Some(_), Some(_)) => Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Supply either --text or --text-path, not both",
                )),
                (_, Some(path)) => read_utf8(&path),
                (Some(text), None) => Ok(text.clone()),
                (None, None) => Ok(String::new()),
            };
            let text = match text {
                Ok(text) => text,
                Err(error) => {
                    prepare_failure(&request_path, &input_diagnostics_path, error, clock)?;
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Query preparation failed",
                    ));
                }
            };
            let value = options.value(&json!(file), Some(&text));
            let result = prepare(
                &path,
                compare_path.as_deref(),
                &request_path,
                &input_diagnostics_path,
                &value,
                clock,
            )?;
            Ok(serde_json::to_string(&result)?)
        }
        ContextCommand::Diagnostics {
            path,
            record,
            count,
        } => {
            if let Some(record) = record {
                if path.is_dir() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Record requires one diagnostics file",
                    ));
                }
                let count = count.unwrap_or(NonZeroU32::MIN);
                increment_diagnostic(&path, &record, count, clock)?;
            }
            let value = read_diagnostics(&path, clock)?;
            Ok(serde_json::to_string(&value)?)
        }
    }
}

/// Matches the seven-digit fractional precision of PowerShell's UTC format.
#[expect(
    clippy::integer_division,
    reason = "The capture truncates nanoseconds to the PowerShell tick precision"
)]
fn capture_timestamp(time: Timestamp) -> String {
    format!(
        "{}.{:07}Z",
        time.strftime("%Y-%m-%dT%H:%M:%S"),
        time.subsec_nanosecond() / 100
    )
}

/// Rejects empty explicit selectors instead of silently widening a query.
fn parse_files(text: &str) -> Result<Value, AppError> {
    let files: Value = serde_json::from_str(text)?;
    if !files.as_array().is_some_and(|files| !files.is_empty()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "File selectors must be a nonempty JSON array of strings",
        ));
    }
    Ok(files)
}

/// Matches UTF-8 text file readers that consume an optional byte order mark.
fn read_utf8(path: &Path) -> Result<String, AppError> {
    let mut text = fs::read_to_string(path)?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok(text)
}

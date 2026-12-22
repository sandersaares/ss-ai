//! Rust-owned schema contracts for immutable context records.

use schemars::transform::Transform;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Counts diagnostic operations recorded for one immutable worker input.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InputDiagnostics {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_activity_at_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_at_utc: Option<String>,
    counts: InputDiagnosticCounts,
}

/// Names every supported input-diagnostic counter.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InputDiagnosticCounts {
    setup_calls: usize,
    repeated_setup_calls: usize,
    document_read_calls: usize,
    first_read_failures: usize,
    malformed_query_failures: usize,
    cursor_restarts: usize,
}

/// Identifies a provider pull request retained in review workflow records.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PullRequestIdentity {
    provider: PullRequestProvider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    origin: Option<String>,
    #[schemars(length(min = 2), inner(length(min = 1), pattern(r"\S")))]
    repository: Vec<String>,
    #[schemars(range(min = 1))]
    pull_request_id: u64,
}

/// Lists the supported pull-request providers.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PullRequestProvider {
    GitHub,
    AzureDevOps,
}

/// Defines the bounded page returned by shared-document reads.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = SharedReadPageSchema)]
pub(crate) struct SharedReadPage {
    #[schemars(length(min = 1), pattern(r"\S"))]
    document_id: String,
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    sha256: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    path: String,
    #[schemars(range(min = 1))]
    size_bytes: usize,
    #[schemars(range(min = 1))]
    line_count: usize,
    content_offset: usize,
    #[schemars(length(min = 1))]
    content: String,
    #[schemars(range(min = 1))]
    content_length: usize,
    #[schemars(range(min = 1))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_command: Option<String>,
    complete: bool,
}

/// Preserves the required nullable continuation offset.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SharedReadPageSchema;

impl Transform for SharedReadPageSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(schema, &["nextOffset"]);
    }
}

/// Defines one packed document segment in a shared-read response.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PackedReadDocument {
    #[schemars(length(min = 1), pattern(r"\S"))]
    document_id: String,
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    sha256: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    path: String,
    #[schemars(range(min = 1))]
    size_bytes: usize,
    #[schemars(range(min = 1))]
    line_count: usize,
    content_offset: usize,
    #[schemars(length(min = 1))]
    content: String,
    #[schemars(range(min = 1))]
    content_length: usize,
    complete: bool,
}

/// Defines document metadata retained by packed shared reads.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PackedDocumentManifest {
    #[schemars(length(min = 1), pattern(r"\S"))]
    document_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    path: String,
    #[schemars(range(min = 1))]
    size_bytes: usize,
    #[schemars(range(min = 1))]
    line_count: usize,
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    sha256: String,
}

/// Defines filesystem state for an in-progress packed read.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProgressFileStatus {
    #[schemars(length(min = 1), pattern(r"\S"))]
    progress_path: String,
    progress_exists: bool,
}

/// Defines filesystem state for a completed packed read.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::struct_field_names,
    reason = "The persisted packed-read status contract requires the shared output prefix"
)]
pub(crate) struct OutputFileStatus {
    #[schemars(length(min = 1), pattern(r"\S"))]
    output_path: String,
    output_exists: bool,
    output_valid_json: bool,
}

/// Distinguishes progress and output status in packed responses.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum PackedReadFileStatus {
    Progress(ProgressFileStatus),
    Output(OutputFileStatus),
}

/// Defines the bounded multi-document response used by packed reads.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = SharedReadPackedPageSchema)]
pub(crate) struct SharedReadPackedPage {
    #[schemars(length(min = 1))]
    documents: Vec<PackedReadDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_document_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    document_manifest: Vec<PackedDocumentManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_status: Option<PackedReadFileStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_command: Option<String>,
    complete: bool,
}

/// Preserves required nullable packed-read continuation fields.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SharedReadPackedPageSchema;

impl Transform for SharedReadPackedPageSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(schema, &["nextDocumentId", "nextOffset"]);
    }
}

/// Defines one normalized capture-query selector set.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct QueryOptions {
    query: QueryKind,
    field: String,
    #[schemars(inner(length(min = 1), pattern(r"\S")))]
    files: Vec<String>,
    scope: QueryScope,
    kind: String,
    resolution: String,
    thread_id: String,
    comment_id: String,
    authorship: String,
    index_only: bool,
    text: String,
    #[schemars(range(min = 1, max = 50))]
    page_size: usize,
}

/// Lists capture projections accepted by the query command.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum QueryKind {
    Metadata,
    Threads,
    Comments,
    Search,
    Changes,
}

/// Limits query file scope.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum QueryScope {
    All,
    Files,
    Global,
}

/// Defines one bounded canonical capture-query page.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// Align the nested $defs key with the top-level `queryPage` schema selector so
// PowerShell `ConvertFrom-Json` does not hit a case-insensitive key collision.
#[schemars(rename = "queryPage", transform = QueryPageSchema)]
pub(crate) struct QueryPage {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    #[schemars(length(min = 1), pattern(r"\S"))]
    query: String,
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    snapshot_id: String,
    total_count: usize,
    #[schemars(length(max = 50))]
    items: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
    complete: bool,
}

/// Preserves the required nullable query-page cursor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QueryPageSchema;

impl Transform for QueryPageSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(schema, &["nextCursor"]);
    }
}

/// Defines the resumable authority for capture-query replay.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = QueryRequestSchema)]
pub(crate) struct QueryRequest {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    #[schemars(length(min = 1), pattern(r"\S"))]
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compare_path: Option<String>,
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    snapshot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    baseline_id: Option<String>,
    options: QueryOptions,
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    request_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    diagnostics_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_page: Option<QueryPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(pattern("^([A-F0-9]{64}:[0-9]+:[0-9]+)?$"))]
    last_page_cursor: Option<String>,
}

/// Preserves nullable request fields as required schema properties.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QueryRequestSchema;

impl Transform for QueryRequestSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(
            schema,
            &["comparePath", "baselineId", "lastPage", "lastPageCursor"],
        );
        schema.insert(
            "allOf".into(),
            serde_json::json!([{
                "if": {
                    "properties": { "lastPage": { "type": "null" } },
                    "required": ["lastPage"]
                },
                "then": { "properties": { "lastPageCursor": { "type": "null" } } },
                "else": { "properties": { "lastPageCursor": { "type": "string" } } }
            }]),
        );
    }
}

/// Adds nullable fields that Serde permits to be absent to generated schemas.
fn require_schema_fields(schema: &mut Schema, fields: &[&'static str]) {
    let required = schema
        .ensure_object()
        .entry("required".to_owned())
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .expect("Schemars emits an array for required fields");
    for field in fields {
        required.push(serde_json::json!(field));
    }
}

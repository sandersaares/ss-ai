//! Strict wire types for declarative evaluation checks.

use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// A complete sequence of declarative checks.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct CheckSpec {
    /// Ordered values captured before checks begin.
    #[serde(default)]
    pub vars: Vec<VarBinding>,
    /// Ordered checks to execute.
    #[serde(default)]
    pub checks: Vec<Check>,
    /// Whether canonical Waza environment variables must be present.
    #[serde(default = "default_true")]
    pub require_waza_context: bool,
}

/// One named value in the check environment.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct VarBinding {
    /// Name used in later `{{NAME}}` substitutions.
    pub name: String,
    /// Value source evaluated in declaration order.
    pub source: VarSource,
}

/// A source for an ordered variable binding.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum VarSource {
    /// Uses an interpolated literal.
    Literal {
        /// Literal value to interpolate.
        value: String,
    },
    /// Reads one JSON pointer from a file and requires a string result.
    PointerFile {
        /// JSON document to read.
        path: String,
        /// JSON Pointer selecting the path value.
        pointer: String,
    },
    /// Selects a JSON value from a previously bound value.
    JsonPointer {
        /// Variable containing JSON text.
        var: String,
        /// JSON Pointer selecting the result.
        pointer: String,
    },
    /// Searches recursively for one file with a unique parent directory.
    FindUniqueParent {
        /// Root to search.
        root: String,
        /// Exact basename to find.
        file_name: String,
    },
    /// Captures the lexical parent of a path.
    ParentOf {
        /// Variable containing the path.
        var: String,
    },
    /// Captures `git rev-parse` output.
    GitRevParse {
        /// Repository in which to invoke Git.
        repo: String,
        /// Revision expression passed to `git rev-parse`.
        rev: String,
    },
}

/// One scenario-independent check.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Check {
    /// Validates an absolute path supplied through the process environment.
    EnvIsolation {
        /// Environment variable containing the path.
        variable: String,
        /// Path that must identify the same file or directory.
        same_as: Option<String>,
        /// Parent expected to contain the path.
        within_dir: Option<String>,
        /// Parent expected not to contain the path.
        not_within_dir: Option<String>,
        /// Whether the path must be a strict child of the operating-system temporary directory.
        #[serde(default)]
        strictly_within_system_temp: bool,
    },
    /// Validates one document with an in-process `ss-ai-*` reader.
    SsAiValidate {
        /// Registered schema reader name.
        schema: String,
        /// Document path.
        path: String,
    },
    /// Verifies markdown rendering parity for validated findings.
    SsAiRenderParity {
        /// Findings artifact.
        findings_path: String,
        /// Policy decisions artifact.
        decisions_path: String,
        /// Rendering destination.
        destination: String,
        /// Existing combined markdown to compare.
        combined_path: String,
        /// Existing per-finding markdown directory to compare.
        rendered_dir: String,
        /// Optional selection of finding identifiers.
        #[serde(default)]
        expected_finding_ids: Vec<String>,
        /// Optional substrings required in combined markdown.
        #[serde(default)]
        combined_contains: Vec<String>,
        /// Substrings required in selected per-finding documents.
        #[serde(default)]
        per_finding_contains: Vec<String>,
        /// Substrings forbidden in selected per-finding documents.
        #[serde(default)]
        per_finding_not_contains: Vec<String>,
    },
    /// Applies one or more JSON Pointer predicates.
    JsonAssert {
        /// JSON document path.
        path: String,
        /// Pointer predicates to evaluate.
        #[serde(default)]
        assertions: Vec<JsonAssertion>,
    },
    /// Applies collection-level JSON predicates.
    JsonCollectionAssert {
        /// JSON document path.
        path: String,
        /// Pointer selecting the collection array.
        array_pointer: String,
        /// File whose object IDs must equal the collection IDs.
        id_set_equals_file: Option<String>,
        /// File grouped by field whose set must equal a field in the collection.
        group_set_matches_file: Option<String>,
        /// Exact expected field sets keyed by one object field.
        #[serde(default)]
        expected_field_sets_by_key: Vec<CollectionFieldSet>,
        /// Nested object projections that must occur in another file.
        nested_subset_of_file: Option<NestedSubsetOfFile>,
        /// Exact set of projected field values required from another file.
        field_set_equals_file: Option<FieldSetEqualsFile>,
        /// Predicate satisfied by the final item.
        last_item_matches: Option<Box<JsonItemPredicate>>,
        /// Predicate satisfied by at least one item.
        any_item_matches: Option<Box<JsonItemPredicate>>,
        /// Predicate that no item may satisfy.
        forbid_any_item_matches: Option<Box<JsonItemPredicate>>,
    },
    /// Requires two files to have identical SHA-256 digests.
    FileBytesEqual {
        /// First file.
        left: String,
        /// Second file.
        right: String,
    },
    /// Compares two directory trees.
    DirTreeEqual {
        /// First directory.
        left: String,
        /// Second directory.
        right: String,
        /// Extensions omitted from comparison.
        #[serde(default)]
        ignore_extensions: Vec<String>,
        /// Whether file bytes are compared instead of only names and sizes.
        #[serde(default)]
        compare_bytes: bool,
    },
    /// Enforces path identity, containment, count, or executable constraints.
    PathPolicy {
        /// Path under policy.
        path: String,
        /// Expected same-file path.
        same_file: Option<String>,
        /// Parent expected to contain the path.
        within_dir: Option<String>,
        /// Parent expected to strictly contain the path.
        strictly_within_dir: Option<String>,
        /// Parent expected not to contain the path.
        not_within_dir: Option<String>,
        /// Exact recursive file count.
        file_count_equals: Option<usize>,
        /// Executable name required on `PATH` under a parent.
        executable_on_path_within: Option<String>,
    },
    /// Applies textual and key-value predicates.
    TextFileAssert {
        /// Text file path.
        path: String,
        /// Required substrings.
        #[serde(default)]
        contains: Vec<String>,
        /// Forbidden substrings.
        #[serde(default)]
        not_contains: Vec<String>,
        /// Required key-value fields.
        #[serde(default)]
        kv_fields: BTreeMap<String, KeyValueAssertion>,
    },
    /// Searches files and validates the resulting unique or aggregate set.
    FileSearchAssert {
        /// Root directory to search.
        root: String,
        /// Optional exact file basename.
        file_name: Option<String>,
        /// Optional extension, with or without a leading dot.
        extension: Option<String>,
        /// Optional JSON document filter.
        json_filter: Option<JsonItemPredicate>,
        /// Optional digest required for every match.
        sha256_equals: Option<String>,
        /// Optional exact match count.
        count: Option<usize>,
        /// Optional minimum match count.
        min_count: Option<usize>,
        /// Required parent directory name suffix.
        parent_name_suffix: Option<String>,
        /// Required parent directory basename.
        parent_name_equals: Option<String>,
        /// Sibling glob forbidden in each match's parent.
        forbid_sibling_pattern: Option<String>,
        /// JSON Pointer and expected path in each matching JSON file.
        json_path_equals: Option<(String, String)>,
        /// Inclusive integer range expected from one explicit JSON array.
        union_int_array_equals_range: Option<UnionIntArrayEqualsRange>,
        /// Variable to bind to the unique matching file path.
        bind_var: Option<String>,
    },
    /// Applies transcript visibility and citation predicates.
    TranscriptAssert {
        /// Whether assertions inspect only the terminal assistant delivery.
        #[serde(default)]
        terminal_only: bool,
        /// Required substrings.
        #[serde(default)]
        contains: Vec<String>,
        /// Alternative required substrings, of which at least one must occur.
        #[serde(default)]
        contains_any: Vec<String>,
        /// Files whose trimmed text must occur.
        #[serde(default)]
        contains_file_trimmed: Vec<String>,
        /// Paths that must be cited in normalized or original spelling.
        #[serde(default)]
        cites_paths: Vec<String>,
        /// JSON file containing an array of paths that must be cited.
        cites_paths_from_json: Option<String>,
        /// JSON array values that must occur in the transcript.
        #[serde(default)]
        contains_json_values: Vec<JsonTranscriptValueSource>,
        /// Paths derived from JSON array values that must be cited.
        #[serde(default)]
        cites_json_paths: Vec<JsonTranscriptPathSource>,
    },
    /// Verifies successful command receipts and captures later variables.
    ToolReceiptAssert {
        /// Named command receipt requirements.
        #[serde(default)]
        receipts: Vec<ReceiptRequirement>,
        /// Receipt names that must occur in this order.
        #[serde(default)]
        order: Vec<String>,
        /// Command substrings prohibited in successful or failed shell receipts.
        #[serde(default)]
        forbidden_commands: Vec<String>,
    },
    /// Verifies a single turn-zero dispatch batch.
    TurnZeroDispatches {
        /// Required task agent type.
        agent_type: String,
        /// Static assignment identities.
        #[serde(default)]
        static_assignments: Vec<String>,
        /// File-search check supplying assignment paths.
        from_file_search: Option<(String, String)>,
        /// JSON file fields supplying assignment paths.
        #[serde(default)]
        from_manifest_outputs: Vec<String>,
        /// Manifest entries that identify worker output directories.
        #[serde(default)]
        from_manifest_paths: Vec<ManifestAssignmentSource>,
    },
    /// Applies Git repository-state assertions.
    GitAssert {
        /// Repository path.
        repo: String,
        /// Expected `HEAD`.
        head_equals: Option<String>,
        /// Expected changed files between two revisions.
        changed_files_between: Option<(String, String, Vec<String>)>,
        /// Expected diff bytes from a file.
        diff_equals_file: Option<String>,
        /// Expected diff bytes for two revisions from a file.
        diff_between_equals_file: Option<(String, String, String)>,
    },
}

/// One JSON Pointer predicate over a document.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct JsonAssertion {
    /// JSON Pointer into the document.
    pub pointer: String,
    /// Exact expected value.
    pub equals: Option<Value>,
    /// Value that must differ.
    pub not_equals: Option<Value>,
    /// Set of accepted values.
    pub in_set: Option<Vec<Value>>,
    /// Whether the selected value must be non-empty.
    pub non_empty: Option<bool>,
    /// Expected array or string length.
    pub len_equals: Option<usize>,
    /// Minimum array, object, or string length.
    pub min_len: Option<usize>,
    /// Expected normalized path.
    pub path_equals: Option<String>,
    /// Expected file-identical path.
    pub same_file: Option<String>,
    /// Expected containing directory.
    pub within_dir: Option<String>,
    /// File whose SHA-256 must equal the selected string.
    pub sha256_of_file: Option<String>,
    /// Substring required in the selected string.
    pub contains: Option<String>,
    /// Substring forbidden in the selected string.
    pub not_contains: Option<String>,
}

/// Exact fields expected for an item identified by a key.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct CollectionFieldSet {
    /// Field containing the item identity.
    pub key: String,
    /// Expected identity value.
    pub value: Value,
    /// Exact field names expected on the matching item.
    #[serde(default)]
    pub fields: Vec<String>,
    /// Additional field-name rules conditioned on an existing value.
    #[serde(default)]
    pub conditional_fields: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

/// A conjunction of JSON item field predicates.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct JsonItemPredicate {
    /// Exact values required at field paths.
    #[serde(default)]
    pub equals: BTreeMap<String, Value>,
    /// Values forbidden at field paths.
    #[serde(default)]
    pub not_equals: BTreeMap<String, Value>,
    /// Paths whose value must be non-empty.
    #[serde(default)]
    pub non_empty: Vec<String>,
    /// Required substrings at field paths.
    #[serde(default)]
    pub contains: BTreeMap<String, String>,
    /// Forbidden substrings at field paths.
    #[serde(default)]
    pub not_contains: BTreeMap<String, String>,
    /// Arrays whose values must be equal as unordered sets.
    #[serde(default)]
    pub set_equals: BTreeMap<String, Vec<Value>>,
}

/// A projected subset comparison between a collection and nested file arrays.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct NestedSubsetOfFile {
    /// Pointer selecting the items on the checked document.
    pub item_array_pointer: String,
    /// JSON file containing the expected projected values.
    pub file: String,
    /// Pointer selecting the top-level expected array.
    pub file_array_pointer: String,
    /// Optional pointer selecting a nested array in every expected item.
    pub file_nested_array_pointer: Option<String>,
    /// Object fields included in each projected tuple.
    #[serde(default)]
    pub fields: Vec<String>,
}

/// Compares one collection field as a set with a field in another JSON array.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct FieldSetEqualsFile {
    /// Field or pointer selecting values in the checked array.
    pub field: String,
    /// Optional field or pointer selecting values in the expected file.
    pub file_field: Option<String>,
    /// JSON file containing the expected values.
    pub file: String,
    /// Pointer selecting the expected array.
    pub file_array_pointer: String,
}

/// Exact-once coverage required from one integer array.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct UnionIntArrayEqualsRange {
    /// Pointer selecting the integer array in each matched file.
    pub array_pointer: String,
    /// Inclusive lower bound.
    pub start: usize,
    /// Inclusive upper bound.
    pub end: usize,
}

/// A JSON array field whose values must occur in the transcript.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct JsonTranscriptValueSource {
    /// JSON document to inspect.
    pub path: String,
    /// Pointer selecting the array.
    pub array_pointer: String,
    /// Pointer relative to each item selecting the scalar.
    pub value_pointer: String,
}

/// A transcript path derived from a value in a JSON array.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct JsonTranscriptPathSource {
    /// JSON document to inspect.
    pub path: String,
    /// Pointer selecting the array.
    pub array_pointer: String,
    /// Pointer relative to each item selecting the path component.
    pub value_pointer: String,
    /// Prefix prepended to every selected value.
    pub prefix: String,
    /// Suffix appended to every selected value.
    pub suffix: String,
}

/// A manifest array that identifies managed-worker output directories.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct ManifestAssignmentSource {
    /// JSON manifest to inspect.
    pub path: String,
    /// Pointer selecting the source array.
    pub array_pointer: String,
    /// Pointer relative to one item selecting its output directory.
    pub output_pointer: String,
    /// Optional predicate selecting only applicable entries.
    pub filter: Option<JsonItemPredicate>,
    /// Suffix appended to the output directory to identify the assignment.
    pub assignment_suffix: String,
}

/// One textual key-value assertion.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum KeyValueAssertion {
    /// Exact field text.
    Equals {
        /// Expected text.
        value: String,
    },
    /// Required field prefix.
    StartsWith {
        /// Required prefix.
        value: String,
    },
    /// Required field substring.
    Contains {
        /// Required substring.
        value: StringOrList,
    },
    /// Field is a forty-character hexadecimal commit.
    #[serde(rename = "contains_40_hex_commit")]
    Contains40HexCommit,
}

/// One string or a list of strings in a textual assertion.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum StringOrList {
    /// One required value.
    One(String),
    /// Multiple required values.
    Many(Vec<String>),
}

/// One named tool receipt requirement.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct ReceiptRequirement {
    /// Stable receipt name used for ordering.
    pub name: String,
    /// Substrings all required in the shell command.
    #[serde(default)]
    pub command_substrings: Vec<String>,
    /// Exact JSON receipt field predicates.
    #[serde(default)]
    pub predicates: BTreeMap<String, Value>,
    /// Whether to search workspace JSON files if no tool result is parseable.
    #[serde(default)]
    pub fallback_workspace_json_scan: bool,
    /// Which matching receipt occurrence to select.
    #[serde(default)]
    pub occurrence: ReceiptOccurrence,
    /// Captured receipt fields injected into later check variables.
    #[serde(default)]
    pub bind_vars: BTreeMap<String, String>,
}

/// Selects the first or last matching receipt.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReceiptOccurrence {
    /// Selects the earliest matching receipt.
    #[default]
    First,
    /// Selects the latest matching receipt.
    Last,
}

const fn default_true() -> bool {
    true
}

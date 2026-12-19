//! Shared state loading, freshness checks, and bounded evidence search.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::iter::once;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf, absolute};
use std::str::from_utf8;

use ohno::AppError;
use same_file::is_same_file;
use serde::de::DeserializeOwned;
use serde_json::{Value, from_slice, json, to_vec_pretty};
use ss_ai_runtime::{
    Clock, DEFAULT_OUTPUT_BUDGET_BYTES, FileTransaction, caused_by, fail, read_bytes,
};

use crate::batch::{ValidatedJournal, validate_classification};
use crate::inventory::contract_profile_digest;
use crate::model::{
    AUDIT_STATE_SCHEMA_VERSION, AssertionSite, AuditState, CLASSIFICATION_SCHEMA_VERSION,
    ClassificationJournal, ContractAuthority, ContractProfile, IndexEntry, IndexedFile, Inventory,
    RUBRIC_VERSION, TestCase,
};
pub(crate) use crate::scan::digest;

/// Bounds each evidence page to a human-reviewable targeted search result.
const MAX_SEARCH_RESULTS: usize = 200;
/// Keeps one multi-query evidence call bounded even when every query returns a full page.
const MAX_SEARCH_QUERIES: usize = 10;
/// Bounds one complete owner-context response while retaining ordinary test bodies.
const MAX_ASSERTION_CONTEXT_BYTES: usize = 128 * 1024;
/// Keeps evidence handles compact while retaining snapshot-bound identity.
const EVIDENCE_SNAPSHOT_PREFIX_CHARACTERS: usize = 12;

/// Searches the immutable line index without loading all evidence into the agent.
pub fn search(
    state_directory: &Path,
    query: &str,
    kind: Option<&str>,
    limit: usize,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    search_many(state_directory, &[query.to_owned()], kind, limit, clock)
}

/// Searches independently bounded queries against one immutable audit snapshot.
pub fn search_many(
    state_directory: &Path,
    queries: &[String],
    kind: Option<&str>,
    limit: usize,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    if queries.is_empty() || queries.len() > MAX_SEARCH_QUERIES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Search requires between 1 and {MAX_SEARCH_QUERIES} queries"),
        ));
    }
    let limit = NonZeroUsize::new(limit)
        .filter(|limit| limit.get() <= MAX_SEARCH_RESULTS)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Search limit must be between 1 and 200",
            )
        })?;
    if let Some(kind) = kind
        && !matches!(
            kind,
            "documentation" | "publicDeclaration" | "traitImplementation" | "test" | "source"
        )
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unknown evidence kind",
        ));
    }
    let loaded = load(state_directory, clock)?;
    let mut results = Vec::new();
    for query in queries {
        results.push(search_query(
            &loaded.index,
            &loaded.state.snapshot_sha256,
            query,
            kind,
            limit,
        )?);
    }
    let mut output = json!({
        "schemaVersion": 1,
        "auditId": loaded.state.audit_id,
        "snapshotSha256": loaded.state.snapshot_sha256,
        "contentSha256": loaded.state.content_sha256,
        "indexSha256": loaded.state.index_sha256,
        "toolVersion": loaded.state.tool_version,
        "rubricVersion": loaded.state.rubric_version,
        "contractProfileSha256": loaded.state.contract_profile_sha256,
        "results": results,
        "queryCount": queries.len()
    });
    let result_count = output
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Search results are not an array",
            )
        })?
        .len();
    // Later queries are lower priority, matching the previous pop-from-the-end policy.
    // Each match prefix is monotonic in size, so a binary search avoids repeatedly
    // serializing every smaller suffix.
    for index in (0..result_count).rev() {
        if serde_json::to_vec(&output)?.len().saturating_add(1) <= DEFAULT_OUTPUT_BUDGET_BYTES {
            break;
        }
        let result = output
            .get("results")
            .and_then(Value::as_array)
            .and_then(|results| results.get(index))
            .and_then(Value::as_object)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Search result is not an object",
                )
            })?;
        let original = result
            .get("matches")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Search result matches are not an array",
                )
            })?
            .clone();
        let original_truncated = result
            .get("truncated")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Search result truncated flag is not a boolean",
                )
            })?;
        if original.is_empty() {
            continue;
        }
        let mut low = 1;
        let mut high = original.len();
        let mut fitting = 1;
        while low <= high {
            let middle = low.saturating_add(high.saturating_sub(low).div_ceil(2));
            let matches = output
                .get_mut("results")
                .and_then(Value::as_array_mut)
                .and_then(|results| results.get_mut(index))
                .and_then(|result| result.get_mut("matches"))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Search result matches are not an array",
                    )
                })?;
            matches.clone_from(&original.get(..middle).unwrap_or_default().to_vec());
            output
                .get_mut("results")
                .and_then(Value::as_array_mut)
                .and_then(|results| results.get_mut(index))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Search result is not an object",
                    )
                })?
                .insert(
                    "truncated".to_owned(),
                    Value::Bool(original_truncated || middle < original.len()),
                );
            if serde_json::to_vec(&output)?.len().saturating_add(1) <= DEFAULT_OUTPUT_BUDGET_BYTES {
                fitting = middle;
                low = middle.saturating_add(1);
            } else {
                high = middle.saturating_sub(1);
            }
        }
        let matches = output
            .get_mut("results")
            .and_then(Value::as_array_mut)
            .and_then(|results| results.get_mut(index))
            .and_then(|result| result.get_mut("matches"))
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Search result matches are not an array",
                )
            })?;
        matches.clone_from(&original.get(..fitting).unwrap_or_default().to_vec());
        output
            .get_mut("results")
            .and_then(Value::as_array_mut)
            .and_then(|results| results.get_mut(index))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Search result is not an object",
                )
            })?
            .insert(
                "truncated".to_owned(),
                Value::Bool(original_truncated || fitting < original.len()),
            );
    }
    Ok(output.to_string())
}

/// Returns one assertion card with its complete bounded enclosing owner source.
pub fn inspect_assertion(
    state_directory: &Path,
    assertion_id: &str,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let loaded = load_fresh(state_directory, clock)?;
    let assertion = loaded
        .inventory
        .assertions
        .iter()
        .find(|assertion| assertion.id == assertion_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Unknown assertion '{assertion_id}'"),
            )
        })?;
    let containing_test = assertion
        .containing_test_id
        .as_deref()
        .and_then(|id| loaded.inventory.tests.iter().find(|test| test.id == id));
    let source = source_text(&loaded.inventory, &assertion.path)?;
    let lines = source.lines().collect::<Vec<_>>();
    let start = assertion.owner_line.get();
    let end = assertion.owner_end_line.min(lines.len());
    let owner_text = lines
        .get(start.saturating_sub(1)..end)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Assertion '{assertion_id}' has an invalid owner range"),
            )
        })?
        .join("\n");
    if owner_text.len() > MAX_ASSERTION_CONTEXT_BYTES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Assertion '{assertion_id}' owner context exceeds the bounded response size"),
        ));
    }
    let nested_assertions = loaded
        .inventory
        .assertions
        .iter()
        .filter(|candidate| {
            candidate.path == assertion.path
                && candidate.owner_line == assertion.owner_line
                && candidate.owner_end_line == assertion.owner_end_line
        })
        .map(|candidate| candidate.id.as_str())
        .collect::<Vec<_>>();
    let binding_candidates = lines
        .iter()
        .enumerate()
        .skip(start.saturating_sub(1))
        .take(end.saturating_sub(start).saturating_add(1))
        .filter(|(_, line)| {
            let line = line.trim_start();
            line.starts_with("let ")
                || line.starts_with("const ")
                || line.contains(".get_or_insert")
                || line.contains(" = ")
        })
        .map(|(offset, line)| {
            json!({
                "line": offset.saturating_add(1),
                "source": line,
            })
        })
        .collect::<Vec<_>>();
    let terms = identifier_terms(&assertion.expression);
    // This is a deliberately small navigation hint list rather than resolved
    // symbol evidence. The budget prevents broad substring matches from
    // consuming the result before a reviewer can inspect more targeted search
    // terms; short public names may require that targeted search.
    let related_evidence_candidates = loaded
        .index
        .iter()
        .filter(|entry| {
            entry.path != assertion.path || entry.line.get() < start || entry.line.get() > end
        })
        .filter(|entry| {
            let excerpt = entry.excerpt.to_ascii_lowercase();
            terms.iter().any(|term| excerpt.contains(term))
        })
        .take(24)
        .map(|entry| {
            json!({
                "path": entry.path,
                "line": entry.line,
                "endLine": entry.end_line,
                "owner": entry.owner,
                "sourceRole": entry.source_role,
                "excerpt": entry.excerpt,
                "status": "candidate"
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "schemaVersion": 1,
        "auditId": loaded.state.audit_id,
        "snapshotSha256": loaded.state.snapshot_sha256,
        "contentSha256": loaded.state.content_sha256,
        "indexSha256": loaded.state.index_sha256,
        "toolVersion": loaded.state.tool_version,
        "rubricVersion": loaded.state.rubric_version,
        "contractProfileSha256": loaded.state.contract_profile_sha256,
        "assertion": assertion,
        "containingTest": containing_test,
        "owner": {
            "path": assertion.path,
            "line": assertion.owner_line,
            "endLine": assertion.owner_end_line,
            "source": owner_text
        },
        "nestedAssertionIds": nested_assertions,
        "bindingCandidates": binding_candidates,
        "relatedEvidenceCandidates": related_evidence_candidates
    })
    .to_string())
}

/// Extracts conservative lexical hints without claiming symbol resolution.
fn identifier_terms(expression: &str) -> Vec<String> {
    let mut current = String::new();
    let mut terms = Vec::new();
    for character in expression.chars().chain(once(' ')) {
        if character.is_ascii_alphanumeric() || character == '_' {
            current.push(character);
        } else if !current.is_empty() {
            let lower = current.to_ascii_lowercase();
            // A four-byte minimum and the assertion-term denylist are pragmatic
            // filters for broad substring noise. They intentionally omit short
            // public names, so callers must use a targeted query for those.
            if lower.len() >= 4
                && !matches!(
                    lower.as_str(),
                    "assert"
                        | "expect"
                        | "unwrap"
                        | "matches"
                        | "result"
                        | "value"
                        | "true"
                        | "false"
                )
            {
                terms.push(lower);
            }
            current.clear();
        }
    }
    terms.sort();
    terms.dedup();
    terms
}

/// Executes one bounded AND-term query against the already validated index.
fn search_query(
    index: &[IndexEntry],
    snapshot_sha256: &str,
    query: &str,
    kind: Option<&str>,
    limit: NonZeroUsize,
) -> Result<Value, AppError> {
    if query.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Search query must not be empty",
        ));
    }
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|term| !term.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut haystack = String::new();
    for (offset, entry) in index.iter().enumerate() {
        if kind.is_some_and(|kind| entry.kind != kind) {
            continue;
        }
        haystack.clear();
        haystack.push_str(&entry.path);
        haystack.push(' ');
        haystack.push_str(&entry.text);
        haystack.make_ascii_lowercase();
        if terms.iter().all(|term| haystack.contains(term)) {
            if matches.len() == limit.get() {
                truncated = true;
                break;
            }
            matches.push(json!({
                "evidenceHandle": evidence_handle(snapshot_sha256, offset),
                "path": entry.path,
                "line": entry.line,
                "endLine": entry.end_line,
                "language": entry.language,
                "kind": entry.kind,
                "owner": entry.owner,
                "sourceRole": entry.source_role,
                "excerpt": entry.excerpt,
                "previewTruncated": entry.preview_truncated,
                "repositoryRevision": entry.repository_revision,
                "fileSha256": entry.file_sha256
            }));
        }
    }
    Ok(json!({
        "query": query,
        "kind": kind,
        "matches": matches,
        "truncated": truncated
    }))
}

/// Returns exact snapshot evidence without exposing an arbitrary repository read.
pub fn inspect_evidence(
    state_directory: &Path,
    evidence_handle: &str,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let loaded = load(state_directory, clock)?;
    let offset = evidence_index(&loaded.state.snapshot_sha256, &loaded.index)
        .get(evidence_handle)
        .copied()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Evidence handle '{evidence_handle}' is not bound to this audit snapshot"),
            )
        })?;
    let entry = loaded.index.get(offset).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Evidence handle '{evidence_handle}' has no indexed range"),
        )
    })?;
    Ok(json!({
        "schemaVersion": 1,
        "auditId": loaded.state.audit_id,
        "snapshotSha256": loaded.state.snapshot_sha256,
        "contractProfileSha256": loaded.state.contract_profile_sha256,
        "evidenceHandle": evidence_handle,
        "path": entry.path,
        "line": entry.line,
        "endLine": entry.end_line,
        "language": entry.language,
        "kind": entry.kind,
        "owner": entry.owner,
        "sourceRole": entry.source_role,
        "text": entry.text,
        "preview": entry.excerpt,
        "previewTruncated": entry.preview_truncated,
        "repositoryRevision": entry.repository_revision,
        "fileSha256": entry.file_sha256
    })
    .to_string())
}

/// Builds the same compact, snapshot-bound evidence reference for search and submit.
pub(crate) fn evidence_handle(snapshot_sha256: &str, offset: usize) -> String {
    let prefix = snapshot_sha256
        .get(..EVIDENCE_SNAPSHOT_PREFIX_CHARACTERS)
        .unwrap_or(snapshot_sha256);
    format!("E{prefix}-{}", offset.saturating_add(1))
}

/// Resolves handles to exact index positions without trusting caller-provided paths.
pub(crate) fn evidence_index(
    snapshot_sha256: &str,
    index: &[IndexEntry],
) -> BTreeMap<String, usize> {
    index
        .iter()
        .enumerate()
        .map(|(offset, _)| (evidence_handle(snapshot_sha256, offset), offset))
        .collect()
}

/// Validated, consistently loaded state shared by batch and report operations.
pub(crate) struct LoadedState {
    pub(crate) state: AuditState,
    pub(crate) inventory: Inventory,
    pub(crate) index: Vec<IndexEntry>,
    pub(crate) journal: ValidatedJournal,
}

/// Loads current-schema state without rehashing audited source files.
pub(crate) fn load(state_directory: &Path, clock: &dyn Clock) -> Result<LoadedState, AppError> {
    let state: AuditState = read_json(&state_directory.join("audit-state.json"), clock)?;
    require_audit_version(state.schema_version, "audit state")?;
    if state.tool_version != env!("CARGO_PKG_VERSION") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Audit state tool version '{}' does not match the running utility '{}'",
                state.tool_version,
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    if state.rubric_version != RUBRIC_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Audit state rubric version '{}' does not match the running rubric '{}'",
                state.rubric_version, RUBRIC_VERSION
            ),
        ));
    }
    let inventory_bytes = require_bytes(&state_directory.join("inventory.json"), clock)?;
    if digest(&inventory_bytes) != state.snapshot_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory does not match the audit snapshot",
        ));
    }
    let inventory: Inventory = parse_json(&inventory_bytes, "inventory")?;
    require_audit_version(inventory.schema_version, "inventory")?;
    if inventory.audit_id != state.audit_id
        || inventory.repository_root != state.repository_root
        || inventory.repository_revision != state.repository_revision
        || inventory.revision_kind != state.revision_kind
        || inventory.scope_paths != state.scope_paths
        || inventory.tool_version != state.tool_version
        || inventory.rubric_version != state.rubric_version
        || inventory.content_sha256 != state.content_sha256
        || contract_profile_digest(inventory.contract_profile.as_ref())?
            != state.contract_profile_sha256
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory identity does not match the audit state",
        ));
    }
    if inventory.denominator_test_count() != state.test_count
        || inventory.assertions.len() != state.assertion_count
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory counts do not match the audit state",
        ));
    }
    validate_inventory(&inventory)?;

    let index_bytes = require_bytes(&state_directory.join("search-index.jsonl"), clock)?;
    if digest(&index_bytes) != state.index_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Search index does not match the audit snapshot",
        ));
    }
    let index = parse_index(&index_bytes)?;
    validate_index(&inventory, &index)?;

    let journal: ClassificationJournal =
        match read_bytes(&state_directory.join("classifications.json"), clock)? {
            Some(bytes) => parse_json(&bytes, "classification journal")?,
            None => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Classification journal is missing",
                ));
            }
        };
    let journal = ValidatedJournal::from_persisted(journal, &state, &inventory, &index)?;

    Ok(LoadedState {
        state,
        inventory,
        index,
        journal,
    })
}

/// Loads state and verifies that every source still matches the immutable snapshot.
pub(crate) fn load_fresh(
    state_directory: &Path,
    clock: &dyn Clock,
) -> Result<LoadedState, AppError> {
    let loaded = load(state_directory, clock)?;
    validate_source_snapshot(&loaded.inventory, &loaded.state.repository_root)?;
    Ok(loaded)
}

/// Reads and validates a complete JSON record at an exact state path.
pub(crate) fn read_json<T: DeserializeOwned>(
    path: &Path,
    clock: &dyn Clock,
) -> Result<T, AppError> {
    let bytes = require_bytes(path, clock)?;
    parse_json(&bytes, path.to_string_lossy().as_ref())
}

/// Reads a required complete file without accepting a missing state as empty.
pub(crate) fn require_bytes(path: &Path, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Required audit file is missing: {}", path.display()),
        )
    })
}

/// Parses one strict record and reports its exact logical role on failure.
pub(crate) fn parse_json<T: DeserializeOwned>(bytes: &[u8], role: &str) -> Result<T, AppError> {
    from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Cannot parse {role}"),
            error,
        )
        .into()
    })
}

/// Rejects records from a utility version this implementation cannot interpret.
pub(crate) fn require_version(version: u32, role: &str) -> Result<(), AppError> {
    if version != 1 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Unsupported {role} schema version {version}"),
        ));
    }
    Ok(())
}

/// Rejects semantic records from another classification grammar.
pub(crate) fn require_classification_version(version: u32, role: &str) -> Result<(), AppError> {
    if version != CLASSIFICATION_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Unsupported {role} schema version {version}"),
        ));
    }
    Ok(())
}

/// Rejects audit-state records from another inventory-correction contract.
pub(crate) fn require_audit_version(version: u32, role: &str) -> Result<(), AppError> {
    if version != AUDIT_STATE_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Unsupported {role} schema version {version}"),
        ));
    }
    Ok(())
}

/// Atomically publishes one complete JSON record while retaining its sibling lock.
pub(crate) fn write_json<T: serde::Serialize>(
    path: &Path,
    value: &T,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let bytes = to_vec_pretty(value)?;
    let transaction = FileTransaction::open(path, clock)?;
    transaction.write_bytes(&bytes)?;
    Ok(())
}

/// Atomically publishes exact bytes after the caller has completed validation.
pub(crate) fn write_bytes(path: &Path, bytes: &[u8], clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    transaction.write_bytes(bytes)?;
    Ok(())
}

/// Resolves an output path without creating anything before destination checks.
pub(crate) fn resolve_output_path(path: &Path) -> Result<PathBuf, AppError> {
    let absolute = absolute(path)?;
    output_path_text(&absolute)?;
    let name = absolute.file_name().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Output path requires a file name",
        )
    })?;
    let parent = absolute.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Output path requires a parent directory",
        )
    })?;
    let resolved = resolve_directory(parent)?.join(name);
    output_path_text(&resolved)?;
    Ok(resolved)
}

/// Resolves existing directories through aliases and projects missing children.
fn resolve_directory(path: &Path) -> Result<PathBuf, AppError> {
    match fs::canonicalize(path) {
        Ok(path) => return Ok(path),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve output directory",
        )
    })?;
    let mut resolved = resolve_directory(parent)?;
    match path.components().next_back() {
        Some(Component::ParentDir) => {
            _ = resolved.pop();
        }
        Some(Component::Normal(name)) => resolved.push(name),
        _ => {}
    }
    Ok(resolved)
}

/// Prepares a destination only after its effective path is representable.
pub(crate) fn output_path(path: &Path) -> Result<PathBuf, AppError> {
    let output = resolve_output_path(path)?;
    create_output_parent(&output)?;
    Ok(output)
}

/// Creates the parent of an already checked artifact path.
pub(crate) fn create_output_parent(path: &Path) -> Result<(), AppError> {
    let parent = path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Output path requires a parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    Ok(())
}

/// Returns the exact spelling used by receipts; JSON paths cannot be lossy.
pub(crate) fn output_path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Audit output path must be UTF-8",
        )
    })
}

/// Keeps existing generation paths untouched, even if a link there is dangling.
pub(crate) fn path_is_vacant(path: &Path) -> Result<bool, AppError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

/// Rejects destinations that would replace or mutate an audited source through an alias.
pub(crate) fn reject_source_alias(path: &Path, inventory: &Inventory) -> Result<(), AppError> {
    if !path.try_exists()? {
        return Ok(());
    }
    for file in &inventory.files {
        if is_same_file(path, Path::new(&inventory.repository_root).join(&file.path))? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Output path aliases audited source '{}'", file.path),
            ));
        }
    }
    Ok(())
}

/// Prevents an assertion export from replacing canonical audit state.
pub(crate) fn reject_state_destination(
    requested: &Path,
    path: &Path,
    state_directory: &Path,
) -> Result<(), AppError> {
    let requested = absolute(requested)?;
    let requested_state = absolute(state_directory)?;
    let state_directory = fs::canonicalize(state_directory)?;
    let resolved_reports = resolve_directory(&state_directory.join("reports"))?;
    // Reserve all ASCII case variants across platforms, including before the
    // first publication when filesystem identity cannot be checked.
    let in_reports = |path: &Path, state: &Path| {
        path.strip_prefix(state).is_ok_and(|tail| {
            tail.components()
                .next()
                .is_some_and(|component| component.as_os_str().eq_ignore_ascii_case("reports"))
        })
    };
    if in_reports(&requested, &requested_state)
        || in_reports(path, &state_directory)
        || path.starts_with(&resolved_reports)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Batch output cannot target the report publication area",
        ));
    }
    for name in [
        "audit-state.json",
        "inventory.json",
        "search-index.jsonl",
        "classifications.json",
    ] {
        let destination = state_directory.join(name);
        if paths_alias(path, &destination)? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Batch output cannot replace audit state file '{name}'"),
            ));
        }
    }
    Ok(())
}

/// Protects an operation's input files from its prospective output paths.
pub(crate) fn reject_input_alias(output: &Path, inputs: &[&Path]) -> Result<(), AppError> {
    for input in inputs {
        if paths_alias(output, input)? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Batch output aliases input file '{}'", input.display()),
            ));
        }
    }
    Ok(())
}

/// Handles both path spelling and filesystem identity, including hard links.
fn paths_alias(left: &Path, right: &Path) -> Result<bool, AppError> {
    Ok(left == right || (left.try_exists()? && right.try_exists()? && is_same_file(left, right)?))
}

/// Parses the newline-delimited searchable evidence index.
fn parse_index(bytes: &[u8]) -> Result<Vec<IndexEntry>, AppError> {
    let text = from_utf8(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Search index is not UTF-8",
            error,
        )
    })?;
    text.lines()
        .enumerate()
        .map(|(offset, line)| {
            from_slice(line.as_bytes()).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!(
                        "Cannot parse search index line {}",
                        offset.saturating_add(1)
                    ),
                    error,
                )
                .into()
            })
        })
        .collect()
}

/// Ensures citations cannot refer to a line or hash absent from the snapshot.
fn validate_index(inventory: &Inventory, index: &[IndexEntry]) -> Result<(), AppError> {
    let files: BTreeMap<&str, &IndexedFile> = inventory
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    for entry in index {
        let Some(file) = files.get(entry.path.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Search index references unknown file '{}'", entry.path),
            ));
        };
        let hash_matches = file.sha256 == entry.file_sha256;
        let revision_matches = entry.repository_revision == inventory.repository_revision;
        let range_valid = entry.line <= entry.end_line && entry.end_line.get() <= file.line_count;
        if !hash_matches || !revision_matches || !range_valid || entry.source_role.trim().is_empty()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Search index provenance does not match '{}'", entry.path),
            ));
        }
    }
    Ok(())
}

/// Reconciles all persisted IDs, paths, hashes, and source ranges.
pub(crate) fn validate_inventory(inventory: &Inventory) -> Result<(), AppError> {
    let files: BTreeMap<&str, &IndexedFile> = inventory
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    if files.len() != inventory.files.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory repeats a source file",
        ));
    }
    if inventory
        .files
        .iter()
        .any(|file| inventory.selection.is_some() != file.source.is_some())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory source retention does not match its audit mode",
        ));
    }
    let tests: BTreeMap<&str, &TestCase> = inventory
        .tests
        .iter()
        .map(|test| (test.id.as_str(), test))
        .collect();
    if tests.len() != inventory.tests.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory repeats a test ID",
        ));
    }
    for test in &inventory.tests {
        let Some(file) = files.get(test.path.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Test '{}' references an unknown file", test.id),
            ));
        };
        if test.end_line < test.line.get() || test.end_line > file.line_count {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Test '{}' has an invalid source range", test.id),
            ));
        }
    }
    if let Some(selection) = &inventory.selection {
        if !matches!(selection.comparison.as_str(), "exact" | "merge-base")
            || !valid_commit_oid(&selection.base_revision)
            || !valid_commit_oid(&selection.head_revision)
            || selection
                .base_ref
                .as_deref()
                .is_some_and(|reference| reference.trim().is_empty())
            || selection
                .head_ref
                .as_deref()
                .is_some_and(|reference| reference.trim().is_empty())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Diff selection contains an invalid ref or comparison mode",
            ));
        }
        let selected = selection
            .selected_tests
            .iter()
            .map(|test| test.id.as_str())
            .collect::<BTreeSet<_>>();
        let live = inventory
            .tests
            .iter()
            .map(|test| test.id.as_str())
            .collect::<BTreeSet<_>>();
        let selection_matches_revision = selection.head_revision == inventory.repository_revision;
        if !selected.is_subset(&live) || !selection_matches_revision {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Diff selection does not match the live test inventory",
            ));
        }
    }

    let assertions: BTreeMap<&str, &AssertionSite> = inventory
        .assertions
        .iter()
        .map(|assertion| (assertion.id.as_str(), assertion))
        .collect();
    if assertions.len() != inventory.assertions.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inventory repeats an assertion ID",
        ));
    }
    for assertion in &inventory.assertions {
        let Some(file) = files.get(assertion.path.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Assertion '{}' references an unknown file", assertion.id),
            ));
        };
        let assertion_range_valid =
            assertion.line.get() <= assertion.end_line && assertion.end_line <= file.line_count;
        let owner_start_valid = assertion.owner_line <= assertion.line;
        let owner_contains_assertion = assertion.owner_end_line >= assertion.end_line;
        let owner_within_file = assertion.owner_end_line <= file.line_count;
        let owner_range_valid = owner_start_valid && owner_contains_assertion && owner_within_file;
        if !assertion_range_valid
            || !owner_range_valid
            || assertion.expression.trim().is_empty()
            || assertion.file_sha256 != file.sha256
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Assertion '{}' has invalid source provenance", assertion.id),
            ));
        }
        if let Some(test_id) = assertion.containing_test_id.as_deref() {
            let Some(test) = tests.get(test_id) else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Assertion '{}' references an unknown test", assertion.id),
                ));
            };
            if test.path != assertion.path
                || assertion.line < test.line
                || assertion.end_line > test.end_line
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!(
                        "Assertion '{}' is outside its containing test",
                        assertion.id
                    ),
                ));
            }
        }
        for test_id in &assertion.calling_test_ids {
            if !tests.contains_key(test_id.as_str()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Assertion '{}' references an unknown caller", assertion.id),
                ));
            }
        }
        for evidence in assertion
            .caller_evidence
            .iter()
            .chain(&assertion.unresolved_caller_candidates)
        {
            let Some(caller) = tests.get(evidence.test_id.as_str()) else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!(
                        "Assertion '{}' has caller evidence for an unknown test",
                        assertion.id
                    ),
                ));
            };
            let Some(call_file) = files.get(evidence.path.as_str()) else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!(
                        "Assertion '{}' has caller evidence in an unknown file",
                        assertion.id
                    ),
                ));
            };
            let in_caller_range =
                evidence.line >= caller.line && evidence.end_line <= caller.end_line;
            // Pester lifecycle hooks (`BeforeEach`, `BeforeAll`, `AfterEach`, `AfterAll`) are
            // declared as siblings in the same file outside any individual `It` test body.
            let allowed_outside_caller = evidence.kind == "heuristicLifecycleHook";
            let caller_range_valid = evidence.line.get() <= evidence.end_line
                && evidence.end_line <= call_file.line_count
                && (in_caller_range || allowed_outside_caller);
            if caller.path != evidence.path
                || !caller_range_valid
                || evidence.kind.trim().is_empty()
                || evidence.expression.trim().is_empty()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Assertion '{}' has invalid caller provenance", assertion.id),
                ));
            }
        }
    }
    for test in &inventory.tests {
        for assertion_id in test
            .direct_assertion_ids
            .iter()
            .chain(test.shared_assertion_ids.iter())
        {
            if !assertions.contains_key(assertion_id.as_str()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Test '{}' references an unknown assertion", test.id),
                ));
            }
        }
    }
    let mut corrections = BTreeSet::new();
    for correction in &inventory.corrections {
        let Some(file) = files.get(correction.path.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Correction for assertion '{}' references an unknown file",
                    correction.assertion_id
                ),
            ));
        };
        if !corrections.insert(correction.assertion_id.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Inventory repeats correction for assertion '{}'",
                    correction.assertion_id
                ),
            ));
        }
        if assertions.contains_key(correction.assertion_id.as_str())
            || correction.end_line < correction.line.get()
            || correction.end_line > file.line_count
            || correction.expression.trim().is_empty()
            || correction.reason.trim().is_empty()
            || correction.file_sha256 != file.sha256
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Correction for assertion '{}' has invalid source provenance",
                    correction.assertion_id
                ),
            ));
        }
    }
    Ok(())
}

/// Accepts complete SHA-1 or SHA-256 object IDs in persisted Git selections.
fn valid_commit_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Rejects source movement so resumed classifications remain bound to exact lines.
pub(crate) fn validate_source_snapshot(inventory: &Inventory, root: &str) -> Result<(), AppError> {
    let root = Path::new(root);
    for file in &inventory.files {
        let actual = if inventory.selection.is_some() {
            digest(
                file.source
                    .as_deref()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            format!(
                                "Pinned audit is missing immutable source for '{}'",
                                file.path
                            ),
                        )
                    })?
                    .as_bytes(),
            )
        } else {
            let bytes = fs::read(root.join(Path::new(&file.path))).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::StaleState,
                    format!("Cannot reread audited file '{}'", file.path),
                    error,
                )
            })?;
            digest(&bytes)
        };
        if actual != file.sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleState,
                format!("Audited file changed after initialization: {}", file.path),
            ));
        }
    }
    Ok(())
}

/// Returns immutable pinned text or fresh working-tree text at the same boundary.
pub(crate) fn source_text(inventory: &Inventory, path: &str) -> Result<String, AppError> {
    let file = inventory
        .files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Unknown audited source '{path}'"),
            )
        })?;
    if let Some(source) = &file.source {
        return Ok(source.clone());
    }
    fs::read_to_string(Path::new(&inventory.repository_root).join(path)).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::StaleState,
            format!("Cannot read audited source '{path}'"),
            error,
        )
        .into()
    })
}

/// Rejects duplicate or unknown classifications before later commands use them.
pub(crate) fn validate_journal(
    inventory: &Inventory,
    journal: &ClassificationJournal,
    index: &[IndexEntry],
) -> Result<(), AppError> {
    let assertions: BTreeMap<&str, &AssertionSite> = inventory
        .assertions
        .iter()
        .map(|assertion| (assertion.id.as_str(), assertion))
        .collect();
    let tests: BTreeSet<&str> = inventory
        .tests
        .iter()
        .map(|test| test.id.as_str())
        .collect();
    let mut seen = BTreeMap::new();
    for classification in &journal.classifications {
        let Some(assertion) = assertions.get(classification.assertion_id.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Classification references unknown assertion '{}'",
                    classification.assertion_id
                ),
            ));
        };
        if seen
            .insert(classification.assertion_id.clone(), ())
            .is_some()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Classification journal repeats assertion '{}'",
                    classification.assertion_id
                ),
            ));
        }
        validate_classification(
            classification,
            assertion,
            &tests,
            index,
            inventory.contract_profile.as_ref(),
        )?;
    }
    Ok(())
}

/// Resolves one exact authority rule for a citation under the active profile.
pub(crate) fn citation_authority<'a>(
    profile: Option<&'a ContractProfile>,
    entry: &IndexEntry,
) -> Option<&'a ContractAuthority> {
    let profile = profile?;
    profile
        .authorities
        .iter()
        .filter(|rule| {
            profile_path_matches(&entry.path, &rule.path_prefix)
                && (rule.source_roles.is_empty()
                    || rule
                        .source_roles
                        .iter()
                        .any(|role| role == &entry.source_role))
        })
        .max_by_key(|rule| (rule.path_prefix.len(), !rule.source_roles.is_empty()))
}

/// Matches directory prefixes at component boundaries rather than by spelling alone.
pub(crate) fn profile_path_matches(path: &str, prefix: &str) -> bool {
    prefix.ends_with('/') && path.starts_with(prefix)
        || path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Supplies a diagnostic map of state file paths to skill recipes.
pub(crate) fn state_paths(state_directory: &Path) -> Result<Value, AppError> {
    Ok(json!({
        "state": output_path_text(&state_directory.join("audit-state.json"))?,
        "inventory": output_path_text(&state_directory.join("inventory.json"))?,
        "index": output_path_text(&state_directory.join("search-index.jsonl"))?,
        "classifications": output_path_text(&state_directory.join("classifications.json"))?,
    }))
}

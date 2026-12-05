//! Bounded assertion export and strict semantic-classification ingestion.

mod journal;

pub(crate) use journal::ValidatedJournal;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{File, remove_file};
use std::io::Read;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::{Value, json, to_vec_pretty};
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail};

use crate::model::{
    AUDIT_STATE_SCHEMA_VERSION, AssertionSite, AuditState, Batch, BatchAssertion,
    BatchContextEntry, CandidateDisposition, CandidateKind, CandidateRole, Citation,
    ClarificationGroup, Classification, ClassificationBatch, ClassificationKind,
    ClassificationLabel, CompactSubmission, ContractAuthority, ContractProfile,
    DOCUMENTATION_CLARIFICATION_PREFIX, EvidenceStatus, IndexEntry, Inventory,
    PrecedingRejectionObservation, ScanDiagnostic, TestCase, TestPerspective, TestPerspectiveHint,
    TestPerspectiveRecord, is_clarification_request_reason, is_valid_review_reason,
    valid_clarification_group_id,
};
use crate::scan::digest;
use crate::state::{
    LoadedState, citation_authority, create_output_parent, load, load_fresh, output_path_text,
    parse_json, path_is_vacant, reject_input_alias, reject_source_alias, reject_state_destination,
    require_classification_version, resolve_output_path, validate_source_snapshot,
};
use crate::submission::{resolve_submission, validate_exported_batch};

/// Bounds every exported assertion batch and accepted classification batch.
pub(crate) const MAX_BATCH_SIZE: usize = 25;

/// Keeps the serialized workflow transition coupled to an exhaustive state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NextAction {
    Continue,
    Report,
}

impl NextAction {
    /// Converts the internal transition to the stable machine-readable value.
    fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Report => "report",
        }
    }
}
/// Uses the bounded batch policy as the CLI's omitted-count behavior.
pub const DEFAULT_BATCH_SIZE: usize = MAX_BATCH_SIZE;
/// Caps the serialized batch at the reader's input limit.
///
/// The complete JSON page stays bounded even when
/// escaping and repeated context inflate the serialized assertions.
const MAX_BATCH_BYTES: usize = 1024 * 1024;
/// Reserves half of a batch page for metadata and at least one assertion.
pub(crate) const MAX_SERIALIZED_PROFILE_BYTES: usize = 512 * 1024;
/// Caps the registered-clarification-groups summary in batch display files so
/// large repository-wide audits keep display context bounded.
const MAX_REGISTERED_GROUPS_DISPLAY_BYTES: usize = 16 * 1024;
/// Limits how much space a predicate preview can use.
///
/// This preserves useful predicate text while giving each preview only a fraction
/// of the page budget, leaving room for escaped text, metadata and context.
const MAX_EXPRESSION_BYTES: usize = 16 * 1024;
/// Retains nearby source without duplicating complete files in the batch.
const ASSERTION_CONTEXT_RADIUS: usize = 4;
/// Includes the declaration and a small header in each containing-test context.
const TEST_HEADER_LINES: usize = 2;
/// Retains only the nearest prior bindings needed to start semantic classification.
const MAX_PRECEDING_REJECTION_OBSERVATIONS: usize = 8;
/// Bounds perspective hints while callers and subject definitions remain complete in the batch.
const MAX_PERSPECTIVE_HINTS: usize = 128;

/// Exports at most one bounded review batch without consuming resumable state.
///
/// The returned `batchPath` and `displayPath` identify one immutable export.
pub fn next_batch(
    state_directory: &Path,
    output: &Path,
    count: usize,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let count = batch_count(count)?;
    let loaded = load(state_directory, clock)?;
    let batch = build_batch(&loaded, count);
    let registered_groups = registered_clarification_groups(loaded.journal.rows());
    let output = preflight_batch_output(state_directory, output, &loaded.inventory, &[])?;
    Ok(export_batch(batch, &registered_groups, &output, clock)?.to_string())
}

/// Records an idempotent group of validated agent-owned judgments.
pub fn record_batch(
    state_directory: &Path,
    batch_path: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let loaded = load_fresh(state_directory, clock)?;
    let (_, summary) = record_loaded(state_directory, batch_path, clock, &loaded)?;
    Ok(summary.to_string())
}

/// Records one classification batch and exports the next batch in the same process.
pub fn advance(
    state_directory: &Path,
    batch_path: &Path,
    output: &Path,
    count: usize,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let count = batch_count(count)?;
    let loaded = load_fresh(state_directory, clock)?;
    let classification = read_classification_batch_limited(batch_path)?;
    advance_classification(
        state_directory,
        output,
        count,
        clock,
        loaded,
        classification,
        &[batch_path],
    )
}

/// Resolves compact agent rows against the exported batch and accepted journal.
///
/// Submit the fingerprint returned with the batch and retain its exact JSON bytes.
pub fn submit(
    state_directory: &Path,
    batch_path: &Path,
    submission_path: &Path,
    output: &Path,
    count: usize,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let count = batch_count(count)?;
    let loaded = load_fresh(state_directory, clock)?;
    let batch_bytes = read_bounded_json(batch_path, "exported assertion batch")?;
    let batch: Batch = parse_json(&batch_bytes, "exported assertion batch")?;
    let batch = validate_exported_batch(&batch, &loaded)?;
    let submission: CompactSubmission = parse_json(
        &read_bounded_json(submission_path, "compact submission")?,
        "compact submission",
    )?;
    require_classification_version(submission.schema_version, "compact submission")?;
    let expected_fingerprint = digest(&batch_bytes);
    if submission.batch_fingerprint != expected_fingerprint {
        return Err(fail(
            "staleState",
            format!(
                "Compact submission batchFingerprint does not match exported batch '{}'; expected '{}'. Use the batchFingerprint from this exact batch, not another batch or a null placeholder",
                batch_path.display(),
                expected_fingerprint
            ),
        ));
    }
    let classification = resolve_submission(&loaded, batch, submission)?;
    advance_classification(
        state_directory,
        output,
        count,
        clock,
        loaded,
        classification,
        &[batch_path, submission_path],
    )
}

/// Builds the next bounded assertion batch from one already validated state load.
fn build_batch(loaded: &LoadedState, count: NonZeroUsize) -> Batch {
    let completed: BTreeSet<&str> = loaded
        .journal
        .rows()
        .iter()
        .map(|classification| classification.assertion_id.as_str())
        .collect();
    let remaining = loaded
        .inventory
        .assertions
        .iter()
        .filter(|assertion| !completed.contains(assertion.id.as_str()))
        .count();
    let selected = loaded
        .inventory
        .assertions
        .iter()
        .filter(|assertion| !completed.contains(assertion.id.as_str()))
        .take(count.get())
        .map(|assertion| {
            batch_assertion(
                assertion,
                &loaded.inventory.tests,
                &loaded.index,
                &loaded.inventory.diagnostics,
                loaded.inventory.contract_profile.as_ref(),
            )
        })
        .collect::<Vec<_>>();
    Batch {
        schema_version: AUDIT_STATE_SCHEMA_VERSION,
        audit_id: loaded.state.audit_id.clone(),
        snapshot_sha256: loaded.state.snapshot_sha256.clone(),
        content_sha256: loaded.state.content_sha256.clone(),
        index_sha256: loaded.state.index_sha256.clone(),
        tool_version: loaded.state.tool_version.clone(),
        rubric_version: loaded.state.rubric_version.clone(),
        contract_profile_sha256: loaded.state.contract_profile_sha256.clone(),
        contract_profile: loaded.inventory.contract_profile.clone(),
        assertions: selected,
        completed: completed.len(),
        remaining,
    }
}

/// Summarizes one exported batch without repeating its assertion payload.
fn batch_summary(batch: &Batch, output: &str, display: &str, fingerprint: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "batchPath": output,
        "displayPath": display,
        "auditId": batch.audit_id,
        "snapshotSha256": batch.snapshot_sha256,
        "contentSha256": batch.content_sha256,
        "indexSha256": batch.index_sha256,
        "toolVersion": batch.tool_version,
        "rubricVersion": batch.rubric_version,
        "contractProfileSha256": batch.contract_profile_sha256,
        "batchFingerprint": fingerprint,
        "batchCount": batch.assertions.len(),
        "completed": batch.completed,
        "remaining": batch.remaining,
        "nextAction": next_action(batch.remaining).as_str(),
        "directive": batch_directive(batch.remaining),
        "finalResponseAllowed": false
    })
}

/// Publishes an immutable pair and uses its machine record as the commit point.
fn export_batch(
    mut batch: Batch,
    registered_groups: &[&ClarificationGroup],
    output: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    create_output_parent(output)?;
    let bytes = bounded_export(&mut batch)?;
    let fingerprint = digest(&bytes);
    let display_text = compact_batch_display(&batch, registered_groups, &fingerprint);
    for generation in 0..=usize::MAX {
        let output = if generation == 0 {
            output.to_owned()
        } else {
            append_suffix(output, &format!(".{generation}.json"))
        };
        let display = append_suffix(&output, ".txt");
        let output_text = output_path_text(&output)?;
        let display_path = output_path_text(&display)?;
        // Hold both leases through publication. Always taking the machine lock
        // before its suffixed companion also orders overlapping output names.
        let machine = FileTransaction::open(&output, clock)?;
        let companion = FileTransaction::open(&display, clock)?;
        if !path_is_vacant(&output)? || !path_is_vacant(&display)? {
            continue;
        }
        companion.write_bytes(display_text.as_bytes())?;
        // Readers discover the pair through its machine record or the command result.
        if let Err(error) = machine.write_bytes(&bytes) {
            _ = remove_file(&display);
            return Err(error);
        }
        return Ok(batch_summary(
            &batch,
            output_text,
            display_path,
            &fingerprint,
        ));
    }
    Err(fail("io", "No unused batch output generation is available"))
}

/// Adds a suffix without losing information about the caller's filename.
fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Fits the largest initial page into the exact size accepted by the reader.
fn bounded_export(batch: &mut Batch) -> Result<Vec<u8>, AppError> {
    loop {
        let bytes = to_vec_pretty(batch)?;
        if bytes.len() <= MAX_BATCH_BYTES {
            return Ok(bytes);
        }
        if batch.assertions.len() <= 1 {
            return Err(fail(
                "invalidInput",
                "Assertion batch exceeds the bounded input size",
            ));
        }
        _ = batch.assertions.pop();
    }
}

/// Reserves one page's remaining capacity for batch wrapping and assertion data.
pub(crate) fn validate_contract_profile_batch_budget(
    profile: &ContractProfile,
) -> Result<(), AppError> {
    let embedded_profile = to_vec_pretty(&json!({ "contractProfile": profile }))?;
    if embedded_profile.len() > MAX_SERIALIZED_PROFILE_BYTES {
        return Err(fail(
            "invalidInput",
            format!(
                "Contract profile's pretty-printed JSON exceeds the {MAX_SERIALIZED_PROFILE_BYTES}-byte batch budget"
            ),
        ));
    }
    Ok(())
}

/// Protects state and source files before a journal transition is committed.
fn preflight_batch_output(
    state_directory: &Path,
    output: &Path,
    inventory: &Inventory,
    inputs: &[&Path],
) -> Result<PathBuf, AppError> {
    let resolved = resolve_output_path(output)?;
    let display = append_suffix(&resolved, ".txt");
    let requested_display = append_suffix(output, ".txt");
    for (requested, path) in [(output, resolved.as_path()), (&requested_display, &display)] {
        output_path_text(path)?;
        reject_input_alias(path, inputs)?;
        reject_source_alias(path, inventory)?;
        reject_state_destination(requested, path, state_directory)?;
    }
    Ok(resolved)
}

/// Renders only fields needed to judge one bounded assertion batch.
fn compact_batch_display(
    batch: &Batch,
    registered_groups: &[&ClarificationGroup],
    fingerprint: &str,
) -> String {
    let mut output = format!(
        "Audit {} snapshot {} completed {} remaining {}\nbatchFingerprint: {fingerprint}\n",
        batch.audit_id, batch.snapshot_sha256, batch.completed, batch.remaining,
    );
    if let Some(profile) = &batch.contract_profile {
        _ = writeln!(
            output,
            "contract profile: {} | interface: {} | audience: {} | digest: {}",
            profile.name, profile.interface, profile.audience, batch.contract_profile_sha256
        );
        _ = writeln!(output, "  entry points: {}", profile.entry_points.join(","));
        _ = writeln!(
            output,
            "  internal surfaces: {}",
            profile.internal_surfaces.join(",")
        );
        for subject in &profile.subject_scopes {
            _ = writeln!(
                output,
                "  subject {}: governed path={}",
                subject.id, subject.path_prefix
            );
        }
        for rule in &profile.authorities {
            _ = writeln!(
                output,
                "  authority {}: {} | interface={} | purpose={} | documentationScope={:?} | subjects={} | admissible={} | roles={} | authority={} | scope={}",
                rule.id,
                rule.path_prefix,
                rule.interface,
                rule.purpose,
                rule.documentation_scope,
                rule.subject_scope_ids.join(","),
                rule.admissible,
                rule.source_roles.join(","),
                rule.authority,
                rule.scope
            );
        }
        if let Some(help) = &profile.cli_help {
            _ = writeln!(
                output,
                "  CLI help: path={} | command={} | capture={} | build provenance={} | limitations={}",
                help.evidence_path,
                help.command,
                help.capture,
                help.build_provenance,
                help.limitations.join("; ")
            );
        }
        for unresolved in &profile.unresolved {
            _ = writeln!(output, "  unresolved authority: {unresolved}");
        }
    }
    if !registered_groups.is_empty() {
        output.push_str(&format_registered_groups_section(registered_groups));
    }
    for assertion in &batch.assertions {
        let test = assertion
            .test_name
            .as_deref()
            .map_or_else(|| "-".to_owned(), str::to_owned);
        let callers = assertion.assertion.calling_test_ids.join(",");
        _ = writeln!(
            output,
            "{} | {} | {}:{}-{} | test={} | helper={} | callers={}",
            assertion.assertion.id,
            assertion.assertion.kind,
            assertion.assertion.path,
            assertion.assertion.line,
            assertion.assertion.end_line,
            test,
            assertion.assertion.helper_name.as_deref().unwrap_or("-"),
            callers
        );
        _ = writeln!(
            output,
            "  expression: {}",
            assertion.assertion.expression.replace('\n', " ")
        );
        for evidence in &assertion.assertion.caller_evidence {
            _ = writeln!(
                output,
                "  native caller {}: {} {}:{}-{} {}",
                evidence.kind,
                evidence.test_id,
                evidence.path,
                evidence.line,
                evidence.end_line,
                evidence.expression.replace('\n', " ")
            );
        }
        for candidate in &assertion.assertion.unresolved_caller_candidates {
            _ = writeln!(
                output,
                "  unresolved caller candidate: {} {}:{}-{} {}",
                candidate.test_id,
                candidate.path,
                candidate.line,
                candidate.end_line,
                candidate.expression.replace('\n', " ")
            );
        }
        for perspective in &assertion.test_perspective_hints {
            _ = writeln!(
                output,
                "  perspective hint: caller={} | subject={} | perspective={:?} | basis={}",
                perspective.test_id,
                perspective.subject_scope_id,
                perspective.perspective,
                perspective.basis
            );
        }
        if assertion.test_perspective_hints_truncated {
            output.push_str(
                "  perspective hints omitted: select tested subjects explicitly from the complete contractProfile.subjectScopes list\n",
            );
        }
        for entry in &assertion.context {
            _ = writeln!(
                output,
                "  context {}:{}-{} [{}] owner={}: {}",
                entry.path,
                entry.line,
                entry.end_line,
                entry.source_role,
                entry.owner,
                entry.excerpt
            );
        }
        for diagnostic in &assertion.diagnostics {
            _ = writeln!(
                output,
                "  diagnostic {} {}:{} {}",
                diagnostic.kind,
                diagnostic.path,
                diagnostic
                    .line
                    .map(|line| line.to_string())
                    .unwrap_or_default(),
                diagnostic.detail
            );
        }
        if let (Some(disposition), Some(witness)) = (
            assertion.candidate_disposition.as_deref(),
            assertion.candidate_witness.as_deref(),
        ) {
            _ = writeln!(
                output,
                "  candidate role: {}; disposition: {disposition}; witness: {witness}",
                assertion.candidate_role.map_or("-", |role| match role {
                    CandidateRole::Observation => "observation",
                    CandidateRole::FixtureSetup => "fixtureSetup",
                    CandidateRole::FaultInjection => "faultInjection",
                    CandidateRole::Cleanup => "cleanup",
                    CandidateRole::Unresolved => "unresolved",
                })
            );
        }
        for prior in &assertion.preceding_rejection_observations {
            _ = writeln!(
                output,
                "  preceding rejection observation: {}:{}-{} | {}",
                prior.path, prior.line, prior.end_line, prior.excerpt
            );
            output.push_str(
                "    The extraction establishes rejection before this site; do not re-label generic rejection unless this predicate independently distinguishes another rejection fact.\n",
            );
        }
    }
    output
}

/// Adds exact line context and test ownership to each exported source predicate.
fn batch_assertion(
    assertion: &AssertionSite,
    tests: &[TestCase],
    index: &[IndexEntry],
    diagnostics: &[ScanDiagnostic],
    profile: Option<&ContractProfile>,
) -> BatchAssertion {
    let test = assertion
        .containing_test_id
        .as_ref()
        .and_then(|id| tests.iter().find(|test| test.id == *id));
    // Keep both boundaries rather than duplicating the full body of multiline predicates.
    let near = |line: usize, anchor: usize| line.abs_diff(anchor) <= ASSERTION_CONTEXT_RADIUS;
    let context = index
        .iter()
        .filter(|entry| {
            (entry.path == assertion.path
                && (near(entry.line.get(), assertion.line.get())
                    || near(entry.line.get(), assertion.end_line)))
                || test.is_some_and(|test| {
                    entry.path == test.path
                        && (test.line..=test.line.saturating_add(TEST_HEADER_LINES))
                            .contains(&entry.line)
                })
        })
        .map(|entry| BatchContextEntry {
            path: entry.path.clone(),
            line: entry.line,
            end_line: entry.end_line,
            language: entry.language.clone(),
            kind: entry.kind.clone(),
            owner: entry.owner.clone(),
            source_role: entry.source_role.clone(),
            excerpt: entry.excerpt.clone(),
            preview_truncated: entry.preview_truncated,
            repository_revision: entry.repository_revision.clone(),
            file_sha256: entry.file_sha256.clone(),
        })
        .collect();
    let preceding_rejection_observations = test.map_or_else(Vec::new, |test| {
        let mut by_binding = BTreeMap::new();
        for entry in index.iter().filter(|entry| {
            entry.path == assertion.path
                && entry.source_role == "sourceLine"
                && entry.line >= test.line
                && entry.line < assertion.line
        }) {
            if let Some(binding) = rejection_extraction_binding(&entry.text) {
                by_binding.insert(binding, entry);
            }
        }
        let mut observations = by_binding
            .into_iter()
            .filter(|(binding, _)| contains_identifier(&assertion.expression, binding))
            .map(|(_, entry)| PrecedingRejectionObservation {
                path: entry.path.clone(),
                line: entry.line,
                end_line: entry.end_line,
                owner: entry.owner.clone(),
                excerpt: entry.excerpt.clone(),
            })
            .collect::<Vec<_>>();
        observations.sort_by_key(|observation| std::cmp::Reverse(observation.line));
        observations.truncate(MAX_PRECEDING_REJECTION_OBSERVATIONS);
        observations.reverse();
        observations
    });
    let relevant_diagnostics = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.path == assertion.path
                && diagnostic
                    .line
                    .is_some_and(|line| (assertion.line.get()..=assertion.end_line).contains(&line))
        })
        .cloned()
        .collect();
    let mut assertion = assertion.clone();
    if assertion.expression.len() > MAX_EXPRESSION_BYTES {
        let end = assertion
            .expression
            .floor_char_boundary(MAX_EXPRESSION_BYTES);
        assertion.expression.truncate(end);
        assertion
            .expression
            .push_str(" … [see source for full expression]");
    }
    let candidate_kind = assertion.candidate_kind();
    let candidate_role = candidate_kind.as_ref().map(|_| CandidateRole::Unresolved);
    let candidate_disposition = candidate_kind
        .as_ref()
        .map(|_| "includeForReview".to_owned());
    let candidate_witness = candidate_kind.map(|kind| match kind {
        CandidateKind::TraitCallback => {
            "Test-local trait callback: determine whether it deliberately returns an error or panics for the code under test to handle, or independently checks callback arguments or behavior; inspect enclosing catch and downstream observations"
                .to_owned()
        }
        CandidateKind::FallibleValue => {
            "No recognized fixture, lock, pointer, join, or ownership extraction matched this receiver; determine whether it observes an API result"
                .to_owned()
        }
        CandidateKind::UnexpectedBranch => {
            "Determine from local control flow whether this branch deliberately supplies a fault for the code under test to handle or rejects an unexpected production state"
                .to_owned()
        }
    });
    let mut caller_ids = assertion
        .calling_test_ids
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    if let Some(test_id) = assertion.containing_test_id.as_ref() {
        caller_ids.insert(test_id.clone());
    }
    let mut test_perspective_hints = Vec::new();
    let mut test_perspective_hints_truncated = false;
    if let Some(profile) = profile {
        let product = caller_ids
            .len()
            .saturating_mul(profile.subject_scopes.len());
        test_perspective_hints_truncated = product > MAX_PERSPECTIVE_HINTS;
        if test_perspective_hints_truncated {
            caller_ids.clear();
        }
        for subject in &profile.subject_scopes {
            for test_id in &caller_ids {
                let test = tests.iter().find(|test| test.id == *test_id);
                let (perspective, basis) = test.map_or_else(
                    || {
                        (
                            TestPerspective::Unresolved,
                            format!(
                                "Caller '{test_id}' has no native test-location context for subject '{}'",
                                subject.id
                            ),
                        )
                    },
                    |test| native_perspective_hint(test, subject.path_prefix.as_str()),
                );
                test_perspective_hints.push(TestPerspectiveHint {
                    test_id: test_id.clone(),
                    subject_scope_id: subject.id.clone(),
                    perspective,
                    basis,
                });
            }
        }
    }
    test_perspective_hints.sort_by(|left, right| {
        (&left.test_id, &left.subject_scope_id).cmp(&(&right.test_id, &right.subject_scope_id))
    });
    BatchAssertion {
        assertion,
        test_name: test.map(|test| test.name.clone()),
        test_path: test.map(|test| test.path.clone()),
        test_line: test.map(|test| test.line),
        context,
        diagnostics: relevant_diagnostics,
        candidate_role,
        candidate_disposition,
        candidate_witness,
        test_perspective_hints,
        test_perspective_hints_truncated,
        preceding_rejection_observations,
    }
}

/// Uses platform test locations as a hint while preserving semantic uncertainty.
fn native_perspective_hint(
    test: &TestCase,
    subject_path_prefix: &str,
) -> (TestPerspective, String) {
    let subject_path_prefix = subject_path_prefix.trim_end_matches('/');
    let relative = if subject_path_prefix == "." {
        Some(test.path.as_str())
    } else {
        test.path
            .strip_prefix(subject_path_prefix)
            .and_then(|path| {
                if path.is_empty() {
                    Some(path)
                } else {
                    path.strip_prefix('/')
                }
            })
    };
    let Some(relative) = relative.filter(|path| !path.is_empty()) else {
        return (
            TestPerspective::Unresolved,
            format!(
                "Caller {} is outside governed subject root '{subject_path_prefix}'",
                test.id
            ),
        );
    };
    if test.language == "rust" {
        let in_subject_source = relative.starts_with("src/")
            || relative == "src"
            || (test.kind == "compileTime" && relative.starts_with("src/"));
        if in_subject_source {
            return (
                TestPerspective::Internal,
                format!(
                    "Rust source-tree test location '{}' conventionally accesses the governed subject as a unit test",
                    test.path
                ),
            );
        }
        if relative.starts_with("tests/") || relative.starts_with("benches/") {
            return (
                TestPerspective::External,
                format!(
                    "Rust separate test location '{}' conventionally consumes the governed subject externally",
                    test.path
                ),
            );
        }
    }
    (
        TestPerspective::Unresolved,
        format!(
            "Caller path '{}' does not provide an unambiguous platform convention relative to governed subject root '{subject_path_prefix}'",
            test.path
        ),
    )
}

/// Finds the simple local name for a preceding rejection extraction line.
fn rejection_extraction_binding(text: &str) -> Option<String> {
    let line = text.trim_start();
    if !line.contains(".unwrap_err(") && !line.contains(".expect_err(") {
        return None;
    }
    let binding = line.strip_prefix("let ")?.split_once('=')?.0.trim();
    let binding = binding.strip_prefix("mut ").unwrap_or(binding);
    let identifier = binding.split(':').next().map(str::trim).filter(|value| {
        !value.is_empty()
            && value
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
    })?;
    Some(identifier.to_owned())
}

/// Treats an identifier in source text as a token rather than a substring.
fn contains_identifier(text: &str, identifier: &str) -> bool {
    text.match_indices(identifier).any(|(offset, matched)| {
        let before = text
            .get(..offset)
            .and_then(|prefix| prefix.chars().next_back());
        let after = text
            .get(offset.saturating_add(matched.len())..)
            .and_then(|suffix| suffix.chars().next());
        before.is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_')
            && after.is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_')
    })
}

/// Applies the shared record-and-export sequence to one canonical batch.
///
/// The journal write commits the classifications even if export later fails.
fn advance_classification(
    state_directory: &Path,
    output: &Path,
    count: NonZeroUsize,
    clock: &dyn Clock,
    loaded: LoadedState,
    classification: ClassificationBatch,
    inputs: &[&Path],
) -> Result<String, AppError> {
    let output = preflight_batch_output(state_directory, output, &loaded.inventory, inputs)?;
    create_output_parent(&output)?;
    let (journal, recorded) =
        record_classification(state_directory, classification, clock, &loaded)?;
    let mut advanced = loaded;
    advanced.journal = journal;
    let batch = build_batch(&advanced, count);
    let registered_groups = registered_clarification_groups(advanced.journal.rows());
    let next_action = next_action(batch.remaining);
    let next = export_batch(batch, &registered_groups, &output, clock)?;
    Ok(json!({
        "schemaVersion": 1,
        "record": recorded,
        "nextBatch": next,
        "nextAction": next_action.as_str(),
        "directive": transition_directive(next_action),
        "finalResponseAllowed": false
    })
    .to_string())
}

/// Records one strict classification batch from an already fresh state load.
fn record_loaded(
    state_directory: &Path,
    batch_path: &Path,
    clock: &dyn Clock,
    loaded: &LoadedState,
) -> Result<(ValidatedJournal, Value), AppError> {
    let batch = read_classification_batch_limited(batch_path)?;
    record_classification(state_directory, batch, clock, loaded)
}

/// Reads and bounds one canonical low-level classification batch.
fn read_classification_batch_limited(path: &Path) -> Result<ClassificationBatch, AppError> {
    parse_json(
        &read_bounded_json(path, "classification batch")?,
        "classification batch",
    )
}

/// Reads one agent input with a stable safety ceiling and actionable path.
fn read_bounded_json(path: &Path, role: &str) -> Result<Vec<u8>, AppError> {
    let inspect_error = |error| {
        caused_by(
            "invalidInput",
            format!("Cannot inspect {role} '{}'", path.display()),
            error,
        )
    };
    let read_error = |error| {
        caused_by(
            "invalidInput",
            format!("Cannot read {role} '{}'", path.display()),
            error,
        )
    };
    let not_regular = || {
        fail(
            "invalidInput",
            format!("{role} '{}' must be a regular file", path.display()),
        )
    };
    // Do not open a known nonregular file: opening a FIFO could block.
    if !path.metadata().map_err(inspect_error)?.is_file() {
        return Err(not_regular());
    }
    let file = File::open(path).map_err(read_error)?;
    if !file.metadata().map_err(inspect_error)?.is_file() {
        return Err(not_regular());
    }
    let mut bytes = Vec::new();
    // Detect overflow rather than accepting a valid JSON prefix of a larger input.
    file.take(u64::try_from(MAX_BATCH_BYTES)?.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() > MAX_BATCH_BYTES {
        return Err(fail(
            "invalidInput",
            format!("{role} '{}' exceeds the bounded input size", path.display()),
        ));
    }
    Ok(bytes)
}

/// Validates and atomically records one already parsed classification batch.
fn record_classification(
    state_directory: &Path,
    batch: ClassificationBatch,
    clock: &dyn Clock,
    loaded: &LoadedState,
) -> Result<(ValidatedJournal, Value), AppError> {
    let classification_path = resolve_output_path(&state_directory.join("classifications.json"))?;
    let classification_path_text = output_path_text(&classification_path)?;
    let transaction = FileTransaction::open(&classification_path, clock)?;
    let Some(journal_bytes) = transaction.read_bytes()? else {
        return Err(fail("invalidState", "Classification journal is missing"));
    };
    let mut journal = ValidatedJournal::from_persisted(
        parse_json(&journal_bytes, "classification journal")?,
        &loaded.state,
        &loaded.inventory,
        &loaded.index,
    )?;
    let (added, unchanged) = accept_batch(
        &mut journal,
        batch,
        &loaded.state,
        &loaded.inventory,
        &loaded.index,
    )?;
    validate_source_snapshot(&loaded.inventory, &loaded.state.repository_root)?;
    transaction.write_bytes(&to_vec_pretty(&journal.0)?)?;
    let remaining = loaded
        .inventory
        .assertions
        .len()
        .saturating_sub(journal.rows().len());
    let summary = json!({
        "schemaVersion": 1,
        "classificationPath": classification_path_text,
        "added": added,
        "unchanged": unchanged,
        "completed": journal.rows().len(),
        "remaining": remaining,
        "nextAction": next_action(remaining).as_str(),
        "directive": record_directive(remaining),
        "finalResponseAllowed": false
    });
    Ok((journal, summary))
}

/// Applies an entire validated batch, or leaves the existing judgments unchanged.
fn accept_batch(
    journal: &mut ValidatedJournal,
    batch: ClassificationBatch,
    state: &AuditState,
    inventory: &Inventory,
    index: &[IndexEntry],
) -> Result<(Vec<String>, Vec<String>), AppError> {
    require_classification_version(batch.schema_version, "classification batch")?;
    if batch.audit_id != state.audit_id {
        return Err(fail(
            "staleState",
            "Classification batch belongs to a different audit",
        ));
    }
    if batch.snapshot_sha256 != state.snapshot_sha256 {
        return Err(fail(
            "staleState",
            "Classification batch does not match the snapshot digest",
        ));
    }
    if batch.assertions.is_empty() || batch.assertions.len() > MAX_BATCH_SIZE {
        return Err(fail(
            "invalidInput",
            "Classification batch must contain between 1 and 25 assertions",
        ));
    }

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
    let existing: BTreeMap<&str, &Classification> = journal
        .rows()
        .iter()
        .map(|classification| (classification.assertion_id.as_str(), classification))
        .collect();
    let mut incoming = BTreeSet::new();
    let mut added = Vec::new();
    let mut unchanged = Vec::new();
    let mut pending = Vec::new();
    let mut group_meanings = clarification_group_meanings(journal.rows())?;

    for classification in batch.assertions {
        let assertion = assertions
            .get(classification.assertion_id.as_str())
            .copied()
            .ok_or_else(|| {
                fail(
                    "invalidInput",
                    format!(
                        "Batch references unknown assertion '{}'",
                        classification.assertion_id
                    ),
                )
            })?;
        if !incoming.insert(classification.assertion_id.clone()) {
            return Err(fail(
                "invalidInput",
                format!(
                    "Classification batch repeats assertion '{}'",
                    classification.assertion_id
                ),
            ));
        }
        validate_classification(
            &classification,
            assertion,
            &tests,
            index,
            inventory.contract_profile.as_ref(),
        )?;
        validate_clarification_group_consistency(&classification, &mut group_meanings)?;
        if let Some(previous) = existing.get(classification.assertion_id.as_str()) {
            if *previous != &classification {
                return Err(fail(
                    "invalidState",
                    format!(
                        "Assertion '{}' already has a different classification",
                        classification.assertion_id
                    ),
                ));
            }
            unchanged.push(classification.assertion_id);
        } else {
            added.push(classification.assertion_id.clone());
            pending.push(classification);
        }
    }
    journal.0.classifications.extend(pending);
    journal
        .0
        .classifications
        .sort_by(|left, right| left.assertion_id.cmp(&right.assertion_id));
    Ok((added, unchanged))
}

/// Checks the externally supplied export maximum once.
fn batch_count(count: usize) -> Result<NonZeroUsize, AppError> {
    NonZeroUsize::new(count)
        .filter(|count| count.get() <= MAX_BATCH_SIZE)
        .ok_or_else(|| {
            fail(
                "invalidInput",
                "Assertion batch size must be between 1 and 25",
            )
        })
}

/// Directs progress to classification or reporting, neither of which is final.
fn next_action(remaining: usize) -> NextAction {
    if remaining == 0 {
        NextAction::Report
    } else {
        NextAction::Continue
    }
}

/// Names the next operation for an exported batch without implying completion.
fn batch_directive(remaining: usize) -> &'static str {
    if remaining == 0 {
        "Run the final report now; do not claim completion from this export."
    } else {
        "INTERIM: read displayPath and classify the returned assertions now; do not end the turn."
    }
}

/// Carries the same hard gate through a combined transition receipt.
fn transition_directive(next_action: NextAction) -> &'static str {
    match next_action {
        NextAction::Report => {
            "Run the final report now; do not claim completion from this transition."
        }
        NextAction::Continue => {
            "INTERIM: read nextBatch.displayPath and continue classification now; do not end the turn."
        }
    }
}

/// Directs a record-only recovery path without manufacturing a batch receipt.
fn record_directive(remaining: usize) -> &'static str {
    if remaining == 0 {
        "Run the final report now; do not claim completion from this record."
    } else {
        "INTERIM: export and classify the next batch now; do not end the turn."
    }
}

/// Names the exact compact input row and field in a recoverable diagnostic.
fn row_error(assertion_id: &str, field: &str, detail: impl Into<String>) -> AppError {
    fail(
        "invalidInput",
        format!(
            "Assertion '{assertion_id}' field '{field}': {}",
            detail.into()
        ),
    )
}

/// Enforces the evidence and ambiguity contract for each semantic category.
pub(crate) fn validate_classification(
    classification: &Classification,
    assertion: &AssertionSite,
    tests: &BTreeSet<&str>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<(), AppError> {
    if classification.actual_outcome.trim().is_empty() {
        return Err(row_error(
            &assertion.id,
            "actualOutcome",
            "The field must describe the outcome checked by the assertion",
        ));
    }
    if classification.labels.is_empty() {
        return Err(row_error(
            &assertion.id,
            "labels",
            "A classification must contain at least one observed relationship label",
        ));
    }
    let observed_facts = classification
        .labels
        .iter()
        .map(|label| label.observed_fact.trim())
        .collect::<BTreeSet<_>>();
    if observed_facts.len() != classification.labels.len() {
        return Err(row_error(
            &assertion.id,
            "labels",
            "Each classification label requires a distinct observed fact; duplicate facts do not establish separate relationships",
        ));
    }
    for (position, label) in classification.labels.iter().enumerate() {
        validate_classification_label(
            label,
            position,
            assertion,
            index,
            profile,
            &classification.test_perspectives,
        )?;
    }
    if classification.candidate_role.is_some() != classification.candidate_disposition.is_some() {
        return Err(row_error(
            &assertion.id,
            "candidateRole/candidateDisposition",
            "Candidate role and disposition must be supplied together",
        ));
    }
    if classification.candidate_role.is_some()
        && (classification.candidate_role != Some(CandidateRole::Observation)
            || classification.candidate_disposition != Some(CandidateDisposition::Included))
    {
        return Err(row_error(
            &assertion.id,
            "candidateRole/candidateDisposition",
            "A non-observation or excluded candidate requires an inventory correction in a new audit",
        ));
    }
    if profile.is_some()
        && assertion.candidate_kind().is_some()
        && (classification.candidate_role != Some(CandidateRole::Observation)
            || classification.candidate_disposition != Some(CandidateDisposition::Included))
    {
        return Err(row_error(
            &assertion.id,
            "candidateRole/candidateDisposition",
            "Resolve this fallible, control-flow, or trait-callback candidate as an included observation before semantic classification",
        ));
    }
    for (position, test) in classification.calling_test_ids.iter().enumerate() {
        if !tests.contains(test.as_str()) {
            return Err(row_error(
                &assertion.id,
                &format!("callingTestIds[{position}]"),
                format!("Unknown calling test '{test}'"),
            ));
        }
        if assertion.containing_test_id.is_some() && !assertion.calling_test_ids.contains(test) {
            return Err(row_error(
                &assertion.id,
                &format!("callingTestIds[{position}]"),
                format!(
                    "Directly owned assertion rejects unrelated test '{test}'; omit callingTestIds so native ownership supplies the caller"
                ),
            ));
        }
    }
    validate_test_perspectives(classification, assertion, tests, profile)?;
    let unlinked = assertion.containing_test_id.is_none()
        && assertion.calling_test_ids.is_empty()
        && classification.calling_test_ids.is_empty();
    if reason_missing_or_blank(classification.unlinked_reason.as_deref(), unlinked) {
        return Err(row_error(
            &assertion.id,
            "callingTestIds/unlinkedReason",
            if unlinked {
                "A shared assertion without calling tests requires an explicit unlinked reason"
            } else {
                "An unlinked reason must not be blank"
            },
        ));
    }
    if !unlinked && classification.unlinked_reason.is_some() {
        return Err(row_error(
            &assertion.id,
            "unlinkedReason",
            "The field must be omitted when native or agent-confirmed callers exist",
        ));
    }
    if classification
        .unresolved_caller_reason
        .as_deref()
        .is_some_and(|reason| reason.trim().is_empty())
    {
        return Err(row_error(
            &assertion.id,
            "unresolvedCallerReason",
            "An unresolved caller reason must not be blank when supplied",
        ));
    }
    let has_implicit = classification.labels.iter().any(|label| {
        label.kind == ClassificationKind::Implicit
            || label.evidence_status == EvidenceStatus::Ambiguous
    });
    if let Some(reason) = classification.review_reason.as_deref() {
        if reason.trim().is_empty() {
            return Err(row_error(
                &assertion.id,
                "reviewReason",
                "A review reason must not be blank when supplied",
            ));
        }
        if !is_valid_review_reason(reason) {
            return Err(row_error(
                &assertion.id,
                "reviewReason",
                "A review reason must start with 'Documentation clarification:', 'Undecidable with available evidence:', or 'Documentation alignment:' followed by nonblank text",
            ));
        }
        // Implicit rows represent unresolved behavior and must enter the open clarification queue
        // rather than using post-answer Documentation alignment notes.
        if has_implicit && !is_clarification_request_reason(reason) {
            return Err(row_error(
                &assertion.id,
                "reviewReason",
                "Implicit labels require a reviewReason starting with 'Documentation clarification:' or 'Undecidable with available evidence:'",
            ));
        }
    } else if has_implicit {
        return Err(row_error(
            &assertion.id,
            "reviewReason",
            "Implicit labels require a reviewReason starting with 'Documentation clarification:' or 'Undecidable with available evidence:'",
        ));
    }
    if let Some(group) = &classification.clarification_group {
        if group.id.trim().is_empty()
            || group.question.trim().is_empty()
            || group.rationale.trim().is_empty()
        {
            return Err(row_error(
                &assertion.id,
                "clarificationGroup",
                "Group identity, question, and rationale must be nonblank",
            ));
        }
        if !valid_clarification_group_id(&group.id) {
            return Err(row_error(
                &assertion.id,
                "clarificationGroup.id",
                "Group identity must start with an ASCII letter or digit, contain only ASCII letters, digits, '-' or '_', and fit in 64 bytes",
            ));
        }
        if !classification
            .review_reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with(DOCUMENTATION_CLARIFICATION_PREFIX))
        {
            return Err(row_error(
                &assertion.id,
                "clarificationGroup",
                "Only a maintainer-actionable Documentation clarification can join an audited group",
            ));
        }
    }
    Ok(())
}

/// Validates one group identity has one governing meaning across prior batches.
fn validate_clarification_group_consistency<'a>(
    classification: &Classification,
    groups: &mut BTreeMap<Cow<'a, str>, Cow<'a, ClarificationGroup>>,
) -> Result<(), AppError> {
    let Some(group) = &classification.clarification_group else {
        return Ok(());
    };
    if let Some(existing) = groups.get(group.id.as_str()) {
        if existing.question != group.question || existing.rationale != group.rationale {
            return Err(row_error(
                &classification.assertion_id,
                "clarificationGroup",
                format!(
                    "Group '{}' already has different question or rationale in this audit",
                    group.id
                ),
            ));
        }
    } else {
        groups.insert(Cow::Owned(group.id.clone()), Cow::Owned(group.clone()));
    }
    Ok(())
}

/// Lists unique accepted clarification groups in stable ID order for batch display.
fn registered_clarification_groups(classifications: &[Classification]) -> Vec<&ClarificationGroup> {
    let mut groups: BTreeMap<&str, &ClarificationGroup> = BTreeMap::new();
    for classification in classifications {
        if let Some(group) = &classification.clarification_group {
            groups.entry(group.id.as_str()).or_insert(group);
        }
    }
    groups.into_values().collect()
}

/// Builds the cross-batch group identity index before accepting a new batch.
fn clarification_group_meanings(
    classifications: &[Classification],
) -> Result<BTreeMap<Cow<'_, str>, Cow<'_, ClarificationGroup>>, AppError> {
    let mut groups: BTreeMap<Cow<'_, str>, Cow<'_, ClarificationGroup>> = BTreeMap::new();
    for classification in classifications {
        let Some(group) = &classification.clarification_group else {
            continue;
        };
        if let Some(existing) = groups.get(group.id.as_str()) {
            if existing.question != group.question || existing.rationale != group.rationale {
                return Err(row_error(
                    &classification.assertion_id,
                    "clarificationGroup",
                    format!(
                        "Group '{}' already has different question or rationale in this audit",
                        group.id
                    ),
                ));
            }
        } else {
            groups.insert(Cow::Borrowed(group.id.as_str()), Cow::Borrowed(group));
        }
    }
    Ok(groups)
}

/// Validates one label without borrowing evidence requirements from another label.
fn validate_classification_label(
    label: &ClassificationLabel,
    position: usize,
    assertion: &AssertionSite,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
    test_perspectives: &[TestPerspectiveRecord],
) -> Result<(), AppError> {
    let field = format!("labels[{position}]");
    if label.observed_fact.trim().is_empty() {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.observedFact"),
            "The field must state the distinct fact supporting this label",
        ));
    }
    if label.rationale.trim().is_empty() {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.rationale"),
            "The field must explain this label's contract relationship",
        ));
    }
    if is_category_only_rationale(&label.rationale) {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.rationale"),
            "The rationale must name an operation, premise, condition, or permitted alternative instead of only restating the category",
        ));
    }
    if label
        .observation_strength
        .as_deref()
        .is_none_or(|strength| strength.trim().is_empty())
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.observationStrength"),
            "Every label requires the strength of the observed predicate",
        ));
    }
    if let Some(strength) = label.observation_strength.as_deref()
        && !matches!(
            strength,
            "exact" | "substring" | "presence" | "ordering" | "controlFlow" | "other"
        )
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.observationStrength"),
            "Unknown observation strength; use exact, substring, presence, ordering, controlFlow, or other",
        ));
    }
    if label
        .passing_counterexample
        .as_deref()
        .is_some_and(|counterexample| counterexample.trim().is_empty())
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.passingCounterexample"),
            "A passing counterexample must not be blank when supplied",
        ));
    }
    if label
        .missing_premise
        .as_deref()
        .is_some_and(|premise| premise.trim().is_empty())
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.missingPremise"),
            "A missing premise must not be blank when supplied",
        ));
    }
    if label
        .claim_scope
        .as_deref()
        .is_some_and(|scope| !matches!(scope, "helpSurface" | "runtimeBehavior"))
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.claimScope"),
            "Unknown claim scope; use helpSurface or runtimeBehavior",
        ));
    }
    let is_incidental = matches!(
        label.kind,
        ClassificationKind::Incidental | ClassificationKind::IntentionalIncidental
    );
    if reason_missing_or_blank(label.incidental_reason.as_deref(), is_incidental) {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.incidentalReason"),
            "Incidental labels require why no applicable contract promise applies",
        ));
    }
    match label.kind {
        ClassificationKind::Documented => {
            if label.evidence_status != EvidenceStatus::Confirmed {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.evidenceStatus"),
                    "Documented labels require Confirmed evidence",
                ));
            }
            if label.citations.is_empty() {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.citations"),
                    "Documented labels require at least one exact evidence reference",
                ));
            }
        }
        ClassificationKind::Implicit => {
            if label.evidence_status != EvidenceStatus::Ambiguous {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.evidenceStatus"),
                    "Implicit labels require Ambiguous evidence",
                ));
            }
        }
        ClassificationKind::Incidental | ClassificationKind::IntentionalIncidental => {
            if label.evidence_status != EvidenceStatus::Confirmed {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.evidenceStatus"),
                    "Incidental labels require Confirmed evidence",
                ));
            }
        }
    }
    if let Some(profile) = profile
        && label.kind != ClassificationKind::Documented
    {
        if label.inspected_authority_rule_ids.is_empty() && !profile.authorities.is_empty() {
            return Err(row_error(
                &assertion.id,
                &format!("{field}.inspectedAuthorityRuleIds"),
                "Non-documented labels must record the profile authority rules inspected before concluding that applicable contract wording is absent",
            ));
        }
        let mut seen_rule_ids = BTreeSet::new();
        for (position, rule_id) in label.inspected_authority_rule_ids.iter().enumerate() {
            if !profile.authorities.iter().any(|rule| rule.id == *rule_id) {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.inspectedAuthorityRuleIds[{position}]"),
                    format!("Unknown contract profile authority rule '{rule_id}'"),
                ));
            }
            if !seen_rule_ids.insert(rule_id.as_str()) {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.inspectedAuthorityRuleIds[{position}]"),
                    format!("Duplicate contract profile authority rule '{rule_id}'"),
                ));
            }
        }
        if label
            .missing_premise
            .as_deref()
            .is_none_or(|premise| premise.trim().is_empty())
        {
            return Err(row_error(
                &assertion.id,
                &format!("{field}.missingPremise"),
                "Non-documented labels must name the applicable contract premise missing from the inspected authority",
            ));
        }
    }
    if label.kind == ClassificationKind::Documented
        && label
            .decisive_clause
            .as_deref()
            .is_none_or(|clause| clause.trim().is_empty())
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.decisiveClause"),
            "A Documented label requires the clause that requires the observed fact",
        ));
    }
    if label.kind == ClassificationKind::Documented
        && matches!(
            label.observation_strength.as_deref(),
            Some("substring" | "presence" | "other")
        )
        && label
            .passing_counterexample
            .as_deref()
            .is_none_or(|counterexample| counterexample.trim().is_empty())
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.passingCounterexample"),
            "Weak documented observations require a contract-relevant alternative that still passes",
        ));
    }
    validate_classification_evidence(label, &field, assertion, index, profile, test_perspectives)
}

/// Applies citation, authority, decisive-clause, and nearby-comment policy.
fn validate_classification_evidence(
    label: &ClassificationLabel,
    field: &str,
    assertion: &AssertionSite,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
    test_perspectives: &[TestPerspectiveRecord],
) -> Result<(), AppError> {
    let mut authoritative_citation = false;
    let mut decisive_citation = false;
    let mut normative_decisive_citation = false;
    let mut cli_help_decisive_citation = false;
    let mut intentional_comment = false;
    let decisive_clause = label.decisive_clause.as_deref();
    let mut eligible_pairs = Vec::new();
    for (citation_position, citation) in label.citations.iter().enumerate() {
        let entry = validate_citation(&assertion.id, citation_position, citation, index)?;
        let authority =
            validate_profile_authority(&assertion.id, citation_position, citation, entry, profile)?;
        let cli_help_authority = authority.is_some_and(|rule| {
            rule.admissible
                && rule.purpose == "cliHelp"
                && profile.is_some_and(|profile| {
                    profile
                        .cli_help
                        .as_ref()
                        .is_some_and(|help| citation.path == help.evidence_path)
                })
        });
        let behavioral_authority =
            authority.is_some_and(|rule| rule.admissible && rule.purpose == "behavioralDesign");
        let schema_authority = authority.is_some_and(|rule| {
            rule.admissible
                && rule.purpose == "schema"
                && citation.source_role == "sourceLine"
                && matches!(entry.language.as_str(), "json" | "yaml" | "toml")
        });
        let implementation_authority = authority.is_some_and(|rule| {
            rule.admissible
                && rule.purpose == "implementation"
                && test_perspectives.iter().any(|perspective| {
                    perspective.perspective == TestPerspective::Internal
                        && rule.subject_scope_ids.iter().any(|id| {
                            contract_subject_applies(profile, id, &perspective.subject_scope_id)
                        })
                })
        });
        if label.claim_scope.as_deref() == Some("helpSurface") {
            // Both CLI help snapshots and behavioral design docs can govern help-surface wording.
            authoritative_citation |= behavioral_authority
                || implementation_authority
                || cli_help_authority
                || schema_authority;
        } else {
            authoritative_citation |=
                behavioral_authority || implementation_authority || schema_authority;
        }
        decisive_citation |= decisive_clause.is_some_and(|clause| {
            citation.excerpt.contains(clause)
                && (profile.is_none()
                    || behavioral_authority
                    || implementation_authority
                    || schema_authority
                    || (label.claim_scope.as_deref() == Some("helpSurface") && cli_help_authority))
        });
        normative_decisive_citation |= decisive_clause.is_some_and(|clause| {
            citation.excerpt.contains(clause)
                && matches!(
                    citation.source_role.as_str(),
                    "markdownDocumentation"
                        | "rustItemDoc"
                        | "rustModuleDoc"
                        | "rustPublicItemDoc"
                        | "rustPrivateModuleDoc"
                        | "rustTraitDoc"
                )
                && (profile.is_none() || behavioral_authority || implementation_authority)
                || citation.excerpt.contains(clause) && schema_authority
        });
        cli_help_decisive_citation |= decisive_clause.is_some_and(|clause| {
            citation.excerpt.contains(clause)
                && label.claim_scope.as_deref() == Some("helpSurface")
                && cli_help_authority
        });
        intentional_comment |= citation.path == assertion.path
            && (assertion.owner_line.get()..=assertion.line.get()).contains(&citation.line.get())
            && citation.source_role == "sourceLine"
            && citation
                .excerpt
                .lines()
                .any(|line| is_source_comment_line(&assertion.language, line));
        if let (Some(rule), Some(clause)) = (authority, decisive_clause)
            && rule.admissible
            && citation.excerpt.contains(clause)
        {
            eligible_pairs.push((citation, rule, entry));
        }
    }
    if profile.is_some() && label.kind == ClassificationKind::Documented && !authoritative_citation
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.citations"),
            "A Documented label requires an admissible authority citation",
        ));
    }
    if decisive_clause.is_some() && !decisive_citation {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.decisiveClause"),
            "The decisive clause must be present in an exact cited range admitted by the profile when present",
        ));
    }
    if label.kind == ClassificationKind::Documented
        && !normative_decisive_citation
        && !cli_help_decisive_citation
    {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.citations"),
            "A Documented label requires an authoritative normative citation for the decisive clause; examples alone are illustrative",
        ));
    }
    if label.kind == ClassificationKind::Documented && profile.is_some() {
        if test_perspectives.is_empty() {
            return Err(row_error(
                &assertion.id,
                field,
                "A Documented label requires at least one effective caller-subject perspective",
            ));
        }
        for perspective in test_perspectives {
            if perspective.perspective == TestPerspective::Unresolved {
                return Err(row_error(
                    &assertion.id,
                    field,
                    "Documented evidence cannot govern an unresolved caller-subject perspective",
                ));
            }
            let has_governing_citation = eligible_pairs.iter().any(|(citation, rule, entry)| {
                citation_eligible_for_perspective(
                    citation,
                    rule,
                    perspective,
                    label,
                    profile,
                    entry,
                )
            });
            if !has_governing_citation {
                return Err(row_error(
                    &assertion.id,
                    &format!("{field}.citations"),
                    format!(
                        "Documented label has no decisive eligible citation for caller '{}' and subject '{}'",
                        perspective.test_id, perspective.subject_scope_id
                    ),
                ));
            }
        }
    }
    if label.kind == ClassificationKind::IntentionalIncidental && !intentional_comment {
        return Err(row_error(
            &assertion.id,
            &format!("{field}.citations"),
            "IntentionalIncidental requires an exact nearby test comment in the assertion source file",
        ));
    }
    Ok(())
}

/// Establishes one citation's complete eligibility for one caller-subject pair.
fn citation_eligible_for_perspective(
    citation: &Citation,
    rule: &ContractAuthority,
    perspective: &TestPerspectiveRecord,
    label: &ClassificationLabel,
    profile: Option<&ContractProfile>,
    entry: &IndexEntry,
) -> bool {
    let subject_applies = rule
        .subject_scope_ids
        .iter()
        .any(|id| contract_subject_applies(profile, id, &perspective.subject_scope_id));
    let scope_applies = perspective.perspective == TestPerspective::Internal
        || rule.documentation_scope == crate::model::DocumentationScope::External;
    if !subject_applies || !scope_applies || !rule.admissible {
        return false;
    }
    let normative = matches!(
        citation.source_role.as_str(),
        "markdownDocumentation" | "rustPublicItemDoc" | "rustModuleDoc"
    );
    let internal_normative = normative
        || matches!(
            citation.source_role.as_str(),
            "rustItemDoc" | "rustTraitDoc" | "rustPrivateModuleDoc"
        );
    match rule.purpose.as_str() {
        "behavioralDesign" => {
            normative
                || (perspective.perspective == TestPerspective::Internal
                    && rule.documentation_scope == crate::model::DocumentationScope::Internal
                    && internal_normative)
        }
        "implementation" => {
            perspective.perspective == TestPerspective::Internal && internal_normative
        }
        "schema" => {
            citation.source_role == "sourceLine"
                && matches!(entry.language.as_str(), "json" | "yaml" | "toml")
        }
        "cliHelp" => {
            label.claim_scope.as_deref() == Some("helpSurface")
                && profile
                    .and_then(|profile| profile.cli_help.as_ref())
                    .is_some_and(|help| help.evidence_path == citation.path)
        }
        _ => false,
    }
}

/// Applies a parent governed subject to a child governed subject.
fn contract_subject_applies(
    profile: Option<&ContractProfile>,
    authority_subject_id: &str,
    tested_subject_id: &str,
) -> bool {
    let Some(profile) = profile else {
        return false;
    };
    let Some(authority_subject) = profile
        .subject_scopes
        .iter()
        .find(|scope| scope.id == authority_subject_id)
    else {
        return false;
    };
    let Some(tested_subject) = profile
        .subject_scopes
        .iter()
        .find(|scope| scope.id == tested_subject_id)
    else {
        return false;
    };
    authority_subject.id == tested_subject.id
        || authority_subject.path_prefix == "."
        || crate::state::profile_path_matches(
            &tested_subject.path_prefix,
            &authority_subject.path_prefix,
        )
}

/// Validates complete caller-subject perspective coverage without inferring missing records.
fn validate_test_perspectives(
    classification: &Classification,
    assertion: &AssertionSite,
    tests: &BTreeSet<&str>,
    profile: Option<&ContractProfile>,
) -> Result<(), AppError> {
    let Some(profile) = profile else {
        if !classification.test_perspectives.is_empty() {
            return Err(row_error(
                &assertion.id,
                "testPerspectives",
                "Perspective records require a contract profile",
            ));
        }
        return Ok(());
    };
    let effective_callers = assertion
        .containing_test_id
        .iter()
        .chain(assertion.calling_test_ids.iter())
        .chain(classification.calling_test_ids.iter())
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut pairs = BTreeSet::new();
    for (position, record) in classification.test_perspectives.iter().enumerate() {
        if !tests.contains(record.test_id.as_str())
            || !effective_callers.contains(record.test_id.as_str())
        {
            return Err(row_error(
                &assertion.id,
                &format!("testPerspectives[{position}].testId"),
                "Perspective must identify an effective native, containing, or confirmed caller",
            ));
        }
        if !profile
            .subject_scopes
            .iter()
            .any(|scope| scope.id == record.subject_scope_id)
        {
            return Err(row_error(
                &assertion.id,
                &format!("testPerspectives[{position}].subjectScopeId"),
                "Perspective references a subject scope absent from the contract profile",
            ));
        }
        if !pairs.insert((record.test_id.as_str(), record.subject_scope_id.as_str())) {
            return Err(row_error(
                &assertion.id,
                &format!("testPerspectives[{position}]"),
                "Perspective records must not repeat a caller-subject pair",
            ));
        }
    }
    for caller in effective_callers {
        if !classification
            .test_perspectives
            .iter()
            .any(|record| record.test_id == caller)
        {
            return Err(row_error(
                &assertion.id,
                "testPerspectives",
                format!(
                    "Effective caller '{caller}' has no tested-subject perspective; missing coverage cannot be inferred as internal"
                ),
            ));
        }
    }
    let unresolved = classification
        .test_perspectives
        .iter()
        .any(|record| record.perspective == TestPerspective::Unresolved);
    if unresolved
        && (classification
            .labels
            .iter()
            .any(|label| label.kind == ClassificationKind::Documented)
            || !classification.labels.iter().all(|label| {
                label.kind == ClassificationKind::Implicit
                    && label.evidence_status == EvidenceStatus::Ambiguous
            }))
    {
        return Err(row_error(
            &assertion.id,
            "testPerspectives",
            "Unresolved perspectives require Implicit Ambiguous classification and the existing clarification workflow",
        ));
    }
    Ok(())
}

/// Recognizes comment syntax for source lines used as intentional evidence.
fn is_source_comment_line(language: &str, line: &str) -> bool {
    let line = line.trim();
    match language {
        "python" | "ruby" | "shell" | "yaml" | "toml" => {
            contains_unquoted_comment_marker(language, line, &["#"])
        }
        "powershell" => contains_unquoted_comment_marker(language, line, &["#", "<#"]),
        "sql" => contains_unquoted_comment_marker(language, line, &["--", "/*"]),
        "rust" | "c" | "cpp" | "csharp" | "fsharp" | "go" | "java" | "javascript" | "kotlin"
        | "swift" | "typescript" => contains_unquoted_comment_marker(language, line, &["//", "/*"]),
        _ => false,
    }
}

/// Finds ASCII comment openers outside ordinary quoted source text.
///
/// This intentionally rejects multiline-context markers that cannot be proven
/// from the cited line alone, including a bare `*` in a Rust block comment.
fn contains_unquoted_comment_marker(language: &str, text: &str, markers: &[&str]) -> bool {
    let bytes = text.as_bytes();
    let mut quote = None;
    let mut offset = 0;
    while offset < bytes.len() {
        let Some(byte) = bytes.get(offset).copied() else {
            break;
        };
        if let Some(active) = quote {
            if byte == b'\\' {
                offset = offset.saturating_add(2);
                continue;
            }
            if byte == active {
                quote = None;
            }
            offset = offset.saturating_add(1);
            continue;
        }
        if byte == b'\'' && language == "rust" && is_rust_lifetime(bytes, offset) {
            offset = offset.saturating_add(1);
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`') {
            quote = Some(byte);
            offset = offset.saturating_add(1);
            continue;
        }
        if markers.iter().any(|marker| {
            bytes
                .get(offset..)
                .is_some_and(|rest| rest.starts_with(marker.as_bytes()))
        }) {
            return true;
        }
        offset = offset.saturating_add(1);
    }
    false
}

/// Distinguishes a Rust lifetime parameter from a one-character literal.
fn is_rust_lifetime(bytes: &[u8], apostrophe: usize) -> bool {
    let mut offset = apostrophe.saturating_add(1);
    let Some(first) = bytes.get(offset) else {
        return false;
    };
    if !(*first == b'_' || first.is_ascii_alphabetic()) {
        return false;
    }
    offset = offset.saturating_add(1);
    while let Some(byte) = bytes.get(offset) {
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'_')) {
            break;
        }
        offset = offset.saturating_add(1);
    }
    bytes.get(offset).copied() != Some(b'\'')
}

/// Rejects boilerplate that supplies no site-specific judgment premise.
fn is_category_only_rationale(rationale: &str) -> bool {
    matches!(
        rationale.trim().to_ascii_lowercase().as_str(),
        "documented outcome of the public operation"
            | "not a public promise"
            | "plausible public guarantee; no wording promises this exact behavior"
            | "incidental to the test"
    )
}

/// Binds citation authority to exact profile and indexed provenance.
fn validate_profile_authority<'a>(
    assertion_id: &str,
    position: usize,
    citation: &Citation,
    entry: &IndexEntry,
    profile: Option<&'a ContractProfile>,
) -> Result<Option<&'a ContractAuthority>, AppError> {
    let Some(profile) = profile else {
        if citation.authority_rule_id.is_some() {
            return Err(row_error(
                assertion_id,
                &format!("citations[{position}].authorityRuleId"),
                "Citation cannot name an authority rule without an active contract profile",
            ));
        }
        return Ok(None);
    };
    let expected = citation_authority(Some(profile), entry);
    let supplied = citation
        .authority_rule_id
        .as_deref()
        .and_then(|id| profile.authorities.iter().find(|rule| rule.id == id));
    if expected.is_none()
        || expected.map(|rule| rule.id.as_str()) != supplied.map(|rule| rule.id.as_str())
    {
        return Err(row_error(
            assertion_id,
            &format!("citations[{position}].authorityRuleId"),
            "Citation authority rule does not match the exact indexed source provenance",
        ));
    }
    Ok(supplied)
}

/// Treats whitespace-only explanations as absent, but rejects them even if optional.
fn reason_missing_or_blank(reason: Option<&str>, required: bool) -> bool {
    reason.map_or(required, |reason| reason.trim().is_empty())
}

/// Requires every cited excerpt to be contained on the selected indexed line.
fn validate_citation<'a>(
    assertion_id: &str,
    position: usize,
    citation: &Citation,
    index: &'a [IndexEntry],
) -> Result<&'a IndexEntry, AppError> {
    let field = format!("citations[{position}]");
    if citation.path.trim().is_empty() {
        return Err(row_error(
            assertion_id,
            &format!("{field}.path"),
            "Citation path must not be empty",
        ));
    }

    if citation.excerpt.trim().is_empty() {
        return Err(row_error(
            assertion_id,
            &format!("{field}.excerpt"),
            format!(
                "Citation excerpt for evidence reference '{}:{}' must not be empty",
                citation.path, citation.line
            ),
        ));
    }
    let entry = index
        .iter()
        .find(|entry| entry.path == citation.path && entry.line == citation.line)
        .ok_or_else(|| {
            row_error(
                assertion_id,
                &field,
                format!(
                    "Evidence reference '{}:{}' is not present in the audit index",
                    citation.path, citation.line
                ),
            )
        })?;
    if citation.end_line != entry.end_line
        || citation.owner != entry.owner
        || citation.source_role != entry.source_role
        || (citation.excerpt != entry.text && !entry.text.contains(citation.excerpt.trim()))
    {
        return Err(row_error(
            assertion_id,
            &format!("{field}.excerpt"),
            format!(
                "Evidence reference '{}:{}' does not match the indexed source line",
                citation.path, citation.line
            ),
        ));
    }
    Ok(entry)
}

/// Formats the bounded registered-clarification-groups section for batch display.
fn format_registered_groups_section(registered_groups: &[&ClarificationGroup]) -> String {
    let mut section = String::from("registered clarification groups:\n");
    let total = registered_groups.len();
    for (emitted, group) in registered_groups.iter().enumerate() {
        // Encode question and rationale as JSON strings so newlines or literal delimiters
        // remain unambiguous when copied back into a JSON submission.
        let question = serde_json::to_string(&group.question)
            .expect("String serialization to JSON is infallible");
        let rationale = serde_json::to_string(&group.rationale)
            .expect("String serialization to JSON is infallible");
        let line = format!(
            "  group {}: question={question} | rationale={rationale}\n",
            group.id
        );
        let remaining_after_current = total.saturating_sub(emitted.saturating_add(1));
        // Reserve space for the omission notice whenever later entries could still be dropped
        // so the completed section never exceeds MAX_REGISTERED_GROUPS_DISPLAY_BYTES.
        let reserved_notice_len = if remaining_after_current > 0 {
            registered_groups_omission_line(remaining_after_current).len()
        } else {
            0
        };
        if section
            .len()
            .saturating_add(line.len())
            .saturating_add(reserved_notice_len)
            > MAX_REGISTERED_GROUPS_DISPLAY_BYTES
        {
            let omitted = total.saturating_sub(emitted);
            section.push_str(&registered_groups_omission_line(omitted));
            break;
        }
        section.push_str(&line);
    }
    section
}

/// Formats the omission footer used when registered groups exceed the display budget.
fn registered_groups_omission_line(omitted: usize) -> String {
    format!("  ... {omitted} registered clarification groups omitted (display budget reached)\n")
}

#[cfg(test)]
mod registered_groups_display_tests {
    use super::{
        ClarificationGroup, MAX_REGISTERED_GROUPS_DISPLAY_BYTES, format_registered_groups_section,
    };

    #[test]
    fn oversized_first_group_respects_display_budget() {
        // Even the first registered group must not bypass MAX_REGISTERED_GROUPS_DISPLAY_BYTES.
        let oversized = ClarificationGroup {
            id: "oversized-policy".to_owned(),
            question: "q".repeat(MAX_REGISTERED_GROUPS_DISPLAY_BYTES),
            rationale: "Long rationale".to_owned(),
        };
        let section = format_registered_groups_section(&[&oversized]);
        assert!(section.len() <= MAX_REGISTERED_GROUPS_DISPLAY_BYTES);
        assert!(!section.contains("group oversized-policy:"));
        assert!(section.contains("... 1 registered clarification groups omitted"));
    }

    #[test]
    fn truncated_group_registry_reserves_space_for_omission_notice() {
        // Multi-group registries emit the prefix that fits alongside the omission footer
        // without exceeding MAX_REGISTERED_GROUPS_DISPLAY_BYTES.
        let groups = (0..40)
            .map(|index| ClarificationGroup {
                id: format!("policy-{index:02}"),
                question: format!("Should policy {index:02} apply? {}", "x".repeat(500)),
                rationale: format!("One shared rule governs policy {index:02}."),
            })
            .collect::<Vec<_>>();
        let group_refs = groups.iter().collect::<Vec<_>>();
        let section = format_registered_groups_section(&group_refs);
        assert!(section.len() <= MAX_REGISTERED_GROUPS_DISPLAY_BYTES);
        assert!(section.contains("group policy-00:"));
        assert!(!section.contains("group policy-39:"));
        assert!(
            section.contains("registered clarification groups omitted (display budget reached)")
        );
    }
}

#[cfg(test)]
mod comment_tests {
    use std::num::NonZeroUsize;

    use super::{TestCase, TestPerspective, is_source_comment_line, native_perspective_hint};

    #[test]
    fn repository_tests_can_infer_perspective_for_trailing_slash_subjects() {
        let test = |path: &str, kind: &str| TestCase {
            id: "T000001".to_owned(),
            name: "checks".to_owned(),
            kind: kind.to_owned(),
            language: "rust".to_owned(),
            path: path.to_owned(),
            line: NonZeroUsize::MIN,
            end_line: 1,
            direct_assertion_ids: Vec::new(),
            shared_assertion_ids: Vec::new(),
        };
        assert_eq!(
            native_perspective_hint(&test("packages/cli/src/lib.rs", "unit"), "packages/cli/").0,
            TestPerspective::Internal
        );
        assert_eq!(
            native_perspective_hint(
                &test("packages/cli/tests/check.rs", "heuristic"),
                "packages/cli/"
            )
            .0,
            TestPerspective::External
        );
        assert_eq!(
            native_perspective_hint(&test("tests/check.rs", "compileTime"), "packages/cli/").0,
            TestPerspective::Unresolved
        );
    }

    #[test]
    fn intentional_comment_syntax_tracks_the_source_language() {
        assert!(is_source_comment_line(
            "rust",
            "// Intentional private dependency."
        ));
        assert!(is_source_comment_line(
            "rust",
            "let value = build(); // Intentional private dependency."
        ));
        assert!(is_source_comment_line(
            "rust",
            "let value: &'a str = input; // Lifetime source has a trailing comment."
        ));
        assert!(!is_source_comment_line("rust", "*slot = status;"));
        assert!(!is_source_comment_line(
            "rust",
            "let marker = \"// not a comment\";"
        ));
        assert!(is_source_comment_line(
            "python",
            "# Intentional private dependency."
        ));
        assert!(is_source_comment_line(
            "powershell",
            "# Intentional private dependency."
        ));
        assert!(!is_source_comment_line(
            "rust",
            "# Not a Rust line comment."
        ));
    }
}

#[cfg(test)]
mod fuzz;

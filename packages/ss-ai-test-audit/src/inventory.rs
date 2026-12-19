//! Immutable repository inventory and audit-state initialization.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::mem::take;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde::Deserialize;
use serde_json::{Value, json, to_vec_pretty, to_writer};
use ss_ai_runtime::{Clock, FileTransaction, Process, caused_by, fail};

use crate::batch::{
    MAX_BATCH_SIZE, validate_classification, validate_contract_profile_batch_budget,
};
use crate::model::{
    AUDIT_STATE_SCHEMA_VERSION, AssertionSite, AuditState, CandidateDisposition, CandidateKind,
    CandidateRole, Classification, ClassificationJournal, CliHelpEvidence, ContractAuthority,
    ContractProfile, ContractSubjectScope, DiffEndpoints, DocumentationScope, IndexEntry,
    Inventory, InventoryCorrection, InventoryCorrectionRequest, JudgmentBasis, RUBRIC_VERSION,
    RevisionKind, ScanDiagnostic, TestCase,
};
use crate::scan::{SOURCE_ROLES, digest, inventory, inventory_from_commits};
use crate::state::{
    citation_authority, load, load_fresh, output_path, output_path_text, parse_json,
    profile_path_matches, reject_source_alias, reject_state_destination, require_version,
    state_paths, validate_inventory, write_bytes, write_json,
};

/// Keeps session references concise while retaining ample digest entropy.
const AUDIT_ID_HEX_CHARACTERS: usize = 24;
/// Bounds agent-authored exclusion requests at the audit input ceiling.
const MAX_CORRECTION_BYTES: u64 = 1024 * 1024;
/// Identifies the paginated candidate-review receipt schema.
const CANDIDATE_REVIEW_SCHEMA_VERSION: u32 = 2;
/// Keeps serialized candidate-review pages within typical tool output limits while holding a full default page of ordinary candidates.
const MAX_CANDIDATE_PAGE_BYTES: usize = 64 * 1024;

/// Supplies accepted judgments for publication inside a corrected initialization.
struct InitializationReplay<'a> {
    source_assertions: &'a [AssertionSite],
    source_tests: &'a [TestCase],
    classifications: Vec<Classification>,
}

/// Preserves the profile JSON grammar without implying that subject bindings were validated.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawContractProfile {
    schema_version: u32,
    name: String,
    interface: String,
    audience: String,
    entry_points: Vec<String>,
    internal_surfaces: Vec<String>,
    subject_scopes: Vec<ContractSubjectScope>,
    authorities: Vec<ContractAuthority>,
    cli_help: Option<CliHelpEvidence>,
    unresolved: Vec<String>,
}

/// Distinguishes the two caller-identity failures used by replay diagnostics.
enum ReplayedCallerIdentityError {
    MissingSourceIdentity,
    MissingCorrectedIdentity,
}

/// Carries profile and replay inputs through one initialization transaction.
struct InitializationInputs<'a> {
    contract_profile: Option<ContractProfile>,
    replay: Option<InitializationReplay<'a>>,
    source: InitializationSource<'a>,
}

/// Selects working-tree bytes or one immutable pair of Git commits.
enum InitializationSource<'a> {
    WorkingTree,
    Diff {
        base_revision: &'a str,
        head_revision: &'a str,
        base_ref: Option<&'a str>,
        head_ref: Option<&'a str>,
        comparison: &'a str,
    },
}

/// Returns initialization identity and any replay included in its publication.
struct InitializationResult {
    receipt: String,
    replay: Option<Value>,
}

/// Creates a fresh durable snapshot for one exact repository and scope.
#[inline]
pub fn initialize(
    repository_path: &Path,
    scopes: &[PathBuf],
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    initialize_with_inputs(
        repository_path,
        scopes,
        None,
        None,
        state_directory,
        process,
        clock,
    )
}

/// Creates a snapshot with explicitly reviewed source-site exclusions.
#[inline]
pub fn initialize_with_corrections(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    initialize_with_inputs(
        repository_path,
        scopes,
        correction_path,
        None,
        state_directory,
        process,
        clock,
    )
}

/// Creates a snapshot with a contract-authority profile and optional exclusions.
#[inline]
pub fn initialize_with_profile(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    profile_path: Option<&Path>,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    initialize_with_inputs(
        repository_path,
        scopes,
        correction_path,
        profile_path,
        state_directory,
        process,
        clock,
    )
}

/// Creates a pinned Git-diff audit from exact base and head commits.
#[expect(
    clippy::too_many_arguments,
    reason = "The initialization transaction keeps each persisted source and destination identity explicit"
)]
pub fn initialize_from_diff(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    profile_path: Option<&Path>,
    base_revision: &str,
    head_revision: &str,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    initialize_from_diff_comparison(
        repository_path,
        scopes,
        correction_path,
        profile_path,
        base_revision,
        head_revision,
        "exact",
        state_directory,
        process,
        clock,
    )
}

/// Creates a pinned Git-diff audit from provider-resolved exact commits.
#[expect(
    clippy::too_many_arguments,
    reason = "The immutable comparison and destination transaction remain explicit at this boundary"
)]
pub fn initialize_from_diff_comparison(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    profile_path: Option<&Path>,
    base_revision: &str,
    head_revision: &str,
    comparison: &str,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    if !matches!(comparison, "exact" | "merge-base") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Diff comparison must be 'exact' or 'merge-base'",
        ));
    }
    let base_revision = if comparison == "merge-base" {
        resolve_commit_oid_pair(repository_path, base_revision, head_revision, process)?
    } else {
        base_revision.to_owned()
    };
    Ok(initialize_with_persisted_profile(
        repository_path,
        scopes,
        correction_path,
        InitializationInputs {
            contract_profile: profile_path.map(read_contract_profile).transpose()?,
            replay: None,
            source: InitializationSource::Diff {
                base_revision: &base_revision,
                head_revision,
                base_ref: None,
                head_ref: None,
                comparison,
            },
        },
        state_directory,
        process,
        clock,
    )?
    .receipt)
}

/// Resolves one provider endpoint pair to a complete merge-base object ID.
fn resolve_commit_oid_pair(
    repository: &Path,
    base_revision: &str,
    head_revision: &str,
    process: &dyn Process,
) -> Result<String, AppError> {
    validate_commit_oid(base_revision)?;
    validate_commit_oid(head_revision)?;
    git_text(
        repository,
        &["merge-base", base_revision, head_revision],
        process,
    )
}

/// Resolves local refs once and initializes the same immutable Git comparison.
#[expect(
    clippy::too_many_arguments,
    reason = "Ref resolution keeps audit inputs and persisted transaction destinations explicit"
)]
pub fn initialize_from_refs(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    profile_path: Option<&Path>,
    base_ref: Option<&str>,
    head_ref: &str,
    comparison: &str,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let repository_path = fs::canonicalize(repository_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot access repository path",
            error,
        )
    })?;
    let (base_revision, head_revision, comparison, resolved_base_ref) =
        resolve_diff_revisions(&repository_path, base_ref, head_ref, comparison, process)?;
    Ok(initialize_with_persisted_profile(
        &repository_path,
        scopes,
        correction_path,
        InitializationInputs {
            contract_profile: profile_path.map(read_contract_profile).transpose()?,
            replay: None,
            source: InitializationSource::Diff {
                base_revision: &base_revision,
                head_revision: &head_revision,
                base_ref: resolved_base_ref.as_deref(),
                head_ref: Some(head_ref),
                comparison: &comparison,
            },
        },
        state_directory,
        process,
        clock,
    )?
    .receipt)
}

/// Resolves refs and a comparison rule into one immutable endpoint pair.
fn resolve_diff_revisions(
    repository: &Path,
    base_ref: Option<&str>,
    head_ref: &str,
    comparison: &str,
    process: &dyn Process,
) -> Result<(String, String, String, Option<String>), AppError> {
    if !matches!(comparison, "exact" | "merge-base") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Diff comparison must be 'exact' or 'merge-base'",
        ));
    }
    if comparison == "exact" && base_ref.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Exact diff comparison requires an explicit --base-ref",
        ));
    }
    let head = resolve_commit(repository, head_ref, process)?;
    let resolved_base = if let Some(base_ref) = base_ref {
        (
            base_ref.to_owned(),
            resolve_commit(repository, base_ref, process)?,
        )
    } else {
        infer_base_ref(repository, head_ref, &head, process)?
    };
    let base = if comparison == "merge-base" {
        git_text(
            repository,
            &["merge-base", &resolved_base.1, &head],
            process,
        )?
    } else {
        resolved_base.1.clone()
    };
    validate_commit_oid(&base)?;
    Ok((base, head, comparison.to_owned(), Some(resolved_base.0)))
}

/// Resolves one local ref to a complete commit without contacting a remote.
fn resolve_commit(
    repository: &Path,
    reference: &str,
    process: &dyn Process,
) -> Result<String, AppError> {
    if reference.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git refs must not be empty",
        ));
    }
    let revision = format!("{reference}^{{commit}}");
    let commit = git_text(
        repository,
        &["rev-parse", "--verify", "--end-of-options", &revision],
        process,
    )?;
    validate_commit_oid(&commit)?;
    Ok(commit)
}

/// Infers only a reliable integration base and rejects stacked ambiguity.
fn infer_base_ref(
    repository: &Path,
    head_ref: &str,
    head_commit: &str,
    process: &dyn Process,
) -> Result<(String, String), AppError> {
    let symbolic = git_optional_text(
        repository,
        &["rev-parse", "--symbolic-full-name", "--verify", head_ref],
        process,
    )?
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot infer a base for non-branch ref '{head_ref}'; supply --base-ref"),
        )
    })?;
    let local_branch = symbolic
        .strip_prefix("refs/heads/")
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Head ref '{head_ref}' is not a local branch; supply --base-ref"),
            )
        })?
        .to_owned();
    let configured_upstream = git_optional_text(
        repository,
        &[
            "for-each-ref",
            "--format=%(upstream)",
            &format!("refs/heads/{local_branch}"),
        ],
        process,
    )?;
    let configured_source_branch = git_optional_text(
        repository,
        &["config", "--get", &format!("branch.{local_branch}.merge")],
        process,
    )?
    .and_then(|reference| reference.strip_prefix("refs/heads/").map(str::to_owned));
    if let Some(configured) = configured_upstream
        && configured != symbolic
        && configured_source_branch.as_deref() != Some(local_branch.as_str())
    {
        let commit = resolve_commit(repository, &configured, process)?;
        return Ok((configured, commit));
    }

    let refs = git_text(
        repository,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
            "refs/remotes",
        ],
        process,
    )?;
    let mut ancestors = BTreeMap::<String, String>::new();
    let mut same_name_remote = None;
    for line in refs.lines() {
        let Some((reference, commit)) = line.split_once(' ') else {
            continue;
        };
        let full = reference.to_owned();
        if reference == symbolic || commit == head_commit {
            if reference
                .strip_prefix("refs/remotes/")
                .and_then(|tail| tail.split_once('/').map(|(_, branch)| branch))
                .is_some_and(|branch| branch == local_branch)
            {
                same_name_remote = Some(full);
            }
            continue;
        }
        let Some(merge_base) =
            git_optional_text(repository, &["merge-base", commit, head_commit], process)?
        else {
            continue;
        };
        if merge_base == commit {
            let is_same_name_remote = reference
                .strip_prefix("refs/remotes/")
                .and_then(|tail| tail.split_once('/').map(|(_, branch)| branch))
                .is_some_and(|branch| branch == local_branch);
            if !is_same_name_remote {
                ancestors
                    .entry(commit.to_owned())
                    .and_modify(|existing| {
                        if existing.starts_with("refs/remotes/") && full.starts_with("refs/heads/")
                        {
                            existing.clone_from(&full);
                        }
                    })
                    .or_insert(full);
            } else {
                same_name_remote = Some(full);
            }
        }
    }
    if ancestors.len() == 1 {
        let (commit, reference) = ancestors.into_iter().next().expect("length was checked");
        return Ok((reference, commit));
    }
    let mirror = same_name_remote.map_or_else(String::new, |branch| {
        format!(" The same-name remote-tracking branch '{branch}' is only a mirror and was not used as an integration base.")
    });
    let candidates = ancestors.values().cloned().collect::<Vec<_>>().join(", ");
    Err(fail(
        ss_ai_runtime::ErrorKind::AmbiguousInput,
        format!(
            "Cannot infer an integration base for local branch '{local_branch}'. Supply --base-ref explicitly. Ancestor branch candidates: [{}].{mirror}",
            if candidates.is_empty() {
                "none".to_owned()
            } else {
                candidates
            }
        ),
    ))
}

/// Runs one exact local Git query and returns trimmed UTF-8 output.
fn git_text(
    repository: &Path,
    arguments: &[&str],
    process: &dyn Process,
) -> Result<String, AppError> {
    let arguments = arguments
        .iter()
        .map(|value| (*value).to_owned())
        .collect::<Vec<_>>();
    let output = process.isolated_git(repository, &arguments)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git comparison resolution failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    let text = String::from_utf8(output.stdout)?.trim().to_owned();
    if text.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git comparison resolution returned no result",
        ));
    }
    Ok(text)
}

/// Runs a local Git query while preserving an ordinary no-result exit.
fn git_optional_text(
    repository: &Path,
    arguments: &[&str],
    process: &dyn Process,
) -> Result<Option<String>, AppError> {
    let arguments = arguments
        .iter()
        .map(|value| (*value).to_owned())
        .collect::<Vec<_>>();
    let output = process.isolated_git(repository, &arguments)?;
    if !output.success {
        if output.stderr.is_empty() {
            return Ok(None);
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git optional query failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    let text = String::from_utf8(output.stdout)?.trim().to_owned();
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

/// Requires complete SHA-1 or SHA-256 commit spelling.
fn validate_commit_oid(commit: &str) -> Result<(), AppError> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Git revision resolution produced a non-object ID '{commit}'"),
        ));
    }
    Ok(())
}

/// Exports one bounded page of ambiguity candidates before semantic batching begins.
pub fn review_candidates(
    state_directory: &Path,
    output: &Path,
    offset: usize,
    count: usize,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let count = candidate_page_count(count)?;
    // Read-only candidate export validates persisted snapshot integrity without rehashing every source file per page.
    let loaded = load(state_directory, clock)?;
    let all_candidates = loaded
        .inventory
        .assertions
        .iter()
        .filter(|assertion| assertion.candidate_kind().is_some())
        .collect::<Vec<_>>();
    let total = all_candidates.len();
    if (total == 0 && offset > 0) || (total > 0 && offset >= total) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Candidate review offset {offset} is out of range for {total} candidates"),
        ));
    }
    let end = offset.saturating_add(count.get()).min(total);
    let mut page = all_candidates
        .get(offset..end)
        .unwrap_or_default()
        .iter()
        .map(|assertion| candidate_entry(assertion))
        .collect::<Vec<_>>();
    let output = output_path(output)?;
    reject_source_alias(&output, &loaded.inventory)?;
    reject_state_destination(output.as_path(), output.as_path(), state_directory)?;
    let transaction = FileTransaction::open(&output, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Candidate review output already exists",
        ));
    }
    let (record, bytes) = bounded_candidate_page(
        &loaded.state,
        loaded.inventory.assertions.len(),
        total,
        offset,
        &mut page,
    )?;
    transaction.write_bytes(&bytes)?;
    Ok(record.to_string())
}

/// Reinitializes the same immutable audit inputs with reviewed exclusions and safe replay.
pub fn reinitialize(
    source_state_directory: &Path,
    correction_path: &Path,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let source = load_fresh(source_state_directory, clock)?;
    let repository_path = PathBuf::from(&source.state.repository_root);
    let scope_paths = source
        .state
        .scope_paths
        .iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let profile = source.inventory.contract_profile.clone();
    let selection = source.inventory.selection.as_ref().map(|selection| {
        (
            selection.base_revision.clone(),
            selection.head_revision.clone(),
            selection.base_ref.clone(),
            selection.head_ref.clone(),
            selection.comparison.clone(),
        )
    });
    let source_classifications = source.journal.into_rows();
    let source_kind = match selection.as_ref() {
        Some((base_revision, head_revision, base_ref, head_ref, comparison)) => {
            InitializationSource::Diff {
                base_revision,
                head_revision,
                base_ref: base_ref.as_deref(),
                head_ref: head_ref.as_deref(),
                comparison,
            }
        }
        None => InitializationSource::WorkingTree,
    };
    let initialized = initialize_with_persisted_profile(
        &repository_path,
        &scope_paths,
        Some(correction_path),
        InitializationInputs {
            contract_profile: profile,
            replay: Some(InitializationReplay {
                source_assertions: &source.inventory.assertions,
                source_tests: &source.inventory.tests,
                classifications: source_classifications,
            }),
            source: source_kind,
        },
        state_directory,
        process,
        clock,
    )?;
    let replay = initialized.replay.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Reinitialization did not produce a replay receipt",
        )
    })?;
    let mut receipt = serde_json::from_str::<Value>(&initialized.receipt)?;
    // Strip nested continuation fields so only the replay-aware top-level receipt directs the workflow.
    if let Some(object) = receipt.as_object_mut() {
        _ = object.remove("nextAction");
        _ = object.remove("finalResponseAllowed");
        _ = object.remove("directive");
    }
    let next_action = replay
        .get("nextAction")
        .and_then(Value::as_str)
        .unwrap_or("next-batch");
    let directive = if next_action == "report" {
        "The corrected denominator is immutable and no unclassified assertions remain. Reconcile test discovery (or record an unavailable-runner limitation) if not yet done, then run report to complete the audit."
    } else {
        "The corrected denominator is immutable. Review the replay exclusions and revalidation keys, then run next-batch to continue semantic classification."
    };
    Ok(json!({
        "reinitialized": receipt,
        "replay": replay,
        "nextAction": next_action,
        "finalResponseAllowed": false,
        "directive": directive
    })
    .to_string())
}

/// Owns the single initialization transaction and immutable profile binding.
fn initialize_with_inputs(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    profile_path: Option<&Path>,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    Ok(initialize_with_persisted_profile(
        repository_path,
        scopes,
        correction_path,
        InitializationInputs {
            contract_profile: profile_path.map(read_contract_profile).transpose()?,
            replay: None,
            source: InitializationSource::WorkingTree,
        },
        state_directory,
        process,
        clock,
    )?
    .receipt)
}

/// Publishes an audit with an already validated in-memory contract profile.
fn initialize_with_persisted_profile(
    repository_path: &Path,
    scopes: &[PathBuf],
    correction_path: Option<&Path>,
    inputs: InitializationInputs<'_>,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<InitializationResult, AppError> {
    let repository_path = fs::canonicalize(repository_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot access repository path",
            error,
        )
    })?;
    let state_directory = output_path(&state_directory.join(".initialize-marker"))?
        .parent()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "State directory requires a path",
            )
        })?
        .to_owned();
    let (repository_root, repository_revision, revision_kind) =
        repository_identity(&repository_path, process)?;
    if state_directory.starts_with(&repository_root) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Audit state directory must be outside the repository",
        ));
    }
    prepare_state_directory(&state_directory)?;
    let state_transaction =
        FileTransaction::open(&state_directory.join("audit-state.json"), clock)?;
    if state_transaction.read_bytes()?.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Audit state directory already has an audit state",
        ));
    }
    let (scopes, repository_revision, mut inventory, index) = match inputs.source {
        InitializationSource::WorkingTree => {
            let scopes = normalize_scopes(&repository_root, scopes)?;
            let (inventory, index) = inventory(
                &repository_root,
                &repository_revision,
                revision_kind,
                &scopes,
            )?;
            (scopes, repository_revision, inventory, index)
        }
        InitializationSource::Diff {
            base_revision,
            head_revision,
            base_ref,
            head_ref,
            comparison,
        } => {
            if revision_kind != RevisionKind::Git {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Pinned test-audit comparisons require a Git repository",
                ));
            }
            let scopes = normalize_commit_scopes(&repository_root, scopes)?;
            let (inventory, index) = inventory_from_commits(
                &repository_root,
                DiffEndpoints {
                    base_revision,
                    head_revision,
                    base_ref,
                    head_ref,
                    comparison,
                },
                &scopes,
                process,
            )?;
            (scopes, head_revision.to_owned(), inventory, index)
        }
    };
    if let Some(correction_path) = correction_path {
        apply_corrections(&mut inventory, correction_path, &repository_revision)?;
    }
    inventory.contract_profile = inputs.contract_profile;
    if let Some(profile) = inventory.contract_profile.as_ref() {
        validate_contract_profile_batch_budget(profile)?;
        validate_contract_profile_sources(profile, &index)?;
    }
    let index_bytes = index_lines(&index)?;
    inventory.tool_version.clear();
    inventory.tool_version.push_str(env!("CARGO_PKG_VERSION"));
    inventory.rubric_version.clear();
    inventory.rubric_version.push_str(RUBRIC_VERSION);
    inventory.content_sha256 = content_digest(&inventory, &index_bytes)?;
    let inventory_material = to_vec_pretty(&inventory)?;
    let audit_id = digest(&inventory_material);
    inventory.audit_id.clear();
    inventory
        .audit_id
        .push_str(audit_id.get(..AUDIT_ID_HEX_CHARACTERS).unwrap_or_default());
    // Ensure initialization never publishes an inventory that its own state reader rejects.
    validate_inventory(&inventory)?;
    let inventory_bytes = to_vec_pretty(&inventory)?;
    let snapshot_sha256 = digest(&inventory_bytes);
    let index_sha256 = digest(&index_bytes);
    let state = AuditState {
        schema_version: AUDIT_STATE_SCHEMA_VERSION,
        audit_id: inventory.audit_id.clone(),
        snapshot_sha256,
        index_sha256,
        repository_root: repository_root
            .to_str()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Repository path must be UTF-8",
                )
            })?
            .to_owned(),
        repository_revision: repository_revision.clone(),
        revision_kind,
        scope_paths: scopes,
        tool_version: inventory.tool_version.clone(),
        rubric_version: inventory.rubric_version.clone(),
        contract_profile_sha256: contract_profile_digest(inventory.contract_profile.as_ref())?,
        content_sha256: inventory.content_sha256.clone(),
        scanned_at: clock.now().to_string(),
        test_count: inventory.denominator_test_count(),
        assertion_count: inventory.assertions.len(),
    };
    let (replayed_classifications, replay) = if let Some(replay) = inputs.replay {
        let (classifications, summary) = prepare_replayed_classifications(
            &inventory,
            &index,
            replay.source_assertions,
            replay.source_tests,
            replay.classifications,
        )?;
        (classifications, Some(summary))
    } else {
        (Vec::new(), None)
    };
    let journal = ClassificationJournal {
        schema_version: AUDIT_STATE_SCHEMA_VERSION,
        audit_id: state.audit_id.clone(),
        snapshot_sha256: state.snapshot_sha256.clone(),
        content_sha256: state.content_sha256.clone(),
        index_sha256: state.index_sha256.clone(),
        tool_version: state.tool_version.clone(),
        rubric_version: state.rubric_version.clone(),
        contract_profile_sha256: state.contract_profile_sha256.clone(),
        classifications: replayed_classifications,
    };
    write_bytes(
        &state_directory.join("inventory.json"),
        &inventory_bytes,
        clock,
    )?;
    write_bytes(
        &state_directory.join("search-index.jsonl"),
        &index_bytes,
        clock,
    )?;
    write_json(
        &state_directory.join("classifications.json"),
        &journal,
        clock,
    )?;
    // The state record marks the audit ready only after its required inputs exist.
    state_transaction.write_bytes(&to_vec_pretty(&state)?)?;
    let candidate_count = inventory
        .assertions
        .iter()
        .filter(|assertion| assertion.candidate_kind().is_some())
        .count();
    let (next_action, directive) = initialize_transition(candidate_count, state.assertion_count);
    let receipt = json!({
        "schemaVersion": AUDIT_STATE_SCHEMA_VERSION,
        "stateDirectory": output_path_text(&state_directory)?,
        "paths": state_paths(&state_directory)?,
        "auditId": state.audit_id,
        "snapshotSha256": state.snapshot_sha256,
        "contentSha256": state.content_sha256,
        "indexSha256": state.index_sha256,
        "toolVersion": state.tool_version,
        "rubricVersion": state.rubric_version,
        "contractProfileSha256": state.contract_profile_sha256,
        "repositoryRevision": repository_revision,
        "revisionKind": revision_kind,
        "testCount": state.test_count,
        "assertionCount": state.assertion_count,
        "candidateCount": candidate_count,
        "fileCount": inventory.files.len(),
        "selection": inventory.selection,
        "diagnosticCount": inventory.diagnostics.len(),
        "correctionCount": inventory.corrections.len(),
        "sourceRoles": SOURCE_ROLES,
        "nextAction": next_action,
        "finalResponseAllowed": false,
        "directive": directive,
    })
    .to_string();
    Ok(InitializationResult { receipt, replay })
}

/// Validates the bounded page size for candidate-review exports.
fn candidate_page_count(count: usize) -> Result<NonZeroUsize, AppError> {
    NonZeroUsize::new(count)
        .filter(|count| count.get() <= MAX_BATCH_SIZE)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Candidate review page size must be between 1 and {MAX_BATCH_SIZE}"),
            )
        })
}

/// Computes the workflow transition immediately after immutable initialization.
fn initialize_transition(
    candidate_count: usize,
    assertion_count: usize,
) -> (&'static str, &'static str) {
    if candidate_count > 0 {
        (
            "review-candidates",
            "Review all candidate pages with review-candidates before exporting the first assertion batch.",
        )
    } else if assertion_count == 0 {
        (
            "report",
            "No assertions are in scope. Reconcile test discovery (or record an unavailable-runner limitation) to confirm no scanner omission, then run report to complete the audit.",
        )
    } else {
        (
            "next-batch",
            "No inventory candidates require review. Reconcile test discovery and export the first assertion batch with next-batch.",
        )
    }
}

/// Formats one candidate entry with the exact source identity needed for exclusion records.
fn candidate_entry(assertion: &AssertionSite) -> Value {
    json!({
        "assertionId": assertion.id,
        "path": assertion.path,
        "line": assertion.line,
        "endLine": assertion.end_line,
        "expression": assertion.expression,
        "fileSha256": assertion.file_sha256,
        "scannerKind": assertion.kind,
        "testTraitCallback": assertion.test_trait_callback,
        "suggestedDisposition": {
            "candidateRole": if matches!(
                assertion.candidate_kind(),
                Some(CandidateKind::TraitCallback)
            ) {
                "faultInjection"
            } else {
                "fixtureSetup"
            },
            "candidateDisposition": "excluded",
            "reason": candidate_review_hint(assertion)
        }
    })
}

/// Shrinks a candidate page to fit the serialized byte budget while keeping at least one candidate so pagination always advances.
fn bounded_candidate_page(
    state: &AuditState,
    assertion_count: usize,
    total: usize,
    offset: usize,
    page: &mut Vec<Value>,
) -> Result<(Value, Vec<u8>), AppError> {
    loop {
        let end = offset.saturating_add(page.len());
        let remaining = total.saturating_sub(end);
        let next_offset = (remaining > 0).then_some(end);
        let (next_action, directive) =
            candidate_review_transition(total, remaining, end, assertion_count);
        let record = json!({
            "schemaVersion": CANDIDATE_REVIEW_SCHEMA_VERSION,
            "auditId": state.audit_id,
            "snapshotSha256": state.snapshot_sha256,
            "repositoryRevision": state.repository_revision,
            "candidateCount": total,
            "offset": offset,
            "pageCount": page.len(),
            "remaining": remaining,
            "nextOffset": next_offset,
            "nextAction": next_action,
            "finalResponseAllowed": false,
            "directive": directive,
            "candidates": page
        });
        let bytes = to_vec_pretty(&record)?;
        if bytes.len() <= MAX_CANDIDATE_PAGE_BYTES || page.len() <= 1 {
            return Ok((record, bytes));
        }
        _ = page.pop();
    }
}

/// Computes the workflow transition after exporting one bounded candidate page.
fn candidate_review_transition(
    total_candidates: usize,
    remaining: usize,
    next_offset: usize,
    assertion_count: usize,
) -> (&'static str, String) {
    if remaining > 0 {
        (
            "review-candidates",
            format!(
                "Review this candidate page, then run review-candidates with --offset {next_offset} until remaining is 0. Record confirmed fixtureSetup, faultInjection, or cleanup exclusions in inventory-corrections.json."
            ),
        )
    } else if total_candidates > 0 {
        (
            "next-batch",
            "Final candidate page exported. Finish reviewing these candidates; if any are confirmed fixtureSetup, faultInjection, or cleanup exclusions, write inventory-corrections.json and run reinitialize; otherwise reconcile discovery and run next-batch to start semantic classification.".to_owned(),
        )
    } else if assertion_count == 0 {
        (
            "report",
            "No candidates or assertions are in scope. Reconcile test discovery (or record an unavailable-runner limitation) to confirm no scanner omission, then run report to complete the audit."
                .to_owned(),
        )
    } else {
        (
            "next-batch",
            "No candidates require review. Reconcile discovery and run next-batch to start semantic classification.".to_owned(),
        )
    }
}

/// Names the bounded review prompt without deciding a candidate's disposition.
fn candidate_review_hint(assertion: &AssertionSite) -> String {
    match assertion.candidate_kind() {
        Some(CandidateKind::TraitCallback) => {
            "Determine whether this test-local trait callback deliberately returns an error or panics for the code under test to handle, or independently checks callback arguments or behavior; use a faultInjection correction only for the former".to_owned()
        }
        Some(CandidateKind::FallibleValue) => {
            "Determine whether the method extracts recognized fixture or synchronization state or observes an API result; omit correction for a genuine observation".to_owned()
        }
        Some(CandidateKind::UnexpectedBranch) => {
            "Determine whether this control-flow branch deliberately supplies a fault for the code under test to handle or rejects an unexpected production state; omit correction for a genuine observation".to_owned()
        }
        None => unreachable!("candidate guidance requires a native candidate"),
    }
}

/// Prepares source-identical accepted judgments before corrected publication.
fn prepare_replayed_classifications(
    target_inventory: &Inventory,
    target_index: &[IndexEntry],
    source_assertions: &[AssertionSite],
    source_tests: &[TestCase],
    classifications: Vec<Classification>,
) -> Result<(Vec<Classification>, Value), AppError> {
    let old_assertions = source_assertions
        .iter()
        .map(|assertion| (assertion.id.as_str(), assertion_source_key(assertion)))
        .collect::<BTreeMap<_, _>>();
    let target_assertions = target_inventory
        .assertions
        .iter()
        .map(|assertion| (assertion_source_key(assertion), assertion))
        .collect::<BTreeMap<_, _>>();
    let old_tests = source_tests
        .iter()
        .map(|test| (test.id.as_str(), test_source_key(test)))
        .collect::<BTreeMap<_, _>>();
    let target_tests = target_inventory
        .tests
        .iter()
        .map(|test| (test_source_key(test), test.id.as_str()))
        .collect::<BTreeMap<_, _>>();
    let valid_test_ids = target_inventory
        .tests
        .iter()
        .map(|test| test.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut replayed = Vec::new();
    let mut excluded = Vec::new();
    let mut revalidation = Vec::new();
    for mut classification in classifications {
        let Some(old_key) = old_assertions.get(classification.assertion_id.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Source classification journal references an assertion absent from inventory",
            ));
        };
        if classification.judgment_basis != JudgmentBasis::PredicateEvidence {
            // Reinitialization must not preserve shortcut-derived provenance
            // (pathPrediction or template) into a corrected run.
            excluded.push(json!({
                "assertionId": classification.assertion_id,
                "sourceKey": old_key,
                "disposition": "excludedShortcutProvenance"
            }));
            continue;
        }
        let Some(target_assertion) = target_assertions.get(old_key) else {
            excluded.push(json!({
                "assertionId": classification.assertion_id,
                "sourceKey": old_key,
                "disposition": "excludedByCorrection"
            }));
            continue;
        };
        classification.assertion_id.clone_from(&target_assertion.id);
        let old_callers = take(&mut classification.calling_test_ids);
        for old_id in old_callers {
            let new_id = match replayed_caller_id(&old_id, &old_tests, &target_tests) {
                Ok(new_id) => new_id,
                Err(ReplayedCallerIdentityError::MissingSourceIdentity) => {
                    revalidation.push(json!({
                        "sourceKey": old_key,
                        "field": "callingTestIds",
                        "oldTestId": old_id,
                        "reason": "old caller identity is absent from source inventory"
                    }));
                    continue;
                }
                Err(ReplayedCallerIdentityError::MissingCorrectedIdentity) => {
                    revalidation.push(json!({
                        "sourceKey": old_key,
                        "field": "callingTestIds",
                        "oldTestId": old_id,
                        "reason": "source-identical caller is absent from corrected inventory"
                    }));
                    continue;
                }
            };
            classification.calling_test_ids.push(new_id.to_owned());
        }
        let old_perspectives = take(&mut classification.test_perspectives);
        for mut perspective in old_perspectives {
            let new_id = match replayed_caller_id(
                perspective.test_id.as_str(),
                &old_tests,
                &target_tests,
            ) {
                Ok(new_id) => new_id,
                Err(ReplayedCallerIdentityError::MissingSourceIdentity) => {
                    revalidation.push(json!({
                        "sourceKey": old_key,
                        "field": "testPerspectives",
                        "oldTestId": perspective.test_id,
                        "reason": "perspective caller identity is absent from source inventory"
                    }));
                    continue;
                }
                Err(ReplayedCallerIdentityError::MissingCorrectedIdentity) => {
                    revalidation.push(json!({
                        "sourceKey": old_key,
                        "field": "testPerspectives",
                        "oldTestId": perspective.test_id,
                        "reason": "source-identical perspective caller is absent from corrected inventory"
                    }));
                    continue;
                }
            };
            perspective.test_id.clear();
            perspective.test_id.push_str(new_id);
            classification.test_perspectives.push(perspective);
        }
        validate_classification(
            &classification,
            target_assertion,
            &valid_test_ids,
            target_index,
            target_inventory.contract_profile.as_ref(),
        )?;
        replayed.push(classification);
    }
    if !revalidation.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Cannot replay {} classifications with missing source-identical caller identities; revalidation required",
                revalidation.len()
            ),
        ));
    }
    replayed.sort_by(|left, right| left.assertion_id.cmp(&right.assertion_id));
    let replayed_count = replayed.len();
    let summary = json!({
        "replayedCount": replayed_count,
        "excludedByCorrection": excluded,
        "requiresRevalidation": revalidation,
        "remaining": target_inventory.assertions.len().saturating_sub(replayed_count),
        "nextAction": if replayed_count == target_inventory.assertions.len() { "report" } else { "next-batch" }
    });
    Ok((replayed, summary))
}

/// Resolves one old caller ID to the source-identical ID in the corrected inventory.
fn replayed_caller_id<'a>(
    old_id: &str,
    old_tests: &BTreeMap<&str, String>,
    target_tests: &BTreeMap<String, &'a str>,
) -> Result<&'a str, ReplayedCallerIdentityError> {
    let test_key = old_tests
        .get(old_id)
        .ok_or(ReplayedCallerIdentityError::MissingSourceIdentity)?;
    target_tests
        .get(test_key)
        .copied()
        .ok_or(ReplayedCallerIdentityError::MissingCorrectedIdentity)
}

/// Identifies an assertion independently from audit-local IDs.
pub(crate) fn assertion_source_key(assertion: &AssertionSite) -> String {
    source_site_key(
        &assertion.path,
        assertion.line,
        assertion.end_line,
        assertion.column,
        &assertion.file_sha256,
        &assertion.expression,
    )
}

/// Identifies an excluded correction with the same source-site identity.
pub(crate) fn correction_source_key(correction: &InventoryCorrection) -> String {
    source_site_key(
        &correction.path,
        correction.line,
        correction.end_line,
        correction.column,
        &correction.file_sha256,
        &correction.expression,
    )
}

/// Formats the canonical active-or-excluded source-site identity.
fn source_site_key(
    path: &str,
    line: NonZeroUsize,
    end_line: usize,
    column: NonZeroUsize,
    file_sha256: &str,
    expression: &str,
) -> String {
    format!("{path}:{line}-{end_line}:{column}:{file_sha256}:{expression}")
}

/// Identifies a test independently from audit-local IDs.
fn test_source_key(test: &TestCase) -> String {
    format!(
        "{}:{}:{}:{}",
        test.path, test.line, test.end_line, test.name
    )
}

/// Validates one agent-authored product and interface authority profile.
pub(crate) fn read_contract_profile(path: &Path) -> Result<ContractProfile, AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot inspect contract profile '{}'", path.display()),
            error,
        )
    })?;
    if !metadata.is_file() || metadata.len() > MAX_CORRECTION_BYTES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Contract profile '{}' must be a bounded regular file",
                path.display()
            ),
        ));
    }
    let mut profile: RawContractProfile = parse_json(&fs::read(path)?, "contract profile")?;
    if profile.schema_version != 3 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Unsupported contract profile schema version {}",
                profile.schema_version
            ),
        ));
    }
    if profile.name.trim().is_empty()
        || profile.interface.trim().is_empty()
        || profile.audience.trim().is_empty()
        || profile.entry_points.is_empty()
        || profile
            .entry_points
            .iter()
            .any(|entry_point| entry_point.trim().is_empty())
        || profile
            .internal_surfaces
            .iter()
            .any(|surface| surface.trim().is_empty())
        || profile
            .unresolved
            .iter()
            .any(|unresolved| unresolved.trim().is_empty())
        || profile.subject_scopes.is_empty()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Contract profile name, interface, audience, entry points, and unresolved records must be meaningful",
        ));
    }
    for (label, values) in [
        ("entry points", profile.entry_points.as_slice()),
        ("internal surfaces", profile.internal_surfaces.as_slice()),
        ("unresolved sources", profile.unresolved.as_slice()),
    ] {
        let unique = values.iter().map(String::as_str).collect::<BTreeSet<_>>();
        if unique.len() != values.len() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Contract profile repeats a {label} value"),
            ));
        }
    }
    let subject_ids = validate_contract_subject_scopes(&mut profile.subject_scopes)?;
    let mut ids = BTreeSet::new();
    for authority in &profile.authorities {
        if authority.id.trim().is_empty()
            || authority.path_prefix.trim().is_empty()
            || authority.interface.trim().is_empty()
            || authority.authority.trim().is_empty()
            || authority.scope.trim().is_empty()
            || authority.subject_scope_ids.is_empty()
            || !ids.insert(authority.id.as_str())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' has incomplete or duplicate fields",
                    authority.id
                ),
            ));
        }
        let mut identifier = authority.id.chars();
        if !identifier
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
            || !identifier.all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
            })
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' has an unsupported identifier",
                    authority.id
                ),
            ));
        }
        if authority.path_prefix.starts_with('/')
            || authority.path_prefix.contains('\\')
            || Path::new(&authority.path_prefix)
                .components()
                .any(|component| {
                    matches!(
                        component,
                        Component::Prefix(_) | Component::RootDir | Component::ParentDir
                    )
                })
            || authority
                .source_roles
                .iter()
                .any(|role| role.trim().is_empty())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' uses a non-repository-relative path or empty source role",
                    authority.id
                ),
            ));
        }
        let roles = authority
            .source_roles
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if roles.len() != authority.source_roles.len() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' repeats a source role",
                    authority.id
                ),
            ));
        }
        let bound_subjects = authority
            .subject_scope_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if bound_subjects.len() != authority.subject_scope_ids.len()
            || authority
                .subject_scope_ids
                .iter()
                .any(|subject_id| !subject_ids.contains(subject_id.as_str()))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' lists a subject scope ID more than once or references an undefined subject scope",
                    authority.id
                ),
            ));
        }
        if authority
            .source_roles
            .iter()
            .any(|role| !SOURCE_ROLES.contains(&role.as_str()))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' uses an unsupported source role; accepted roles: {}",
                    authority.id,
                    SOURCE_ROLES.join(", ")
                ),
            ));
        }
        if !matches!(
            authority.purpose.as_str(),
            "behavioralDesign" | "implementation" | "cliHelp" | "schema"
        ) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' uses unsupported purpose '{}'; accepted purposes: behavioralDesign, implementation, cliHelp, schema",
                    authority.id, authority.purpose
                ),
            ));
        }
        if authority.documentation_scope == DocumentationScope::External
            && authority.purpose == "implementation"
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "External contract authority rule '{}' cannot have implementation purpose",
                    authority.id
                ),
            ));
        }
        if authority.documentation_scope == DocumentationScope::External
            && authority.source_roles.iter().any(|role| {
                matches!(
                    role.as_str(),
                    "rustItemDoc" | "rustTraitDoc" | "rustPrivateModuleDoc"
                )
            })
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "External contract authority rule '{}' cannot admit private Rustdoc roles",
                    authority.id
                ),
            ));
        }
        if authority.interface != profile.interface {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' targets interface '{}', not profile interface '{}'",
                    authority.id, authority.interface, profile.interface
                ),
            ));
        }
    }
    for (position, left) in profile.authorities.iter().enumerate() {
        for right in profile.authorities.iter().skip(position.saturating_add(1)) {
            let overlapping = left.path_prefix == right.path_prefix
                && (left.source_roles.is_empty()
                    || right.source_roles.is_empty()
                    || left
                        .source_roles
                        .iter()
                        .any(|role| right.source_roles.contains(role)));
            let same_specificity = left.source_roles.is_empty() == right.source_roles.is_empty();
            if overlapping && same_specificity {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Contract authority rules '{}' and '{}' have ambiguous matching provenance",
                        left.id, right.id
                    ),
                ));
            }
        }
    }
    validate_cli_help_evidence(&profile)?;
    Ok(ContractProfile {
        schema_version: profile.schema_version,
        name: profile.name,
        interface: profile.interface,
        audience: profile.audience,
        entry_points: profile.entry_points,
        internal_surfaces: profile.internal_surfaces,
        subject_scopes: profile.subject_scopes,
        authorities: profile.authorities,
        cli_help: profile.cli_help,
        unresolved: profile.unresolved,
    })
}

/// Validates and canonicalizes governed subject IDs and repository-relative roots.
fn validate_contract_subject_scopes(
    subjects: &mut [ContractSubjectScope],
) -> Result<BTreeSet<String>, AppError> {
    let mut subject_ids = BTreeSet::new();
    let mut subject_paths = BTreeSet::new();
    for subject in subjects {
        let original_path = subject.path_prefix.clone();
        let path = normalized_repository_relative_path(&original_path);
        if subject.id.trim().is_empty()
            || original_path.trim().is_empty()
            || original_path.starts_with('/')
            || original_path.contains('\\')
            || Path::new(&original_path).components().any(|component| {
                matches!(
                    component,
                    Component::Prefix(_) | Component::RootDir | Component::ParentDir
                )
            })
            || !subject_ids.insert(subject.id.clone())
            || !subject_paths.insert(path.clone())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract subject scope '{}' has an incomplete, duplicate, or non-repository-relative definition",
                    subject.id
                ),
            ));
        }
        let mut identifier = subject.id.chars();
        if !identifier
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
            || !identifier.all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
            })
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract subject scope '{}' has an unsupported identifier",
                    subject.id
                ),
            ));
        }
        subject.path_prefix = path;
    }
    Ok(subject_ids)
}

/// Produces the slash-delimited spelling used by profile inheritance matching.
fn normalized_repository_relative_path(path: &str) -> String {
    let components = path
        .split('/')
        .filter(|component| !matches!(*component, "" | "."))
        .collect::<Vec<_>>();
    if components.is_empty() {
        ".".to_owned()
    } else {
        components.join("/")
    }
}

/// Validates reviewed CLI help provenance without executing audited code.
fn validate_cli_help_evidence(profile: &RawContractProfile) -> Result<(), AppError> {
    let Some(help) = &profile.cli_help else {
        return Ok(());
    };
    if help.evidence_path.trim().is_empty()
        || help.command.trim().is_empty()
        || help.build_provenance.trim().is_empty()
        || help.limitations.iter().any(|item| item.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "CLI help evidence requires a nonblank snapshot path, command, build provenance, and limitations",
        ));
    }
    if !matches!(help.capture.as_str(), "executed" | "checkedInDeclaration") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "CLI help capture must be executed or checkedInDeclaration",
        ));
    }
    if help.capture == "checkedInDeclaration" && help.limitations.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Checked-in CLI help declarations require an explicit execution limitation",
        ));
    }
    let matching_rule = profile.authorities.iter().any(|rule| {
        rule.purpose == "cliHelp"
            && rule.interface == profile.interface
            && profile_path_matches(&help.evidence_path, &rule.path_prefix)
    });
    if !matching_rule {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "CLI help evidence requires one cliHelp authority rule for the audited interface and evidence path",
        ));
    }
    Ok(())
}

/// Requires every declared authority rule to match indexed source provenance.
fn validate_contract_profile_sources(
    profile: &ContractProfile,
    index: &[IndexEntry],
) -> Result<(), AppError> {
    for rule in &profile.authorities {
        let matched = index.iter().any(|entry| {
            profile_path_matches(&entry.path, &rule.path_prefix)
                && (rule.source_roles.is_empty() || rule.source_roles.contains(&entry.source_role))
        });
        if !matched {
            let available = index
                .iter()
                .filter(|entry| profile_path_matches(&entry.path, &rule.path_prefix))
                .map(|entry| entry.source_role.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let available = if available.is_empty() {
                "none; no indexed source matches this path prefix".to_owned()
            } else {
                available.join(", ")
            };
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Contract authority rule '{}' does not match any indexed source for path prefix '{}' and roles [{}]; roles available under that path: {}",
                    rule.id,
                    rule.path_prefix,
                    rule.source_roles.join(", "),
                    available
                ),
            ));
        }
    }
    if let Some(help) = &profile.cli_help {
        let help_entries = index
            .iter()
            .filter(|entry| entry.path == help.evidence_path)
            .collect::<Vec<_>>();
        if help_entries.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "CLI help evidence path '{}' is not present in the immutable evidence index",
                    help.evidence_path
                ),
            ));
        }
        let resolves_to_cli_help = help_entries.iter().any(|entry| {
            citation_authority(Some(profile), entry).is_some_and(|rule| {
                rule.admissible && rule.purpose == "cliHelp" && rule.interface == profile.interface
            })
        });
        if !resolves_to_cli_help {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "CLI help evidence path '{}' does not resolve to an admissible cliHelp authority rule for its indexed source roles",
                    help.evidence_path
                ),
            ));
        }
    }
    Ok(())
}

/// Hashes the explicit profile independently from checkout paths.
pub(crate) fn contract_profile_digest(
    profile: Option<&ContractProfile>,
) -> Result<String, AppError> {
    Ok(match profile {
        Some(profile) => digest(&to_vec_pretty(profile)?),
        None => digest(b"unresolved-contract-profile"),
    })
}

/// Hashes source-owned inventory content without checkout-specific absolute paths.
fn content_digest(inventory: &Inventory, index_bytes: &[u8]) -> Result<String, AppError> {
    Ok(digest(&to_vec_pretty(&json!({
        "repositoryRevision": inventory.repository_revision,
        "scopePaths": inventory.scope_paths,
        "files": inventory.files,
        "tests": inventory.tests,
        "assertions": inventory.assertions,
        "diagnostics": inventory.diagnostics,
        "corrections": inventory.corrections,
        "selection": inventory.selection,
        "indexSha256": digest(index_bytes),
    }))?))
}

/// Binds exact source predicates to the corrected inventory before publication.
fn apply_corrections(
    inventory: &mut Inventory,
    path: &Path,
    repository_revision: &str,
) -> Result<(), AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot inspect inventory correction '{}'", path.display()),
            error,
        )
    })?;
    if !metadata.is_file() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Inventory correction '{}' must be a regular file",
                path.display()
            ),
        ));
    }
    if metadata.len() > MAX_CORRECTION_BYTES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Inventory correction '{}' exceeds the bounded input size",
                path.display()
            ),
        ));
    }
    let request: InventoryCorrectionRequest = parse_json(&fs::read(path)?, "inventory correction")?;
    require_version(request.schema_version, "inventory correction")?;
    if request.repository_revision != repository_revision {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            format!(
                "Inventory correction targets revision '{}', not audited revision '{}'",
                request.repository_revision, repository_revision
            ),
        ));
    }
    let mut corrected = BTreeSet::new();
    for draft in request.corrections {
        let path = draft.path.replace('\\', "/");
        if path.is_empty() || draft.reason.trim().is_empty() || draft.expression.trim().is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Inventory correction fields path, expression, and reason must be nonempty",
            ));
        }
        if matches!(
            draft.candidate_role,
            CandidateRole::Observation | CandidateRole::Unresolved
        ) || draft.candidate_disposition != CandidateDisposition::Excluded
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Inventory corrections must identify fixtureSetup, faultInjection, or cleanup and exclude the candidate",
            ));
        }
        let matching = inventory
            .assertions
            .iter()
            .filter(|assertion| {
                assertion.path == path
                    && assertion.line == draft.line
                    && assertion.end_line == draft.end_line
                    && assertion.expression == draft.expression
            })
            .collect::<Vec<_>>();
        let [assertion] = matching.as_slice() else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Inventory correction does not match exactly one assertion at '{}:{}-{}'",
                    path, draft.line, draft.end_line
                ),
            ));
        };
        if !corrected.insert(assertion.id.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Inventory correction repeats assertion '{}'", assertion.id),
            ));
        }
        inventory.corrections.push(InventoryCorrection {
            assertion_id: assertion.id.clone(),
            path: assertion.path.clone(),
            line: assertion.line,
            end_line: assertion.end_line,
            column: assertion.column,
            expression: assertion.expression.clone(),
            file_sha256: assertion.file_sha256.clone(),
            candidate_role: draft.candidate_role,
            candidate_disposition: draft.candidate_disposition,
            reason: draft.reason,
        });
        inventory.diagnostics.push(ScanDiagnostic {
            kind: "inventoryCorrection".to_owned(),
            path: assertion.path.clone(),
            line: Some(assertion.line.get()),
            detail: format!(
                "Assertion '{}' was excluded from this audit: {}",
                assertion.id,
                inventory
                    .corrections
                    .last()
                    .map_or("", |correction| &correction.reason)
            ),
        });
    }
    if corrected.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Inventory correction must name at least one source assertion",
        ));
    }
    inventory
        .assertions
        .retain(|assertion| !corrected.contains(&assertion.id));
    for test in &mut inventory.tests {
        test.direct_assertion_ids
            .retain(|assertion_id| !corrected.contains(assertion_id));
        test.shared_assertion_ids
            .retain(|assertion_id| !corrected.contains(assertion_id));
    }
    Ok(())
}

/// Requires a new state directory so initialization cannot mix source snapshots.
fn prepare_state_directory(path: &Path) -> Result<(), AppError> {
    fs::create_dir_all(path)?;
    let has_entries = fs::read_dir(path)?.next().transpose()?.is_some();
    if has_entries {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Audit state directory must be empty or absent",
        ));
    }
    Ok(())
}

/// Keeps stored scopes deterministic and repository-relative.
fn normalize_scopes(repository: &Path, scopes: &[PathBuf]) -> Result<Vec<String>, AppError> {
    if scopes.is_empty() {
        return Ok(vec![".".to_owned()]);
    }
    let mut normalized = scopes
        .iter()
        .map(|scope| {
            let requested = if scope.is_absolute() {
                scope.to_owned()
            } else {
                repository.join(scope)
            };
            if fs::symlink_metadata(&requested)?.file_type().is_symlink() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Audit scopes cannot be symbolic links",
                ));
            }
            let absolute = fs::canonicalize(requested)?;
            let relative = absolute.strip_prefix(repository).map_err(|_error| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Requested audit scope is outside the repository",
                )
            })?;
            let relative = relative.to_string_lossy().replace('\\', "/");
            Ok(if relative.is_empty() {
                ".".to_owned()
            } else {
                relative.trim_end_matches('/').to_owned()
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

/// Normalizes commit scopes lexically so they can name paths absent from checkout HEAD.
fn normalize_commit_scopes(repository: &Path, scopes: &[PathBuf]) -> Result<Vec<String>, AppError> {
    if scopes.is_empty() {
        return Ok(vec![".".to_owned()]);
    }
    let mut normalized = scopes
        .iter()
        .map(|scope| {
            let relative = if scope.is_absolute() {
                if fs::symlink_metadata(scope)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Audit scopes cannot be symbolic links",
                    ));
                }
                let requested = fs::canonicalize(scope).unwrap_or_else(|_| scope.clone());
                #[cfg(windows)]
                let requested = PathBuf::from(
                    requested
                        .to_string_lossy()
                        .strip_prefix(r"\\?\")
                        .unwrap_or(&requested.to_string_lossy())
                        .to_owned(),
                );
                #[cfg(windows)]
                let repository = PathBuf::from(
                    repository
                        .to_string_lossy()
                        .strip_prefix(r"\\?\")
                        .unwrap_or(&repository.to_string_lossy())
                        .to_owned(),
                );
                requested
                    .strip_prefix(repository)
                    .map_err(|_error| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Requested audit scope is outside the repository",
                        )
                    })?
                    .to_owned()
            } else {
                scope.clone()
            };
            if relative
                .components()
                .any(|component| matches!(component, Component::RootDir | Component::ParentDir))
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Commit audit scopes must stay within the repository",
                ));
            }
            let normalized = relative.to_string_lossy().replace('\\', "/");
            let normalized = normalized.trim_end_matches('/');
            let normalized = normalized.trim_start_matches("./");
            Ok(if normalized.is_empty() || normalized == "." {
                ".".to_owned()
            } else {
                normalized.to_owned()
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

/// Resolves a Git identity when the caller selected a repository root.
fn repository_identity(
    path: &Path,
    process: &dyn Process,
) -> Result<(PathBuf, String, RevisionKind), AppError> {
    let mut has_git_marker = false;
    for ancestor in path.ancestors() {
        if ancestor.join(".git").try_exists()? {
            has_git_marker = true;
            break;
        }
    }
    if !has_git_marker {
        return Ok((
            path.to_owned(),
            "unversioned".to_owned(),
            RevisionKind::Unversioned,
        ));
    }
    let root = git_output(process, path, &["rev-parse", "--show-toplevel"])?;
    let revision = git_output(process, path, &["rev-parse", "HEAD"])?;
    let root = fs::canonicalize(PathBuf::from(root))?;
    if !path.starts_with(&root) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Repository path is not inside Git's selected working tree",
        ));
    }
    if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Git returned an invalid repository revision",
        ));
    }
    Ok((root, revision, RevisionKind::Git))
}

/// Runs one local Git query without provider authentication or shell parsing.
fn git_output(
    process: &dyn Process,
    repository: &Path,
    arguments: &[&str],
) -> Result<String, AppError> {
    let arguments = arguments
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect::<Vec<_>>();
    let output = process.isolated_git(repository, &arguments)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Git repository identity failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Serializes one compact JSON document per searchable line.
fn index_lines(entries: &[IndexEntry]) -> Result<Vec<u8>, AppError> {
    let mut bytes = Vec::new();
    for entry in entries {
        to_writer(&mut bytes, entry)?;
        bytes.push(b'\n');
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use serde_json::{json, to_vec_pretty};

    use super::{normalized_repository_relative_path, validate_contract_profile_batch_budget};
    use crate::batch::MAX_SERIALIZED_PROFILE_BYTES;
    use crate::model::ContractProfile;

    #[test]
    fn repository_root_subject_spellings_share_one_inheritance_identity() {
        assert_eq!(normalized_repository_relative_path("./"), ".");
        assert_eq!(normalized_repository_relative_path("."), ".");
        assert_eq!(
            normalized_repository_relative_path("crates//cli/"),
            "crates/cli"
        );
    }

    #[test]
    fn contract_profile_budget_includes_the_exact_pretty_print_boundary() {
        let mut profile = ContractProfile {
            schema_version: 1,
            name: "profile".to_owned(),
            interface: "API".to_owned(),
            audience: String::new(),
            entry_points: vec!["API.run".to_owned()],
            internal_surfaces: Vec::new(),
            subject_scopes: Vec::new(),
            authorities: Vec::new(),
            cli_help: None,
            unresolved: Vec::new(),
        };
        let empty = to_vec_pretty(&json!({ "contractProfile": &profile })).unwrap();
        profile
            .audience
            .push_str(&"a".repeat(MAX_SERIALIZED_PROFILE_BYTES - empty.len()));
        assert_eq!(
            to_vec_pretty(&json!({ "contractProfile": &profile }))
                .unwrap()
                .len(),
            MAX_SERIALIZED_PROFILE_BYTES
        );
        validate_contract_profile_batch_budget(&profile).unwrap();

        profile.audience.push('a');
        assert!(validate_contract_profile_batch_budget(&profile).is_err());
    }
}

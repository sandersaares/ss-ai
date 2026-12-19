//! Materializes immutable worker assignments for one exported audit batch.
#![expect(
    clippy::module_name_repetitions,
    reason = "The public names match the versioned audit-assignment command contract and remain discoverable through the module and crate root"
)]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf, absolute};

use ohno::AppError;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail};

use crate::batch::append_suffix;
use crate::inventory::{contract_profile_digest, read_contract_profile};
use crate::model::Batch;
use crate::state::{
    create_output_parent, digest, load, output_path_text, parse_json, reject_input_alias,
    reject_source_alias, reject_state_destination, resolve_output_path,
};
use crate::submission::validate_exported_batch;

/// Identifies the machine-authored audit-assignment record grammar.
pub const AUDIT_ASSIGNMENT_SCHEMA_VERSION: u32 = 1;

/// Bounds the authority granted to one test-audit worker.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The authority variants are the complete serialized v1 contract shared with sibling workspace crates"
)]
pub enum AuditAssignmentAuthority {
    /// Allows evidence collection without semantic classification or submission.
    EvidenceOnly,
    /// Allows semantic classification and compact submission for the assigned batch.
    SemanticClassification,
}

/// Binds one worker to immutable audit inputs and an explicit authority boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The field set is the complete serialized v1 contract shared with sibling workspace crates"
)]
pub struct AuditAssignment {
    /// Selects the only assignment grammar accepted by this utility version.
    #[serde(deserialize_with = "deserialize_schema_version")]
    pub schema_version: u32,
    /// Identifies the active audit state consumed by the assigned worker.
    pub state_dir: String,
    /// Binds every assigned artifact to one immutable audit identity.
    pub audit_id: String,
    /// Identifies the unchanged native batch supplied to the worker.
    pub batch_path: String,
    /// Binds the assignment to the exact persisted batch bytes.
    pub batch_fingerprint: String,
    /// Identifies the human-readable companion for the native batch.
    pub display_path: String,
    /// Identifies the authority profile checked against audit state.
    pub contract_profile_path: String,
    /// Identifies the semantic submission target when the authority permits writing it.
    pub submission_output_path: Option<String>,
    /// Identifies the installed skill instructions and schemas used by the worker.
    pub skill_root: String,
    /// Identifies the native utility executable used for batch workflow operations.
    pub executable: String,
    /// Restricts the worker to evidence gathering or semantic classification.
    pub authority: AuditAssignmentAuthority,
}

/// Supplies every immutable input needed to prepare one worker assignment.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Sibling workspace crates construct the complete preparation input explicitly"
)]
pub struct PrepareAssignmentOptions<'a> {
    /// Selects the active audit state to validate and bind.
    pub state_directory: &'a Path,
    /// Selects the exact native batch export consumed by the worker.
    pub batch_path: &'a Path,
    /// Selects an explicit display companion, or derives it from the batch path.
    pub display_path: Option<&'a Path>,
    /// Selects the contract profile independently from the embedded batch profile.
    pub contract_profile_path: &'a Path,
    /// Selects the installed skill root containing worker guidance.
    pub skill_root: &'a Path,
    /// Selects the native utility executable available to the worker.
    pub executable: &'a Path,
    /// Defines the worker's permitted operations.
    pub authority: AuditAssignmentAuthority,
    /// Selects a semantic submission destination when classification is authorized.
    pub submission_output_path: Option<&'a Path>,
    /// Selects the assignment destination.
    pub output_path: &'a Path,
}

/// Describes the committed assignment and its bootstrap identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "The field set is the complete v1 command receipt shared with sibling workspace crates"
)]
pub struct PrepareAssignmentResult {
    /// Selects the receipt and assignment record grammar.
    pub schema_version: u32,
    /// Identifies the persisted assignment record.
    pub assignment_path: String,
    /// Binds the receipt to the exact persisted assignment bytes.
    pub assignment_sha256: String,
    /// Identifies the audit state used to validate all inputs.
    pub state_dir: String,
    /// Identifies the immutable audit represented by the assignment.
    pub audit_id: String,
    /// Identifies the native batch consumed by the worker.
    pub batch_path: String,
    /// Identifies the exact native batch bytes.
    pub batch_fingerprint: String,
    /// Identifies the companion display artifact.
    pub display_path: String,
    /// Identifies the validated contract profile.
    pub contract_profile_path: String,
    /// Identifies the semantic submission target when one is permitted.
    pub submission_output_path: Option<String>,
    /// Identifies the worker authority granted by the assignment.
    pub authority: AuditAssignmentAuthority,
}

/// Prepares and atomically publishes one validated worker assignment.
pub fn prepare_assignment(
    options: &PrepareAssignmentOptions<'_>,
    clock: &dyn Clock,
) -> Result<PrepareAssignmentResult, AppError> {
    let state_directory = absolute(options.state_directory)?;
    require_directory(&state_directory, "audit state")?;
    let batch_path = absolute(options.batch_path)?;
    let batch_bytes = require_file_bytes(&batch_path, "exported assertion batch")?;
    let display_path = absolute(
        options
            .display_path
            .map_or_else(|| append_suffix(&batch_path, ".txt"), Path::to_path_buf),
    )?;
    require_regular_file(&display_path, "batch display")?;
    let contract_profile_path = absolute(options.contract_profile_path)?;
    require_regular_file(&contract_profile_path, "contract profile")?;

    if !options.skill_root.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "--skill-root must be an absolute path",
        ));
    }
    let skill_root = absolute(options.skill_root)?;
    require_directory(&skill_root, "skill root")?;
    require_regular_file(&skill_root.join("SKILL.md"), "skill entry point")?;
    let executable = absolute(options.executable)?;

    let loaded = load(&state_directory, clock)?;
    let batch: Batch = parse_json(&batch_bytes, "exported assertion batch")?;
    _ = validate_exported_batch(&batch, &loaded)?;
    let batch_fingerprint = digest(&batch_bytes);

    let profile = read_contract_profile(&contract_profile_path)?;
    if contract_profile_digest(Some(&profile))? != loaded.state.contract_profile_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Contract profile does not match the active audit snapshot",
        ));
    }

    let submission_output_path = match (options.authority, options.submission_output_path) {
        (AuditAssignmentAuthority::EvidenceOnly, Some(_)) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "--submission-output-path is not permitted for evidence-only assignments",
            ));
        }
        (AuditAssignmentAuthority::EvidenceOnly, None) => None,
        (AuditAssignmentAuthority::SemanticClassification, None) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "--submission-output-path is required for semantic-classification assignments",
            ));
        }
        (AuditAssignmentAuthority::SemanticClassification, Some(path)) => Some(absolute(path)?),
    };

    let output_path = prepare_output_path(
        options.output_path,
        &state_directory,
        &loaded,
        &[&batch_path, &display_path, &contract_profile_path],
    )?;
    let submission_output_path = submission_output_path
        .map(|path| {
            prepare_output_path(
                &path,
                &state_directory,
                &loaded,
                &[&batch_path, &display_path, &contract_profile_path],
            )
        })
        .transpose()?;

    let mut protected_inputs = vec![
        batch_path.as_path(),
        display_path.as_path(),
        contract_profile_path.as_path(),
    ];
    if let Some(path) = submission_output_path.as_deref() {
        protected_inputs.push(path);
    }
    reject_input_alias(&output_path, &protected_inputs)?;
    create_output_parent(&output_path)?;
    if let Some(path) = submission_output_path.as_deref() {
        create_output_parent(path)?;
    }

    let assignment = AuditAssignment {
        schema_version: AUDIT_ASSIGNMENT_SCHEMA_VERSION,
        state_dir: output_path_text(&state_directory)?.to_owned(),
        audit_id: loaded.state.audit_id,
        batch_path: output_path_text(&batch_path)?.to_owned(),
        batch_fingerprint,
        display_path: output_path_text(&display_path)?.to_owned(),
        contract_profile_path: output_path_text(&contract_profile_path)?.to_owned(),
        submission_output_path: submission_output_path
            .as_deref()
            .map(output_path_text)
            .transpose()?
            .map(str::to_owned),
        skill_root: output_path_text(&skill_root)?.to_owned(),
        executable: output_path_text(&executable)?.to_owned(),
        authority: options.authority,
    };
    let assignment_bytes = serde_json::to_vec_pretty(&assignment)?;
    let assignment_sha256 = digest(&assignment_bytes);
    let transaction = FileTransaction::open(&output_path, clock)?;
    if transaction
        .read_bytes()?
        .is_some_and(|existing| existing != assignment_bytes)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Assignment output already contains different immutable content",
        ));
    }
    transaction.write_bytes(&assignment_bytes)?;

    Ok(PrepareAssignmentResult {
        schema_version: AUDIT_ASSIGNMENT_SCHEMA_VERSION,
        assignment_path: output_path_text(&output_path)?.to_owned(),
        assignment_sha256,
        state_dir: assignment.state_dir,
        audit_id: assignment.audit_id,
        batch_path: assignment.batch_path,
        batch_fingerprint: assignment.batch_fingerprint,
        display_path: assignment.display_path,
        contract_profile_path: assignment.contract_profile_path,
        submission_output_path: assignment.submission_output_path,
        authority: assignment.authority,
    })
}

/// Checks one output without mutating it or any protected audit input.
fn prepare_output_path(
    requested: &Path,
    state_directory: &Path,
    loaded: &crate::state::LoadedState,
    inputs: &[&Path],
) -> Result<PathBuf, AppError> {
    let output = resolve_output_path(requested)?;
    match fs::metadata(&output) {
        Ok(metadata) if metadata.is_dir() => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Output path '{}' cannot be a directory", output.display()),
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    reject_input_alias(&output, inputs)?;
    reject_source_alias(&output, &loaded.inventory)?;
    reject_state_destination(requested, &output, state_directory)?;
    Ok(output)
}

/// Requires one named file and preserves its exact bytes for identity checks.
fn require_file_bytes(path: &Path, role: &str) -> Result<Vec<u8>, AppError> {
    require_regular_file(path, role)?;
    Ok(fs::read(path)?)
}

/// Rejects missing or non-file prerequisites at the consuming boundary.
fn require_regular_file(path: &Path, role: &str) -> Result<(), AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        AppError::from(caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "{role} must be an existing regular file: '{}'",
                path.display()
            ),
            error,
        ))
    })?;
    if !metadata.is_file() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "{role} must be an existing regular file: '{}'",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// Rejects directory arguments that cannot supply native audit state or skill guidance.
fn require_directory(path: &Path, role: &str) -> Result<(), AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        AppError::from(caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("{role} must be an existing directory: '{}'", path.display()),
            error,
        ))
    })?;
    if !metadata.is_dir() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("{role} must be an existing directory: '{}'", path.display()),
        ));
    }
    Ok(())
}

/// Rejects assignment records produced by a different persisted contract.
fn deserialize_schema_version<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    let version = u32::deserialize(deserializer)?;
    if version != AUDIT_ASSIGNMENT_SCHEMA_VERSION {
        return Err(D::Error::custom(format!(
            "unsupported audit assignment schema version {version}"
        )));
    }
    Ok(version)
}

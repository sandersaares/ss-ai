//! Execution for generic, scenario-independent checks.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ohno::AppError;
use serde_json::Value;
use ss_ai_review::read_confirmed_cycle;
use ss_ai_review_workflow::findings;
use ss_ai_review_workflow::markdown_preparation::{self, Options};
use ss_ai_review_workflow::source_checkout::ReviewSourceRecord;
use ss_ai_review_workflow::workflow_plan::{self, PlanKind};
use ss_ai_runtime::{ErrorKind, SystemClock, fail};
use ss_ai_test_audit::{
    read_audit_checkpoint, read_audit_classifications, read_report_latest, read_report_manifest,
    read_report_summary,
};
use tempfile::{TempDir, tempdir};

use crate::check::vars::VarContext;
use crate::check::{
    Check, CheckSpec, JsonAssertion, JsonItemPredicate, KeyValueAssertion, ReceiptOccurrence,
    ReceiptRequirement,
};
use crate::paths::{is_within, normalize_path, same_file, sha256_file};
use crate::waza::{Context, ToolEvent, verify_turn_zero_dispatches};

/// Loads and executes one declarative check document.
pub fn execute_file(path: &Path) -> Result<(), AppError> {
    let spec: CheckSpec = serde_json::from_slice(&fs::read(path)?)?;
    execute_spec(&spec, path)
}

/// Executes an already parsed declarative check document.
pub fn execute_spec(spec: &CheckSpec, spec_path: &Path) -> Result<(), AppError> {
    let context = if spec.require_waza_context {
        Some(Context::load()?)
    } else {
        None
    };
    execute_spec_with_context(spec, spec_path, context.as_ref())
}

/// Executes checks with an explicitly supplied Waza context.
pub fn execute_spec_with_context(
    spec: &CheckSpec,
    _spec_path: &Path,
    context: Option<&Context>,
) -> Result<(), AppError> {
    if spec.require_waza_context && context.is_none() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "This check specification requires Waza context",
        ));
    }
    let workspace =
        context.map_or_else(env::current_dir, |value| Ok(value.workspace_dir.clone()))?;
    let checkout = environment_path("WAZA_CHECKOUT_DIR").unwrap_or_else(|_| workspace.clone());
    let temporary = tempdir()?;
    let mut variables =
        VarContext::new(workspace.clone(), checkout, temporary.path().to_path_buf());
    variables.resolve_bindings(&spec.vars)?;
    for (index, check) in spec.checks.iter().enumerate() {
        execute_check(check, &mut variables, context, &workspace, &temporary).map_err(|error| {
            fail(
                ErrorKind::InvalidState,
                format!("Check {} failed: {error}", index.saturating_add(1)),
            )
        })?;
    }
    Ok(())
}

fn execute_check(
    check: &Check,
    variables: &mut VarContext,
    context: Option<&Context>,
    workspace: &Path,
    temporary: &TempDir,
) -> Result<(), AppError> {
    match check {
        Check::SsAiValidate { schema, path } => {
            validate_schema(&variables.interpolate(schema)?, &variables.path(path)?)
        }
        Check::SsAiRenderParity {
            findings_path,
            decisions_path,
            destination,
            combined_path,
            rendered_dir,
            expected_finding_ids,
            combined_contains,
            per_finding_contains,
            per_finding_not_contains,
        } => render_parity(
            &variables.path(findings_path)?,
            &variables.path(decisions_path)?,
            &variables.interpolate(destination)?,
            &variables.path(combined_path)?,
            &variables.path(rendered_dir)?,
            &interpolate_many(variables, expected_finding_ids)?,
            &interpolate_many(variables, combined_contains)?,
            &interpolate_many(variables, per_finding_contains)?,
            &interpolate_many(variables, per_finding_not_contains)?,
            temporary.path(),
        ),
        Check::JsonAssert { path, assertions } => {
            json_assert(&variables.path(path)?, assertions, variables)
        }
        Check::JsonCollectionAssert {
            path,
            array_pointer,
            id_set_equals_file,
            group_set_matches_file,
            expected_field_sets_by_key,
            every_nested_item_matches_file,
            any_item_matches,
        } => json_collection_assert(
            &variables.path(path)?,
            &variables.interpolate(array_pointer)?,
            option_path(variables, id_set_equals_file.as_deref())?.as_deref(),
            option_path(variables, group_set_matches_file.as_deref())?.as_deref(),
            expected_field_sets_by_key,
            option_path(variables, every_nested_item_matches_file.as_deref())?.as_deref(),
            any_item_matches.as_ref(),
        ),
        Check::FileBytesEqual { left, right } => {
            file_bytes_equal(&variables.path(left)?, &variables.path(right)?)
        }
        Check::DirTreeEqual {
            left,
            right,
            ignore_extensions,
            compare_bytes,
        } => dir_tree_equal(
            &variables.path(left)?,
            &variables.path(right)?,
            ignore_extensions,
            *compare_bytes,
        ),
        Check::PathPolicy {
            path,
            same_file,
            within_dir,
            strictly_within_dir,
            not_within_dir,
            file_count_equals,
            executable_on_path_within,
        } => path_policy(
            &variables.path(path)?,
            option_path(variables, same_file.as_deref())?.as_deref(),
            option_path(variables, within_dir.as_deref())?.as_deref(),
            option_path(variables, strictly_within_dir.as_deref())?.as_deref(),
            option_path(variables, not_within_dir.as_deref())?.as_deref(),
            *file_count_equals,
            option_path(variables, executable_on_path_within.as_deref())?.as_deref(),
        ),
        Check::TextFileAssert {
            path,
            contains,
            not_contains,
            kv_fields,
        } => text_file_assert(
            &variables.path(path)?,
            &interpolate_many(variables, contains)?,
            &interpolate_many(variables, not_contains)?,
            kv_fields,
            variables,
        ),
        Check::FileSearchAssert {
            root,
            file_name,
            extension,
            json_filter,
            sha256_equals,
            count,
            min_count,
            parent_name_suffix,
            parent_name_equals,
            forbid_sibling_pattern,
            json_path_equals,
            union_int_array_equals_range,
            bind_var,
        } => file_search_assert(
            &variables.path(root)?,
            file_name.as_deref(),
            extension.as_deref(),
            json_filter.as_ref(),
            sha256_equals.as_deref(),
            *count,
            *min_count,
            parent_name_suffix.as_deref(),
            parent_name_equals.as_deref(),
            forbid_sibling_pattern.as_deref(),
            json_path_equals.as_ref(),
            *union_int_array_equals_range,
            bind_var.as_deref(),
            variables,
        ),
        Check::TranscriptAssert {
            contains,
            contains_any,
            contains_file_trimmed,
            cites_paths,
            cites_paths_from_json,
        } => transcript_assert(
            required_context(context, "transcript_assert")?,
            &interpolate_many(variables, contains)?,
            &interpolate_many(variables, contains_any)?,
            &interpolate_many(variables, contains_file_trimmed)?
                .iter()
                .map(PathBuf::from)
                .collect::<Vec<_>>(),
            &interpolate_many(variables, cites_paths)?,
            option_path(variables, cites_paths_from_json.as_deref())?.as_deref(),
        ),
        Check::ToolReceiptAssert {
            receipts,
            order,
            forbidden_commands,
        } => tool_receipt_assert(
            required_context(context, "tool_receipt_assert")?,
            receipts,
            order,
            forbidden_commands,
            workspace,
            variables,
        ),
        Check::TurnZeroDispatches {
            agent_type,
            static_assignments,
            from_file_search,
            from_manifest_outputs,
        } => turn_zero_dispatches(
            required_context(context, "turn_zero_dispatches")?,
            &variables.interpolate(agent_type)?,
            static_assignments,
            from_file_search.as_ref(),
            from_manifest_outputs,
            workspace,
            variables,
        ),
        Check::GitAssert {
            repo,
            head_equals,
            changed_files_between,
            diff_equals_file,
        } => git_assert(
            &variables.path(repo)?,
            head_equals.as_deref(),
            changed_files_between.as_ref(),
            option_path(variables, diff_equals_file.as_deref())?.as_deref(),
            variables,
        ),
    }
}

fn validate_schema(schema: &str, path: &Path) -> Result<(), AppError> {
    let clock = SystemClock::default();
    match schema {
        "review_source" => {
            _ = serde_json::from_slice::<ReviewSourceRecord>(&fs::read(path)?)?;
        }
        "review_findings" => {
            _ = findings::read_artifact(path, &clock)?;
        }
        "review_merge_candidates" => {
            _ = workflow_plan::read(PlanKind::MergeCandidates, path, &clock)?;
        }
        "review_merge_plan" => {
            _ = workflow_plan::read(PlanKind::MergePlan, path, &clock)?;
        }
        "proactor_confirmed_cycle" => {
            _ = read_confirmed_cycle(path)?;
        }
        "test_audit_checkpoint" => {
            _ = read_audit_checkpoint(path)?;
        }
        "test_audit_classifications" => {
            _ = read_audit_classifications(path)?;
        }
        "test_audit_report_latest" => {
            _ = read_report_latest(path)?;
        }
        "test_audit_report_manifest" => {
            _ = read_report_manifest(path)?;
        }
        "test_audit_report_summary" => {
            _ = read_report_summary(path)?;
        }
        other => {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("Unknown ss-ai validation schema {other}"),
            ));
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "All parity inputs are independent contract fields of one check"
)]
fn render_parity(
    findings: &Path,
    decisions: &Path,
    destination: &str,
    expected_combined: &Path,
    expected_rendered: &Path,
    finding_ids: &[String],
    combined_contains: &[String],
    per_finding_contains: &[String],
    per_finding_not_contains: &[String],
    temporary: &Path,
) -> Result<(), AppError> {
    let generated_dir = temporary.join("rendered");
    let generated_combined = temporary.join("combined.md");
    markdown_preparation::prepare(
        &Options {
            path: findings,
            output_directory: &generated_dir,
            combined_path: Some(&generated_combined),
            audit_document_path: None,
            finding_ids,
            destination,
            context_path: None,
            decisions_path: Some(decisions),
            overview_path: None,
        },
        &SystemClock::default(),
    )?;
    file_bytes_equal(&generated_combined, expected_combined)?;
    dir_tree_equal(&generated_dir, expected_rendered, &[], true)?;
    let combined = fs::read_to_string(expected_combined)?;
    require_contains(&combined, combined_contains, "combined rendering")?;
    let ids = if finding_ids.is_empty() {
        files_in(expected_rendered)?
            .into_iter()
            .filter(|path| path.extension() == Some(OsStr::new("md")))
            .filter_map(|path| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>()
    } else {
        finding_ids.to_vec()
    };
    for id in ids {
        let text = fs::read_to_string(expected_rendered.join(format!("{id}.md")))?;
        require_contains(&text, per_finding_contains, &format!("rendered {id}"))?;
        require_not_contains(&text, per_finding_not_contains, &format!("rendered {id}"))?;
    }
    Ok(())
}

fn json_assert(
    path: &Path,
    assertions: &[JsonAssertion],
    variables: &VarContext,
) -> Result<(), AppError> {
    let document: Value = serde_json::from_slice(&fs::read(path)?)?;
    for assertion in assertions {
        let selected = document.pointer(&assertion.pointer).ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                format!("JSON pointer {} selected no value", assertion.pointer),
            )
        })?;
        if let Some(expected) = &assertion.equals
            && selected != expected
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!(
                    "JSON pointer {} did not equal expected value",
                    assertion.pointer
                ),
            ));
        }
        if let Some(rejected) = &assertion.not_equals
            && selected == rejected
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!(
                    "JSON pointer {} equaled a rejected value",
                    assertion.pointer
                ),
            ));
        }
        if let Some(values) = &assertion.in_set
            && !values.contains(selected)
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!(
                    "JSON pointer {} is outside its accepted set",
                    assertion.pointer
                ),
            ));
        }
        if assertion.non_empty == Some(true) && json_len(selected)? == 0 {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("JSON pointer {} is empty", assertion.pointer),
            ));
        }
        if let Some(expected) = assertion.len_equals
            && json_len(selected)? != expected
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("JSON pointer {} has the wrong length", assertion.pointer),
            ));
        }
        if let Some(minimum) = assertion.min_len
            && json_len(selected)? < minimum
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!(
                    "JSON pointer {} is shorter than required",
                    assertion.pointer
                ),
            ));
        }
        if let Some(expected) = &assertion.path_equals {
            let actual = selected_path(selected)?;
            let expected = variables.path(expected)?;
            if normalize_path(&actual)? != normalize_path(&expected)? {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!("JSON pointer {} has the wrong path", assertion.pointer),
                ));
            }
        }
        if let Some(other) = &assertion.same_file
            && !same_file(&selected_path(selected)?, &variables.path(other)?)?
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!(
                    "JSON pointer {} does not identify the same file",
                    assertion.pointer
                ),
            ));
        }
        if let Some(parent) = &assertion.within_dir
            && !is_within(&selected_path(selected)?, &variables.path(parent)?)?
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!(
                    "JSON pointer {} escapes its expected directory",
                    assertion.pointer
                ),
            ));
        }
        if let Some(file) = &assertion.sha256_of_file {
            let expected = sha256_file(&variables.path(file)?)?;
            if selected.as_str() != Some(expected.as_str()) {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!(
                        "JSON pointer {} has the wrong file digest",
                        assertion.pointer
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn json_collection_assert(
    path: &Path,
    pointer: &str,
    id_file: Option<&Path>,
    group_file: Option<&Path>,
    field_sets: &[crate::check::CollectionFieldSet],
    nested_file: Option<&Path>,
    any_item: Option<&JsonItemPredicate>,
) -> Result<(), AppError> {
    let document: Value = serde_json::from_slice(&fs::read(path)?)?;
    let items = document
        .pointer(pointer)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Collection pointer is not an array",
            )
        })?;
    if let Some(file) = id_file {
        let expected: BTreeSet<String> = json_strings(file)?.into_iter().collect();
        let actual = items
            .iter()
            .filter_map(|item| {
                item.get("id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .collect();
        require_equal(&actual, &expected, "collection ID set")?;
    }
    if let Some(file) = group_file {
        let expected: BTreeSet<String> = json_strings(file)?.into_iter().collect();
        let mut actual = BTreeSet::new();
        for item in items {
            collect_leaf_strings(item, &mut actual);
        }
        if !expected.is_subset(&actual) {
            return Err(fail(
                ErrorKind::InvalidState,
                "Collection group set does not match the expected file",
            ));
        }
    }
    for expected in field_sets {
        let item = items
            .iter()
            .find(|item| item.get(&expected.key) == Some(&expected.value))
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Collection lacks an expected key"))?;
        let actual_fields = item
            .as_object()
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Collection item is not an object"))?
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        require_equal(
            &actual_fields,
            &expected.fields.iter().cloned().collect(),
            "collection field set",
        )?;
        for (field, conditions) in &expected.conditional_fields {
            for (condition, required) in conditions {
                if item.get(field).and_then(Value::as_str) == Some(condition) {
                    require_contains_fields(item, required)?;
                }
            }
        }
    }
    if let Some(file) = nested_file {
        let expected = json_strings(file)?.into_iter().collect::<BTreeSet<_>>();
        for item in items {
            let nested = nested_values(item);
            if !nested_values_match(&nested, &expected) {
                return Err(fail(
                    ErrorKind::InvalidState,
                    "A nested collection item did not match the expected file set",
                ));
            }
        }
    }
    if let Some(predicate) = any_item
        && !items.iter().any(|item| item_matches(item, predicate))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "No collection item matched the requested predicate",
        ));
    }
    Ok(())
}

fn file_bytes_equal(left: &Path, right: &Path) -> Result<(), AppError> {
    let left_digest = sha256_file(left)?;
    let right_digest = sha256_file(right)?;
    if left_digest != right_digest {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "{} and {} have different file bytes",
                left.display(),
                right.display()
            ),
        ));
    }
    Ok(())
}

fn dir_tree_equal(
    left: &Path,
    right: &Path,
    ignored_extensions: &[String],
    compare_bytes: bool,
) -> Result<(), AppError> {
    let left_files = tree_files(left, ignored_extensions)?;
    let right_files = tree_files(right, ignored_extensions)?;
    if left_files.keys().collect::<BTreeSet<_>>() != right_files.keys().collect::<BTreeSet<_>>() {
        return Err(fail(
            ErrorKind::InvalidState,
            "Directory trees contain different relative paths",
        ));
    }
    for (relative, left_path) in left_files {
        let right_path = right_files
            .get(&relative)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Relative path disappeared"))?;
        let same = if compare_bytes {
            sha256_file(&left_path)? == sha256_file(right_path)?
        } else {
            fs::metadata(left_path)?.len() == fs::metadata(right_path)?.len()
        };
        if !same {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Directory entry {} differs", relative.display()),
            ));
        }
    }
    Ok(())
}

fn path_policy(
    path: &Path,
    same: Option<&Path>,
    within: Option<&Path>,
    strict: Option<&Path>,
    outside: Option<&Path>,
    file_count: Option<usize>,
    executable_parent: Option<&Path>,
) -> Result<(), AppError> {
    if let Some(expected) = same
        && !same_file(path, expected)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Paths do not identify the same file",
        ));
    }
    if let Some(parent) = within
        && !is_within(path, parent)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Path is not within its directory",
        ));
    }
    if let Some(parent) = strict {
        let normalized = normalize_path(path)?;
        let parent = normalize_path(parent)?;
        if normalized == parent || !normalized.starts_with(parent) {
            return Err(fail(
                ErrorKind::InvalidState,
                "Path is not strictly within its directory",
            ));
        }
    }
    if let Some(parent) = outside
        && is_within(path, parent)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Path is within a forbidden directory",
        ));
    }
    if let Some(expected) = file_count
        && if path.is_file() {
            expected != 1
        } else {
            files_in(path)?.len() != expected
        }
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Path has the wrong file count",
        ));
    }
    if let Some(parent) = executable_parent {
        let file_name = path
            .file_name()
            .ok_or_else(|| fail(ErrorKind::InvalidInput, "Executable path has no filename"))?;
        let mut found = false;
        for candidate in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
            if candidate.join(file_name).is_file() && is_within(&candidate, parent)? {
                found = true;
                break;
            }
        }
        if !found {
            return Err(fail(
                ErrorKind::InvalidState,
                "Executable was not found on PATH within the expected directory",
            ));
        }
    }
    Ok(())
}

fn text_file_assert(
    path: &Path,
    contains: &[String],
    not_contains: &[String],
    fields: &BTreeMap<String, KeyValueAssertion>,
    variables: &VarContext,
) -> Result<(), AppError> {
    let text = fs::read_to_string(path)?;
    require_contains(&text, contains, "text file")?;
    require_not_contains(&text, not_contains, "text file")?;
    let pairs = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect::<BTreeMap<_, _>>();
    for (key, assertion) in fields {
        let actual = pairs.get(key.as_str()).ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                format!("Text field {key} is missing"),
            )
        })?;
        match assertion {
            KeyValueAssertion::Equals { value } => {
                if *actual != variables.interpolate(value)? {
                    return Err(fail(
                        ErrorKind::InvalidState,
                        format!("Text field {key} has the wrong value"),
                    ));
                }
            }
            KeyValueAssertion::StartsWith { value } => {
                if !actual.starts_with(&variables.interpolate(value)?) {
                    return Err(fail(
                        ErrorKind::InvalidState,
                        format!("Text field {key} has the wrong prefix"),
                    ));
                }
            }
            KeyValueAssertion::Contains40HexCommit => {
                if !actual
                    .as_bytes()
                    .windows(40)
                    .any(|candidate| candidate.iter().all(u8::is_ascii_hexdigit))
                {
                    return Err(fail(
                        ErrorKind::InvalidState,
                        format!("Text field {key} does not contain a commit"),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "All file-search filters are independent fields of one check"
)]
fn file_search_assert(
    root: &Path,
    file_name: Option<&str>,
    extension: Option<&str>,
    json_filter: Option<&JsonItemPredicate>,
    digest: Option<&str>,
    count: Option<usize>,
    min_count: Option<usize>,
    parent_suffix: Option<&str>,
    parent_name: Option<&str>,
    sibling_pattern: Option<&str>,
    json_path: Option<&(String, String)>,
    union_range: Option<(usize, usize)>,
    bind_var: Option<&str>,
    variables: &mut VarContext,
) -> Result<(), AppError> {
    let matches = files_in(root)?
        .into_iter()
        .filter(|path| {
            file_name.is_none_or(|name| path.file_name().is_some_and(|actual| actual == name))
        })
        .filter(|path| extension.is_none_or(|expected| extension_matches(path, expected)))
        .filter(|path| {
            parent_suffix.is_none_or(|suffix| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name.to_string_lossy().ends_with(suffix))
            })
        })
        .filter(|path| {
            parent_name.is_none_or(|expected| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == expected)
            })
        })
        .filter(|path| {
            sibling_pattern.is_none_or(|pattern| {
                path.parent().is_none_or(|parent| {
                    !fs::read_dir(parent).is_ok_and(|entries| {
                        entries.filter_map(Result::ok).any(|entry| {
                            entry
                                .path()
                                .file_name()
                                .is_some_and(|name| glob_matches(&name.to_string_lossy(), pattern))
                        })
                    })
                })
            })
        })
        .collect::<Vec<_>>();
    let mut selected = Vec::new();
    for path in matches {
        if let Some(expected) = digest {
            let expected = variables.interpolate(expected)?;
            if sha256_file(&path)? != expected {
                continue;
            }
        }
        if let Some(filter) = json_filter {
            let Ok(value) = serde_json::from_slice::<Value>(&fs::read(&path)?) else {
                continue;
            };
            if !item_matches(&value, filter) {
                continue;
            }
        }
        if let Some((pointer, expected)) = json_path {
            let Ok(value) = serde_json::from_slice::<Value>(&fs::read(&path)?) else {
                continue;
            };
            let actual = value.pointer(pointer);
            let expected = variables.path(expected)?;
            if actual != Some(&Value::String(expected.to_string_lossy().into_owned()))
                && actual
                    .map(selected_path)
                    .transpose()?
                    .is_none_or(|path| path != expected)
            {
                continue;
            }
        }
        selected.push(path);
    }
    if count.is_some_and(|expected| selected.len() != expected) {
        return Err(fail(
            ErrorKind::InvalidState,
            "File search count did not match",
        ));
    }
    if min_count.is_some_and(|minimum| selected.len() < minimum) {
        return Err(fail(
            ErrorKind::InvalidState,
            "File search found too few files",
        ));
    }
    if let Some((start, end)) = union_range {
        let mut actual = BTreeSet::new();
        for path in &selected {
            let value: Value = serde_json::from_slice(&fs::read(path)?)?;
            collect_integer_arrays(&value, &mut actual)?;
        }
        require_equal(
            &actual,
            &(start..=end).collect(),
            "file-search integer union",
        )?;
    }
    if let Some(name) = bind_var {
        if selected.len() != 1 {
            return Err(fail(
                ErrorKind::InvalidState,
                "Binding a file-search result requires exactly one match",
            ));
        }
        let selected = selected
            .first()
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Unique result disappeared"))?;
        variables.bind(name, selected.to_string_lossy().into_owned());
    }
    Ok(())
}

fn transcript_assert(
    context: &Context,
    contains: &[String],
    contains_any: &[String],
    files: &[PathBuf],
    paths: &[String],
    paths_file: Option<&Path>,
) -> Result<(), AppError> {
    let transcript = context
        .grading
        .transcript
        .iter()
        .filter(|event| event.event_type == "assistant.message")
        .filter_map(|event| event.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    require_contains(&transcript, contains, "assistant transcript")?;
    if !contains_any.is_empty()
        && !contains_any
            .iter()
            .any(|expected| transcript.contains(expected))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Transcript contains none of the accepted alternatives",
        ));
    }
    for path in files {
        let expected = fs::read_to_string(path)?;
        if !expected.trim().is_empty() && !transcript.contains(expected.trim()) {
            return Err(fail(
                ErrorKind::InvalidState,
                "Transcript does not contain the trimmed file text",
            ));
        }
    }
    let mut citations = paths.to_vec();
    if let Some(path) = paths_file {
        citations.extend(json_strings(path)?);
    }
    for citation in citations {
        let normalized = citation.replace('\\', "/");
        if !transcript.contains(&citation) && !transcript.replace('\\', "/").contains(&normalized) {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Transcript does not cite {citation}"),
            ));
        }
    }
    Ok(())
}

fn tool_receipt_assert(
    context: &Context,
    receipts: &[ReceiptRequirement],
    order: &[String],
    forbidden: &[String],
    workspace: &Path,
    variables: &mut VarContext,
) -> Result<(), AppError> {
    crate::waza::verify_forbidden_commands(
        &context.grading.tool_events,
        &forbidden.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let mut indices = BTreeMap::new();
    for requirement in receipts {
        let mut matches = receipt_matches(&context.grading.tool_events, requirement);
        if matches.is_empty() && requirement.fallback_workspace_json_scan {
            matches = workspace_json_matches(workspace, requirement)?;
        }
        if matches.is_empty() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("No receipt matched {}", requirement.name),
            ));
        }
        let selected = match requirement.occurrence {
            ReceiptOccurrence::First => matches.first(),
            ReceiptOccurrence::Last => matches.last(),
        }
        .cloned()
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Receipt occurrence disappeared"))?;
        indices.insert(requirement.name.clone(), selected.0);
        for (name, field) in &requirement.bind_vars {
            let field = variables.interpolate(field)?;
            let value = selected
                .1
                .pointer(&field)
                .or_else(|| dotted_value(&selected.1, &field))
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidState,
                        format!("Receipt {} does not contain {}", requirement.name, field),
                    )
                })?;
            variables.bind(name, scalar_json(value));
        }
    }
    for pair in order.windows(2) {
        let first = indices
            .get(pair.first().unwrap_or(&String::new()))
            .ok_or_else(|| fail(ErrorKind::InvalidInput, "Order names an unknown receipt"))?;
        let second = indices
            .get(pair.get(1).unwrap_or(&String::new()))
            .ok_or_else(|| fail(ErrorKind::InvalidInput, "Order names an unknown receipt"))?;
        crate::waza::verify_event_order(*first, *second)?;
    }
    Ok(())
}

fn turn_zero_dispatches(
    context: &Context,
    agent_type: &str,
    static_assignments: &[String],
    file_search: Option<&(String, String)>,
    manifest_outputs: &[String],
    workspace: &Path,
    variables: &VarContext,
) -> Result<(), AppError> {
    let mut assignments = interpolate_many(variables, static_assignments)?;
    if let Some((root, name)) = file_search {
        let root = variables.path(root)?;
        let expected = variables.interpolate(name)?;
        assignments.extend(
            files_in(&root)?
                .into_iter()
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|actual| actual == OsStr::new(&expected))
                })
                .map(|path| path.to_string_lossy().into_owned()),
        );
    }
    for output in manifest_outputs {
        let path = if Path::new(output).is_absolute() {
            PathBuf::from(output)
        } else {
            workspace.join(output)
        };
        let mut value: Value = serde_json::from_slice(&fs::read(path)?)?;
        if value.is_object() {
            for key in ["outputs", "assignmentPaths", "assignments"] {
                if let Some(found) = value.get_mut(key) {
                    value = found.take();
                    break;
                }
            }
        }
        if let Value::Array(items) = value {
            assignments.extend(items.into_iter().filter_map(|item| {
                match item {
                    Value::String(text) => Some(text),
                    Value::Object(object) => object
                        .get("path")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    _ => None,
                }
            }));
        }
    }
    verify_turn_zero_dispatches(
        &context.grading.tool_events,
        agent_type,
        &assignments.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

fn git_assert(
    repo: &Path,
    head: Option<&str>,
    changed: Option<&(String, String, Vec<String>)>,
    diff_file: Option<&Path>,
    variables: &VarContext,
) -> Result<(), AppError> {
    if let Some(head) = head {
        let expected = variables.interpolate(head)?;
        if git_output(repo, &["rev-parse", "HEAD"])? != expected {
            return Err(fail(ErrorKind::InvalidState, "Git HEAD did not match"));
        }
    }
    if let Some((left, right, expected)) = changed {
        let left = variables.interpolate(left)?;
        let right = variables.interpolate(right)?;
        let actual = git_output(repo, &["diff", "--name-only", &left, &right])?
            .lines()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        require_equal(
            &actual,
            &expected
                .iter()
                .map(|path| path.replace('\\', "/"))
                .collect(),
            "changed Git files",
        )?;
    }
    if let Some(expected) = diff_file {
        let actual = git_bytes(repo, &["diff"])?;
        if actual != fs::read(expected)? {
            return Err(fail(
                ErrorKind::InvalidState,
                "Git diff bytes did not match",
            ));
        }
    }
    Ok(())
}

fn receipt_matches(events: &[ToolEvent], requirement: &ReceiptRequirement) -> Vec<(usize, Value)> {
    let mut matches = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if event.success != Some(true)
            || !is_shell_tool(&event.tool_name)
            || !event
                .args
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| {
                    requirement
                        .command_substrings
                        .iter()
                        .all(|expected| command.contains(expected))
                })
        {
            continue;
        }
        for receipt in result_values(event) {
            if requirement.predicates.iter().all(|(field, expected)| {
                receipt
                    .pointer(field)
                    .or_else(|| dotted_value(&receipt, field))
                    == Some(expected)
            }) {
                matches.push((index, receipt));
            }
        }
    }
    matches
}

fn workspace_json_matches(
    workspace: &Path,
    requirement: &ReceiptRequirement,
) -> Result<Vec<(usize, Value)>, AppError> {
    let mut matches = Vec::new();
    for path in files_in(workspace)? {
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&fs::read(path)?) else {
            continue;
        };
        if requirement.predicates.iter().all(|(field, expected)| {
            value.pointer(field).or_else(|| dotted_value(&value, field)) == Some(expected)
        }) {
            matches.push((0, value));
        }
    }
    Ok(matches)
}

fn result_values(event: &ToolEvent) -> Vec<Value> {
    let mut output = Vec::new();
    let Some(result) = &event.result else {
        return output;
    };
    let value = if matches!(&result.detailed_content, Value::Null)
        || matches!(&result.detailed_content, Value::String(text) if text.trim().is_empty())
    {
        &result.content
    } else {
        &result.detailed_content
    };
    collect_json_values(value, &mut output);
    output
}

fn collect_json_values(value: &Value, output: &mut Vec<Value>) {
    match value {
        Value::Object(_) => output.push(value.clone()),
        Value::Array(values) => values
            .iter()
            .for_each(|value| collect_json_values(value, output)),
        Value::String(text) => {
            if let Ok(value) = serde_json::from_str::<Value>(text)
                && (value.is_object() || value.is_array())
            {
                collect_json_values(&value, output);
            } else {
                for line in text.lines() {
                    if let Ok(value) = serde_json::from_str::<Value>(line)
                        && (value.is_object() || value.is_array())
                    {
                        collect_json_values(&value, output);
                    }
                }
            }
        }
        _ => {}
    }
}

fn item_matches(item: &Value, predicate: &JsonItemPredicate) -> bool {
    predicate.equals.iter().all(|(path, expected)| {
        item.pointer(path).or_else(|| dotted_value(item, path)) == Some(expected)
    }) && predicate.not_equals.iter().all(|(path, rejected)| {
        item.pointer(path)
            .or_else(|| dotted_value(item, path))
            .is_none_or(|value| value != rejected)
    }) && predicate.non_empty.iter().all(|path| {
        item.pointer(path)
            .or_else(|| dotted_value(item, path))
            .is_some_and(|value| json_len(value).is_ok_and(|length| length != 0))
    })
}

fn selected_path(value: &Value) -> Result<PathBuf, AppError> {
    Ok(PathBuf::from(value.as_str().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Path predicate selected a non-string",
        )
    })?))
}

fn json_len(value: &Value) -> Result<usize, AppError> {
    match value {
        Value::Array(values) => Ok(values.len()),
        Value::Object(values) => Ok(values.len()),
        Value::String(value) => Ok(value.chars().count()),
        _ => Err(fail(
            ErrorKind::InvalidState,
            "Length predicate selected a scalar JSON value",
        )),
    }
}

fn json_strings(path: &Path) -> Result<Vec<String>, AppError> {
    let value: Value = serde_json::from_slice(&fs::read(path)?)?;
    let values = match value {
        Value::Array(values) => values,
        Value::Object(object) => object
            .get("ids")
            .or_else(|| object.get("values"))
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Expected string array"))?,
        _ => {
            return Err(fail(ErrorKind::InvalidState, "Expected string array"));
        }
    };
    values
        .into_iter()
        .map(|value| {
            value
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| fail(ErrorKind::InvalidState, "Expected string array item"))
        })
        .collect()
}

fn nested_values(item: &Value) -> BTreeSet<String> {
    let mut values = BTreeSet::new();
    if let Some(object) = item.as_object() {
        for (key, value) in object {
            if key == "id"
                && let Some(text) = value.as_str()
            {
                values.insert(text.to_owned());
            }
            collect_leaf_strings(value, &mut values);
        }
    }
    values
}

fn collect_leaf_strings(value: &Value, output: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            output.insert(text.clone());
        }

        Value::Array(values) => {
            for value in values {
                collect_leaf_strings(value, output);
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                collect_leaf_strings(value, output);
            }
        }
        _ => {}
    }
}

fn collect_integer_arrays(value: &Value, output: &mut BTreeSet<usize>) -> Result<(), AppError> {
    match value {
        Value::Array(values) => {
            for value in values {
                if let Some(number) = value.as_u64() {
                    output.insert(usize::try_from(number)?);
                } else if value.is_array() || value.is_object() {
                    collect_integer_arrays(value, output)?;
                } else {
                    return Err(fail(
                        ErrorKind::InvalidState,
                        "Union array contains a non-integer",
                    ));
                }
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                collect_integer_arrays(value, output)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn nested_values_match(actual: &BTreeSet<String>, expected: &BTreeSet<String>) -> bool {
    !actual.is_disjoint(expected)
}

fn tree_files(
    root: &Path,
    ignored_extensions: &[String],
) -> Result<BTreeMap<PathBuf, PathBuf>, AppError> {
    let ignored = ignored_extensions
        .iter()
        .map(|extension| extension.trim_start_matches('.').to_owned())
        .collect::<HashSet<_>>();
    files_in(root)?
        .into_iter()
        .filter(|path| {
            !path
                .extension()
                .is_some_and(|extension| ignored.contains(extension.to_string_lossy().as_ref()))
        })
        .map(|path| {
            path.strip_prefix(root)
                .map(Path::to_path_buf)
                .map(|relative| (relative, path))
                .map_err(AppError::from)
        })
        .collect()
}

fn files_in(root: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut pending = vec![root.to_path_buf()];
    let mut output = Vec::new();
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else {
                output.push(entry.path());
            }
        }
    }
    output.sort_unstable();
    Ok(output)
}

fn require_equal<T: Eq + std::fmt::Debug>(
    actual: &T,
    expected: &T,
    description: &str,
) -> Result<(), AppError> {
    if actual != expected {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("{description} did not match: {actual:?} != {expected:?}"),
        ));
    }
    Ok(())
}

fn require_contains(text: &str, expected: &[String], description: &str) -> Result<(), AppError> {
    if let Some(missing) = expected
        .iter()
        .find(|expected| !text.contains(expected.as_str()))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("{description} does not contain {missing}"),
        ));
    }
    Ok(())
}

fn require_not_contains(
    text: &str,
    rejected: &[String],
    description: &str,
) -> Result<(), AppError> {
    if let Some(found) = rejected
        .iter()
        .find(|rejected| text.contains(rejected.as_str()))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("{description} contains forbidden text {found}"),
        ));
    }
    Ok(())
}

fn require_contains_fields(item: &Value, required: &[String]) -> Result<(), AppError> {
    for field in required {
        if item.get(field).is_none() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Collection item lacks conditional field {field}"),
            ));
        }
    }
    Ok(())
}

fn option_path(variables: &VarContext, value: Option<&str>) -> Result<Option<PathBuf>, AppError> {
    value.map(|value| variables.path(value)).transpose()
}

fn interpolate_many(variables: &VarContext, values: &[String]) -> Result<Vec<String>, AppError> {
    values
        .iter()
        .map(|value| variables.interpolate(value))
        .collect()
}

fn dotted_value<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.trim_start_matches('/')
        .replace('~', "~0")
        .split('.')
        .try_fold(value, Value::get)
}

fn scalar_json(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), ToOwned::to_owned)
}

fn extension_matches(path: &Path, expected: &str) -> bool {
    path.extension().is_some_and(|extension| {
        extension
            .to_string_lossy()
            .eq_ignore_ascii_case(expected.trim_start_matches('.'))
    })
}

fn glob_matches(name: &str, pattern: &str) -> bool {
    glob::Pattern::new(pattern).is_ok_and(|pattern| pattern.matches(name))
}

fn git_output(repo: &Path, arguments: &[&str]) -> Result<String, AppError> {
    let output = git_bytes(repo, arguments)?;
    Ok(String::from_utf8(output)?.trim().to_owned())
}

fn git_bytes(repo: &Path, arguments: &[&str]) -> Result<Vec<u8>, AppError> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()?;
    if !output.status.success() {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "Git command failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

fn environment_path(name: &str) -> Result<PathBuf, AppError> {
    let value = env::var_os(name).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            format!("Environment variable {name} is unavailable"),
        )
    })?;
    if value.is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("Environment variable {name} is empty"),
        ));
    }
    Ok(PathBuf::from(value))
}

fn required_context<'a>(context: Option<&'a Context>, name: &str) -> Result<&'a Context, AppError> {
    context.ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            format!("{name} requires Waza context"),
        )
    })
}

fn is_shell_tool(name: &str) -> bool {
    name.rsplit_once('.')
        .map_or(name, |(_, local)| local)
        .eq_ignore_ascii_case("powershell")
        || name
            .rsplit_once('.')
            .map_or(name, |(_, local)| local)
            .eq_ignore_ascii_case("shell")
}

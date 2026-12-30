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
    Check, CheckSpec, FieldSetEqualsFile, JsonAssertion, JsonItemPredicate, KeyValueAssertion,
    NestedSubsetOfFile, ReceiptOccurrence, ReceiptRequirement, StringOrList,
    UnionIntArrayEqualsRange,
};
use crate::paths::{is_within, normalize_path, path_from_file_uri, same_file, sha256_file};
use crate::waza::{Context, ToolEvent, terminal_assistant_message, verify_turn_zero_dispatches};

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
    spec_path: &Path,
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
    let checkout = resolve_checkout(spec_path)?;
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
        Check::EnvIsolation {
            variable,
            same_as,
            within_dir,
            not_within_dir,
            strictly_within_system_temp,
        } => env_isolation(
            &variables.interpolate(variable)?,
            option_path(variables, same_as.as_deref())?.as_deref(),
            option_path(variables, within_dir.as_deref())?.as_deref(),
            option_path(variables, not_within_dir.as_deref())?.as_deref(),
            *strictly_within_system_temp,
        ),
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
            nested_subset_of_file,
            field_set_equals_file,
            last_item_matches,
            any_item_matches,
            forbid_any_item_matches,
        } => json_collection_assert(
            &variables.path(path)?,
            &variables.interpolate(array_pointer)?,
            option_path(variables, id_set_equals_file.as_deref())?.as_deref(),
            option_path(variables, group_set_matches_file.as_deref())?.as_deref(),
            expected_field_sets_by_key,
            nested_subset_of_file.as_ref(),
            field_set_equals_file.as_ref(),
            last_item_matches.as_deref(),
            any_item_matches.as_deref(),
            forbid_any_item_matches.as_deref(),
            variables,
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
            union_int_array_equals_range.as_ref(),
            bind_var.as_deref(),
            variables,
        ),
        Check::TranscriptAssert {
            terminal_only,
            contains,
            contains_any,
            contains_file_trimmed,
            cites_paths,
            cites_paths_from_json,
            contains_json_values,
            cites_json_paths,
        } => transcript_assert(
            required_context(context, "transcript_assert")?,
            *terminal_only,
            &interpolate_many(variables, contains)?,
            &interpolate_many(variables, contains_any)?,
            &interpolate_many(variables, contains_file_trimmed)?
                .iter()
                .map(PathBuf::from)
                .collect::<Vec<_>>(),
            &interpolate_many(variables, cites_paths)?,
            option_path(variables, cites_paths_from_json.as_deref())?.as_deref(),
            contains_json_values,
            cites_json_paths,
            variables,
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
            from_manifest_paths,
        } => turn_zero_dispatches(
            required_context(context, "turn_zero_dispatches")?,
            &variables.interpolate(agent_type)?,
            static_assignments,
            from_file_search.as_ref(),
            from_manifest_outputs,
            from_manifest_paths,
            workspace,
            variables,
        ),
        Check::GitAssert {
            repo,
            head_equals,
            changed_files_between,
            diff_equals_file,
            diff_between_equals_file,
        } => git_assert(
            &variables.path(repo)?,
            head_equals.as_deref(),
            changed_files_between.as_ref(),
            option_path(variables, diff_equals_file.as_deref())?.as_deref(),
            diff_between_equals_file.as_ref(),
            variables,
        ),
    }
}

fn resolve_checkout(spec_path: &Path) -> Result<PathBuf, AppError> {
    if let Some(checkout) = env::var_os("WAZA_CHECKOUT_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(checkout));
    }
    if let Some(checkout) = env::var_os("SS_REVIEW_E2E_CHECKOUT").filter(|value| !value.is_empty())
    {
        let checkout = PathBuf::from(checkout);
        if checkout.is_absolute() {
            return Ok(checkout);
        }
    }
    let absolute_spec = if spec_path.is_absolute() {
        spec_path.to_path_buf()
    } else {
        env::current_dir()?.join(spec_path)
    };
    if let Some(root) = absolute_spec
        .ancestors()
        .find(|ancestor| ancestor.join("Cargo.toml").is_file() && ancestor.join("evals").is_dir())
    {
        return Ok(root.to_path_buf());
    }
    env::current_dir().map_err(|error| {
        fail(
            ErrorKind::InvalidInput,
            format!("Cannot resolve checkout: {error}"),
        )
    })
}

fn env_isolation(
    variable: &str,
    same_as: Option<&Path>,
    within: Option<&Path>,
    outside: Option<&Path>,
    strictly_within_system_temp: bool,
) -> Result<(), AppError> {
    let path = environment_path(variable)?;
    if !path.is_absolute() {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("Environment variable {variable} is not an absolute path"),
        ));
    }
    path_policy(&path, same_as, within, None, outside, None, None)?;
    if strictly_within_system_temp {
        let temporary = fs::canonicalize(env::temp_dir())?;
        if !is_within(&path, &temporary)? || same_file(&path, &temporary)? {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Environment variable {variable} is not isolated below system temp"),
            ));
        }
    }
    Ok(())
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
            && selected != &interpolate_json(expected, variables)?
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
            && selected == &interpolate_json(rejected, variables)?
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
            && !values
                .iter()
                .map(|value| interpolate_json(value, variables))
                .collect::<Result<Vec<_>, _>>()?
                .contains(selected)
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
            if !selected
                .as_str()
                .is_some_and(|actual| actual.eq_ignore_ascii_case(&expected))
            {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!(
                        "JSON pointer {} has the wrong file digest",
                        assertion.pointer
                    ),
                ));
            }
        }
        if let Some(expected) = &assertion.contains {
            let expected = variables.interpolate(expected)?;
            if !selected
                .as_str()
                .is_some_and(|actual| actual.contains(&expected))
            {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!(
                        "JSON pointer {} does not contain the required text",
                        assertion.pointer
                    ),
                ));
            }
        }
        if let Some(rejected) = &assertion.not_contains {
            let rejected = variables.interpolate(rejected)?;
            if selected
                .as_str()
                .is_some_and(|actual| actual.contains(&rejected))
            {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!("JSON pointer {} contains forbidden text", assertion.pointer),
                ));
            }
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "All collection predicates are independent contract fields of one check"
)]
fn json_collection_assert(
    path: &Path,
    pointer: &str,
    id_file: Option<&Path>,
    group_file: Option<&Path>,
    field_sets: &[crate::check::CollectionFieldSet],
    nested_subset: Option<&NestedSubsetOfFile>,
    field_set_file: Option<&FieldSetEqualsFile>,
    last_item: Option<&JsonItemPredicate>,
    any_item: Option<&JsonItemPredicate>,
    forbidden_item: Option<&JsonItemPredicate>,
    variables: &VarContext,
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
    if let Some(predicate) = nested_subset {
        require_nested_subset(items, predicate, variables)?;
    }
    if let Some(predicate) = field_set_file {
        let expected_document: Value =
            serde_json::from_slice(&fs::read(variables.path(&predicate.file)?)?)?;
        let expected_items = expected_document
            .pointer(&predicate.file_array_pointer)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    "Field-set file pointer is not an array",
                )
            })?;
        let actual = items
            .iter()
            .filter_map(|item| select_item_field(item, &predicate.field).cloned())
            .collect::<Vec<_>>();
        let expected_field = predicate.file_field.as_deref().unwrap_or(&predicate.field);
        let expected = expected_items
            .iter()
            .filter_map(|item| select_item_field(item, expected_field).cloned())
            .collect::<Vec<_>>();
        if actual.len() != items.len()
            || expected.len() != expected_items.len()
            || !json_value_sets_equal(&actual, &expected)
        {
            return Err(fail(
                ErrorKind::InvalidState,
                "Collection projected field set did not match",
            ));
        }
    }
    if let Some(predicate) = last_item
        && !items
            .last()
            .is_some_and(|item| item_matches(item, predicate))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The final collection item did not match the requested predicate",
        ));
    }
    if let Some(predicate) = any_item
        && !items.iter().any(|item| item_matches(item, predicate))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "No collection item matched the requested predicate",
        ));
    }
    if let Some(predicate) = forbidden_item
        && items.iter().any(|item| item_matches(item, predicate))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "A collection item matched a forbidden predicate",
        ));
    }
    Ok(())
}

fn select_item_field<'a>(item: &'a Value, selector: &str) -> Option<&'a Value> {
    if selector.starts_with('/') {
        item.pointer(selector)
    } else {
        item.get(selector)
    }
}

fn require_nested_subset(
    items: &[Value],
    predicate: &NestedSubsetOfFile,
    variables: &VarContext,
) -> Result<(), AppError> {
    let expected_document: Value =
        serde_json::from_slice(&fs::read(variables.path(&predicate.file)?)?)?;
    let expected_items = expected_document
        .pointer(&predicate.file_array_pointer)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Nested subset file pointer is not an array",
            )
        })?;
    let mut expected = Vec::new();
    for item in expected_items {
        let nested = if let Some(pointer) = &predicate.file_nested_array_pointer {
            item.pointer(pointer)
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidState,
                        "Nested subset expected pointer is not an array",
                    )
                })?
                .as_slice()
        } else {
            std::slice::from_ref(item)
        };
        expected.extend(
            nested
                .iter()
                .map(|item| projected_tuple(item, &predicate.fields)),
        );
    }
    let expected = expected.into_iter().collect::<Result<Vec<_>, _>>()?;
    for item in items {
        let mut nested_arrays = Vec::new();
        collect_nested_pointer_arrays(item, &predicate.item_array_pointer, &mut nested_arrays)?;
        for nested in nested_arrays {
            for nested_item in nested {
                let actual = projected_tuple(nested_item, &predicate.fields)?;
                if !expected.contains(&actual) {
                    return Err(fail(
                        ErrorKind::InvalidState,
                        "A collection item projected fields not present in the expected file",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn collect_nested_pointer_arrays<'a>(
    value: &'a Value,
    pointer: &str,
    output: &mut Vec<&'a [Value]>,
) -> Result<(), AppError> {
    if let Some(selected) = value.pointer(pointer) {
        let array = selected.as_array().ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Nested subset item pointer is not an array",
            )
        })?;
        output.push(array);
    }
    match value {
        Value::Array(values) => {
            for value in values {
                collect_nested_pointer_arrays(value, pointer, output)?;
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                collect_nested_pointer_arrays(value, pointer, output)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn projected_tuple(item: &Value, fields: &[String]) -> Result<Vec<Value>, AppError> {
    fields
        .iter()
        .map(|field| {
            item.get(field).cloned().ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    format!("Projected collection item is missing field {field}"),
                )
            })
        })
        .collect()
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
            if candidate.join(file_name).is_file() {
                found = is_within(&candidate, parent)?;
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
        .filter_map(|line| split_key_value(line))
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
            KeyValueAssertion::Contains { value } => {
                let required = match value {
                    StringOrList::One(value) => vec![value.clone()],
                    StringOrList::Many(values) => values.clone(),
                };
                for value in required {
                    if !actual.contains(&variables.interpolate(&value)?) {
                        return Err(fail(
                            ErrorKind::InvalidState,
                            format!("Text field {key} does not contain the required text"),
                        ));
                    }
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
    union_range: Option<&UnionIntArrayEqualsRange>,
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
            parent_name.is_none_or(|expected| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == expected)
            })
        })
        .collect::<Vec<_>>();
    let mut selected = Vec::new();
    for path in matches {
        if let Some(expected) = digest {
            let expected = variables.interpolate(expected)?;
            if !sha256_file(&path)?.eq_ignore_ascii_case(&expected) {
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
            let expected = variables.path(expected)?;
            let Some(actual) = value.pointer(pointer).and_then(Value::as_str) else {
                continue;
            };
            let actual_path = Path::new(actual);
            let same = match same_file(actual_path, &expected) {
                Ok(same) => same,
                Err(error) => {
                    if actual_path.try_exists()? && expected.try_exists()? {
                        return Err(error);
                    }
                    false
                }
            };
            if !same && normalize_path(actual_path)? != normalize_path(&expected)? {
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
    if let Some(suffix) = parent_suffix
        && selected.iter().any(|path| {
            !path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name.to_string_lossy().ends_with(suffix))
        })
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "A file-search result has the wrong parent suffix",
        ));
    }
    if let Some(pattern) = sibling_pattern {
        for path in &selected {
            let parent = path
                .parent()
                .ok_or_else(|| fail(ErrorKind::InvalidState, "Matched file has no parent"))?;
            let forbidden = fs::read_dir(parent)?.filter_map(Result::ok).any(|entry| {
                entry
                    .path()
                    .file_name()
                    .is_some_and(|name| glob_matches(&name.to_string_lossy(), pattern))
            });
            if forbidden {
                return Err(fail(
                    ErrorKind::InvalidState,
                    "A file-search result has a forbidden sibling",
                ));
            }
        }
    }
    if let Some(range) = union_range {
        let mut actual = BTreeSet::new();
        let mut total_seen = 0_usize;
        for path in &selected {
            let value: Value = serde_json::from_slice(&fs::read(path)?)?;
            let values = value
                .pointer(&range.array_pointer)
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidState,
                        "Union range pointer is not an integer array",
                    )
                })?;
            total_seen = total_seen.saturating_add(values.len());
            for value in values {
                actual.insert(usize::try_from(value.as_u64().ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidState,
                        "Union range array contains a non-integer",
                    )
                })?)?);
            }
        }
        require_equal(
            &actual,
            &(range.start..=range.end).collect(),
            "file-search integer union",
        )?;
        require_equal(
            &total_seen,
            &actual.len(),
            "file-search integer exact-once count",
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

#[expect(
    clippy::too_many_arguments,
    reason = "All transcript inputs are independent contract fields of one check"
)]
fn transcript_assert(
    context: &Context,
    terminal_only: bool,
    contains: &[String],
    contains_any: &[String],
    files: &[PathBuf],
    paths: &[String],
    paths_file: Option<&Path>,
    value_sources: &[crate::check::JsonTranscriptValueSource],
    path_sources: &[crate::check::JsonTranscriptPathSource],
    variables: &VarContext,
) -> Result<(), AppError> {
    let transcript = if terminal_only {
        terminal_assistant_message(&context.grading.transcript)?
    } else {
        context
            .grading
            .transcript
            .iter()
            .filter(|event| event.event_type == "assistant.message")
            .filter_map(|event| event.content.as_deref())
            .collect::<Vec<_>>()
            .join("\n")
    };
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
    for source in value_sources {
        let document: Value = serde_json::from_slice(&fs::read(variables.path(&source.path)?)?)?;
        let values = document
            .pointer(&source.array_pointer)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    "Transcript value pointer is not an array",
                )
            })?;
        for value in values {
            let selected = value
                .pointer(&source.value_pointer)
                .and_then(Value::as_str)
                .ok_or_else(|| fail(ErrorKind::InvalidState, "Transcript value is not a string"))?;
            require_contains(&transcript, &[selected.to_owned()], "assistant transcript")?;
        }
    }
    for source in path_sources {
        let document: Value = serde_json::from_slice(&fs::read(variables.path(&source.path)?)?)?;
        let values = document
            .pointer(&source.array_pointer)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    "Transcript path pointer is not an array",
                )
            })?;
        for value in values {
            let component = value
                .pointer(&source.value_pointer)
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidState,
                        "Transcript path value is not a string",
                    )
                })?;
            citations.push(format!(
                "{}{component}{}",
                variables.interpolate(&source.prefix)?,
                variables.interpolate(&source.suffix)?
            ));
        }
    }
    for citation in citations {
        if !transcript_cites_path(&transcript, Path::new(&citation))? {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Transcript does not cite {citation}"),
            ));
        }
    }
    Ok(())
}

fn transcript_cites_path(transcript: &str, expected: &Path) -> Result<bool, AppError> {
    let expected = normalize_path(expected)?;
    let spelling = expected.to_string_lossy().into_owned();
    if transcript.contains(&spelling)
        || transcript.contains(&format!(r"\\?\{}", expected.display()))
    {
        return Ok(true);
    }
    let matcher = regex::Regex::new(r#"(?i)file://[^ \t\r\n<>"\]\)]+[^ \t\r\n<>"\]\),.;:!?]"#)
        .map_err(|error| {
            fail(
                ErrorKind::InvalidState,
                format!("Cannot compile the file-URI transcript matcher: {error}"),
            )
        })?;
    for candidate in matcher.find_iter(transcript) {
        let Ok(path) = path_from_file_uri(candidate.as_str()) else {
            continue;
        };
        if normalize_path(&path)? == expected {
            return Ok(true);
        }
    }
    Ok(false)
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
        let mut matches = receipt_matches(&context.grading.tool_events, requirement, variables)?;
        if matches.is_empty() && requirement.fallback_workspace_json_scan {
            if !successful_shell_matches_commands(
                &context.grading.tool_events,
                &requirement.command_substrings,
            ) {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!(
                        "No successful shell command matched receipt {}",
                        requirement.name
                    ),
                ));
            }
            matches = workspace_json_matches(workspace, requirement, variables)?;
            if matches.len() != 1 {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!(
                        "Workspace fallback for {} found {} matches",
                        requirement.name,
                        matches.len()
                    ),
                ));
            }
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

#[expect(
    clippy::too_many_arguments,
    reason = "All dispatch identity sources are independent contract fields of one check"
)]
fn turn_zero_dispatches(
    context: &Context,
    agent_type: &str,
    static_assignments: &[String],
    file_search: Option<&(String, String)>,
    manifest_outputs: &[String],
    manifest_paths: &[crate::check::ManifestAssignmentSource],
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
    for source in manifest_paths {
        let path = variables.path(&source.path)?;
        let document: Value = serde_json::from_slice(&fs::read(path)?)?;
        let items = document
            .pointer(&source.array_pointer)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    "Managed-worker manifest pointer is not an array",
                )
            })?;
        for item in items {
            if source
                .filter
                .as_ref()
                .is_some_and(|predicate| !item_matches(item, predicate))
            {
                continue;
            }
            let output = item
                .pointer(&source.output_pointer)
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidState,
                        "Managed-worker manifest omitted an output path",
                    )
                })?;
            let suffix = variables.interpolate(&source.assignment_suffix)?;
            assignments.push(
                Path::new(output)
                    .join(suffix)
                    .to_string_lossy()
                    .into_owned(),
            );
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
    diff_between_file: Option<&(String, String, String)>,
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
    if let Some((left, right, expected_file)) = diff_between_file {
        let left = variables.interpolate(left)?;
        let right = variables.interpolate(right)?;
        let expected = fs::read(variables.path(expected_file)?)?;
        let actual = git_bytes(repo, &["diff", "--no-ext-diff", &left, &right, "--"])?;
        if actual.trim_ascii_end() != expected.trim_ascii_end() {
            return Err(fail(
                ErrorKind::InvalidState,
                "Git revision diff bytes did not match",
            ));
        }
    }
    Ok(())
}

fn receipt_matches(
    events: &[ToolEvent],
    requirement: &ReceiptRequirement,
    variables: &VarContext,
) -> Result<Vec<(usize, Value)>, AppError> {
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
            if receipt_predicates_match(&receipt, requirement, variables)? {
                matches.push((index, receipt));
            }
        }
    }
    Ok(matches)
}

fn workspace_json_matches(
    workspace: &Path,
    requirement: &ReceiptRequirement,
    variables: &VarContext,
) -> Result<Vec<(usize, Value)>, AppError> {
    let mut matches = Vec::new();
    for path in files_in(workspace)? {
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&fs::read(path)?) else {
            continue;
        };
        if receipt_predicates_match(&value, requirement, variables)? {
            matches.push((0, value));
        }
    }
    Ok(matches)
}

fn receipt_predicates_match(
    receipt: &Value,
    requirement: &ReceiptRequirement,
    variables: &VarContext,
) -> Result<bool, AppError> {
    for (field, expected) in &requirement.predicates {
        let expected = match expected {
            Value::String(text) => Value::String(variables.interpolate(text)?),
            other => other.clone(),
        };
        if receipt
            .pointer(field)
            .or_else(|| dotted_value(receipt, field))
            != Some(&expected)
        {
            return Ok(false);
        }
    }
    Ok(true)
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
    }) && predicate.contains.iter().all(|(path, expected)| {
        item.pointer(path)
            .or_else(|| dotted_value(item, path))
            .and_then(Value::as_str)
            .is_some_and(|actual| actual.contains(expected))
    }) && predicate.not_contains.iter().all(|(path, rejected)| {
        item.pointer(path)
            .or_else(|| dotted_value(item, path))
            .and_then(Value::as_str)
            .is_none_or(|actual| !actual.contains(rejected))
    }) && predicate.set_equals.iter().all(|(path, expected)| {
        let Some(actual) = item.pointer(path).or_else(|| dotted_value(item, path)) else {
            return false;
        };
        let Some(actual) = actual.as_array() else {
            return false;
        };
        json_value_sets_equal(actual, expected)
    })
}

fn json_value_sets_equal(actual: &[Value], expected: &[Value]) -> bool {
    actual.len() == expected.len()
        && actual.iter().all(|actual| {
            expected
                .iter()
                .any(|expected| projected_value_matches(actual, expected))
        })
        && expected.iter().all(|expected| {
            actual
                .iter()
                .any(|actual| projected_value_matches(actual, expected))
        })
}

fn projected_value_matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected
            .iter()
            .all(|(key, expected)| actual.get(key) == Some(expected)),
        _ => actual == expected,
    }
}

fn successful_shell_matches_commands(events: &[ToolEvent], substrings: &[String]) -> bool {
    events.iter().any(|event| {
        event.success == Some(true)
            && is_shell_tool(&event.tool_name)
            && event
                .args
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| substrings.iter().all(|expected| command.contains(expected)))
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

fn interpolate_json(value: &Value, variables: &VarContext) -> Result<Value, AppError> {
    match value {
        Value::String(text) => variables.interpolate(text).map(Value::String),
        Value::Array(values) => values
            .iter()
            .map(|value| interpolate_json(value, variables))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(values) => values
            .iter()
            .map(|(key, value)| {
                Ok((
                    variables.interpolate(key)?,
                    interpolate_json(value, variables)?,
                ))
            })
            .collect::<Result<serde_json::Map<_, _>, AppError>>()
            .map(Value::Object),
        other => Ok(other.clone()),
    }
}

fn trim_markdown_field(value: &str) -> &str {
    let value = value.trim();
    let value = value.trim_start_matches(['-', '*', ' ']).trim();
    value.trim_matches('`').trim()
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let colon = line.find(':');
    let equals = line.find('=');
    let delimiter = match (colon, equals) {
        (Some(colon), Some(equals)) => {
            if colon < equals {
                Some(':')
            } else {
                Some('=')
            }
        }
        (Some(_), None) => Some(':'),
        (None, Some(_)) => Some('='),
        (None, None) => None,
    }?;
    line.split_once(delimiter)
        .map(|(key, value)| (trim_markdown_field(key), trim_markdown_field(value)))
}

fn extension_matches(path: &Path, expected: &str) -> bool {
    path.extension().is_some_and(|extension| {
        extension
            .to_string_lossy()
            .eq_ignore_ascii_case(expected.trim_start_matches('.'))
    })
}

fn glob_matches(name: &str, pattern: &str) -> bool {
    let mut name = name.chars().peekable();
    let mut pattern = pattern.chars().peekable();
    let mut star_name = None;
    let mut star_pattern = pattern.clone();

    while name.peek().is_some() {
        match pattern.next_if(|next| matches!(next, '?') || name.peek() == Some(next)) {
            Some(_) => {
                name.next();
            }
            None if pattern.peek() == Some(&'*') => {
                pattern.next();
                star_name = Some(name.clone());
                star_pattern = pattern.clone();
            }
            None if let Some(retry) = &mut star_name => {
                retry.next();
                name = retry.clone();
                pattern = star_pattern.clone();
            }
            None => return false,
        }
    }
    pattern.all(|character| character == '*')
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

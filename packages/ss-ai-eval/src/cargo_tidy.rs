//! Grades the declarative Cargo dependency-tidiness contract.

use std::collections::BTreeMap;
use std::path::Path;

use jiff::Timestamp;
use ohno::AppError;
use semver::VersionReq;
use serde::Deserialize;
use ss_ai_cargo::{Dependency, Inventory, generate_inventory};
use ss_ai_runtime::{ErrorKind, fail};

use crate::expect::load_expectation;

/// Fixture-specific Cargo declarations required in addition to universal rules.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Dependencies that must be present in the workspace dependency table.
    #[serde(default)]
    pub centralized_deps: Vec<DependencyName>,
    /// Features that must be absent from one workspace dependency.
    #[serde(default)]
    pub removed_features: Vec<RemovedFeature>,
    /// Features that must replace another feature in one workspace dependency.
    #[serde(default)]
    pub replaced_features: Vec<ReplacedFeature>,
    /// Versions that must differ from the supplied pre-tidy spelling.
    #[serde(default)]
    pub bumped_deps: Vec<BumpedDependency>,
    /// Whether minimum-version bump checks are part of this task.
    #[serde(default)]
    pub require_bumps: bool,
    /// Universal feature names accepted for every workspace dependency.
    #[serde(default)]
    pub default_allowed_features: Vec<String>,
    /// Additional accepted feature names keyed by dependency.
    #[serde(default)]
    pub crate_allowed_features: BTreeMap<String, Vec<String>>,
}

/// Names one dependency declaration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct DependencyName {
    /// Cargo dependency key.
    pub name: String,
}

/// Describes a workspace feature that must have been removed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RemovedFeature {
    /// Cargo dependency key.
    pub name: String,
    /// Feature that must not remain declared.
    pub feature: String,
}

/// Describes a feature moved to its project-approved replacement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ReplacedFeature {
    /// Cargo dependency key.
    pub name: String,
    /// Replacement feature that must be present.
    pub must_have: String,
    /// Previous feature that must be absent.
    pub must_not_have: String,
}

/// Describes one version that the tidy workflow must update.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct BumpedDependency {
    /// Cargo dependency key.
    pub name: String,
    /// Version requirement before tidying.
    pub original_version: String,
}

/// Grades a workspace using the in-process Cargo inventory implementation.
pub fn grade(workspace: &Path, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    grade_with_expectations(workspace, &expectations)
}

/// Grades an already parsed expectation document for isolated tests.
pub fn grade_with_expectations(
    workspace: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let scanned_at = "2026-01-01T00:00:00Z"
        .parse::<Timestamp>()
        .map_err(|error| {
            fail(
                ErrorKind::InvalidState,
                format!("The deterministic inventory timestamp is invalid: {error}"),
            )
        })?;
    let inventory = generate_inventory(workspace, scanned_at).map_err(|error| {
        fail(
            ErrorKind::InvalidState,
            format!("Cannot generate the Cargo inventory: {error}"),
        )
    })?;
    let violations = violations(&inventory, expectations)?;
    if violations.is_empty() {
        return Ok(());
    }
    Err(fail(
        ErrorKind::InvalidState,
        format!(
            "Found {} Cargo tidiness violation(s):\n- {}",
            violations.len(),
            violations.join("\n- ")
        ),
    ))
}

/// Returns every universal and fixture-specific policy violation.
pub fn violations(
    inventory: &Inventory,
    expectations: &Expectations,
) -> Result<Vec<String>, AppError> {
    let mut violations = Vec::new();
    for dependency in &inventory.dependencies {
        if dependency.section == "workspace.dependencies" {
            check_padding(dependency, &mut violations)?;
            if dependency.default_features != Some(false) {
                violations.push(format!(
                    "{} is missing default-features = false",
                    dependency.name
                ));
            }
            let default_allowed = &expectations.default_allowed_features;
            let crate_allowed = expectations
                .crate_allowed_features
                .get(&dependency.name)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for feature in dependency.features.as_deref().unwrap_or_default() {
                if !default_allowed
                    .iter()
                    .chain(crate_allowed)
                    .any(|allowed| allowed == feature)
                {
                    violations.push(format!(
                        "{} declares non-allowlisted feature {feature}",
                        dependency.name
                    ));
                }
            }
        } else if dependency.version.is_some()
            && matches!(
                dependency.section.as_str(),
                "dependencies" | "dev-dependencies" | "build-dependencies"
            )
        {
            violations.push(format!(
                "{} pins a package-level version in {}:{}",
                dependency.name, dependency.manifest, dependency.line
            ));
        }
    }
    for required in &expectations.centralized_deps {
        if workspace_dependency(inventory, &required.name).is_none() {
            violations.push(format!(
                "{} is missing from [workspace.dependencies]",
                required.name
            ));
        }
    }
    for removed in &expectations.removed_features {
        if dependency_has_feature(
            workspace_dependency(inventory, &removed.name),
            &removed.feature,
        ) {
            violations.push(format!(
                "{} still declares removed feature {}",
                removed.name, removed.feature
            ));
        }
    }
    for replaced in &expectations.replaced_features {
        let Some(dependency) = workspace_dependency(inventory, &replaced.name) else {
            violations.push(format!(
                "{} is missing from [workspace.dependencies]",
                replaced.name
            ));
            continue;
        };
        if !dependency_has_feature(Some(dependency), &replaced.must_have) {
            violations.push(format!(
                "{} is missing replacement feature {}",
                replaced.name, replaced.must_have
            ));
        }
        if dependency_has_feature(Some(dependency), &replaced.must_not_have) {
            violations.push(format!(
                "{} still declares replaced feature {}",
                replaced.name, replaced.must_not_have
            ));
        }
    }
    if expectations.require_bumps {
        for bump in &expectations.bumped_deps {
            let Some(dependency) = workspace_dependency(inventory, &bump.name) else {
                violations.push(format!(
                    "{} is missing for the required version bump",
                    bump.name
                ));
                continue;
            };
            let Some(actual) = dependency.version.as_deref() else {
                violations.push(format!(
                    "{} is missing a workspace version for the required bump",
                    bump.name
                ));
                continue;
            };
            if version_matches_original(actual, &bump.original_version)? {
                violations.push(format!(
                    "{} retained original version {}",
                    bump.name, bump.original_version
                ));
            }
        }
    }
    Ok(violations)
}

fn workspace_dependency<'a>(inventory: &'a Inventory, name: &str) -> Option<&'a Dependency> {
    inventory.dependencies.iter().find(|dependency| {
        dependency.section == "workspace.dependencies" && dependency.name == name
    })
}

fn dependency_has_feature(dependency: Option<&Dependency>, feature: &str) -> bool {
    dependency
        .and_then(|entry| entry.features.as_deref())
        .is_some_and(|features| features.iter().any(|candidate| candidate == feature))
}

fn check_padding(dependency: &Dependency, output: &mut Vec<String>) -> Result<(), AppError> {
    let Some(version) = dependency.version.as_deref() else {
        return Ok(());
    };
    for comparator in version
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        VersionReq::parse(comparator).map_err(|error| {
            fail(
                ErrorKind::InvalidInput,
                format!(
                    "Invalid workspace version requirement for {}: {comparator}: {error}",
                    dependency.name
                ),
            )
        })?;
        if numeric_component_count(comparator) < 3 && padding_preserves_compatibility(comparator) {
            output.push(format!(
                "{} has unpadded version requirement {comparator} in {}:{}",
                dependency.name, dependency.manifest, dependency.line
            ));
        }
    }
    Ok(())
}

fn numeric_component_count(requirement: &str) -> usize {
    requirement
        .trim_start_matches(['^', '~', '=', '<', '>', ' '])
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .take_while(|component| {
            component
                .chars()
                .all(|character| character.is_ascii_digit())
        })
        .count()
}

fn padding_preserves_compatibility(requirement: &str) -> bool {
    let trimmed = requirement.trim();
    let operator = trimmed
        .chars()
        .take_while(|character| ['^', '~', '=', '<', '>'].contains(character))
        .collect::<String>();
    let core = trimmed
        .trim_start_matches(['^', '~', '=', '<', '>', ' '])
        .split(['-', '+'])
        .next()
        .unwrap_or_default();
    // Cargo's bare and caret `0.0` requirements include 0.x, whereas `0.0.0`
    // narrows the accepted range to 0.0.x. The compatibility exception is
    // intentionally restricted to this all-zero spelling.
    !((operator.is_empty() || operator == "^")
        && core.split('.').count() < 3
        && core
            .split('.')
            .all(|component| component.parse::<u64>().is_ok_and(|value| value == 0)))
}

fn version_matches_original(actual: &str, original: &str) -> Result<bool, AppError> {
    let normalized_actual = normalized_requirement(actual)?;
    let normalized_original = normalized_requirement(original)?;
    let padded = pad_requirement(original);
    let normalized_padded = normalized_requirement(&padded)?;
    Ok(normalized_actual == normalized_original || normalized_actual == normalized_padded)
}

fn normalized_requirement(requirement: &str) -> Result<String, AppError> {
    VersionReq::parse(requirement)
        .map(|parsed| parsed.to_string())
        .map_err(|error| {
            fail(
                ErrorKind::InvalidInput,
                format!("Invalid version requirement {requirement}: {error}"),
            )
        })
}

fn pad_requirement(requirement: &str) -> String {
    let stripped = requirement.trim_start_matches(['^', '~', '=', '<', '>', ' ']);
    let mut components = stripped
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .collect::<Vec<_>>();
    while components.len() < 3 {
        components.push("0");
    }
    components.join(".")
}

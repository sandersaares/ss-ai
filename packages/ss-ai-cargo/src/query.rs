//! Projection and pagination of persisted Cargo inventories.

use serde_json::{Value, json};

use crate::Inventory;

/// Selects which inventory records participate in a query.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InventoryQuerySection {
    /// Workspace dependency declarations.
    WorkspaceDeps,
    /// Workspace crate manifest summaries.
    Crates,
    /// Per-crate dependency declarations.
    CrateDeps,
    /// Every supported record kind.
    All,
}

/// Filters, projects, and byte-bounds a persisted inventory page.
///
/// # Errors
///
/// Returns an error when the projected JSON cannot be serialized.
pub fn query_inventory(
    inventory: &Inventory,
    section: InventoryQuerySection,
    crate_name: Option<&str>,
    dependency: Option<&str>,
    offset: usize,
    limit: usize,
    budget_bytes: usize,
) -> Result<Value, serde_json::Error> {
    let mut matches = Vec::new();
    if matches!(
        section,
        InventoryQuerySection::WorkspaceDeps | InventoryQuerySection::All
    ) {
        for declaration in inventory
            .dependencies
            .iter()
            .filter(|entry| entry.section == "workspace.dependencies")
            .filter(|entry| dependency.is_none_or(|name| entry.name == name))
        {
            matches.push(json!({
                "section": "workspace-deps",
                "manifest": declaration.manifest,
                "package": declaration.package,
                "dependencySection": declaration.section,
                "target": declaration.target,
                "name": declaration.name,
                "version": declaration.version,
                "path": declaration.path,
                "workspace": declaration.workspace,
                "defaultFeatures": declaration.default_features,
                "features": declaration.features,
                "sameWorkspace": declaration.same_workspace,
                "style": declaration.style,
                "line": declaration.line
            }));
        }
    }
    if matches!(
        section,
        InventoryQuerySection::Crates | InventoryQuerySection::All
    ) {
        for manifest in inventory
            .member_manifests
            .iter()
            .filter(|entry| crate_name.is_none_or(|name| entry.package.as_deref() == Some(name)))
            .filter(|_| dependency.is_none())
        {
            matches.push(json!({
                "section": "crates",
                "path": manifest.path,
                "package": manifest.package
            }));
        }
    }
    if matches!(
        section,
        InventoryQuerySection::CrateDeps | InventoryQuerySection::All
    ) {
        for declaration in inventory
            .dependencies
            .iter()
            .filter(|entry| entry.section != "workspace.dependencies")
            .filter(|entry| crate_name.is_none_or(|name| entry.package.as_deref() == Some(name)))
            .filter(|entry| dependency.is_none_or(|name| entry.name == name))
        {
            matches.push(json!({
                "section": "crate-deps",
                "manifest": declaration.manifest,
                "package": declaration.package,
                "dependencySection": declaration.section,
                "target": declaration.target,
                "name": declaration.name,
                "version": declaration.version,
                "path": declaration.path,
                "workspace": declaration.workspace,
                "defaultFeatures": declaration.default_features,
                "features": declaration.features,
                "sameWorkspace": declaration.same_workspace,
                "style": declaration.style,
                "line": declaration.line
            }));
        }
    }

    let total_matches = matches.len();
    let bounded_limit = limit.max(1);
    let mut items = Vec::new();
    for item in matches.into_iter().skip(offset).take(bounded_limit) {
        items.push(item);
        let next_offset = offset.saturating_add(items.len());
        let page = page(total_matches, offset, &items, next_offset);
        if items.len() > 1 && serde_json::to_vec(&page)?.len().saturating_add(1) > budget_bytes {
            items.pop();
            break;
        }
    }
    let next_offset = offset.saturating_add(items.len());
    Ok(page(total_matches, offset, &items, next_offset))
}

fn page(total_matches: usize, offset: usize, items: &[Value], next_offset: usize) -> Value {
    let complete = next_offset >= total_matches;
    json!({
        "totalMatches": total_matches,
        "offset": offset,
        "items": items,
        "nextOffset": if complete { None } else { Some(next_offset) },
        "complete": complete
    })
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "Tests use bounded fixture indexes and fixed serialization expectations"
)]
mod tests {
    use std::num::NonZeroUsize;

    use super::{InventoryQuerySection, query_inventory};
    use crate::{Dependency, Inventory, MemberManifest, WorkspaceManifest};

    fn inventory() -> Inventory {
        Inventory {
            schema_version: 1,
            workspace_root: "root".into(),
            workspace_manifest: WorkspaceManifest {
                path: "Cargo.toml".into(),
                package: None,
                is_virtual_workspace: true,
            },
            member_manifests: vec![
                MemberManifest {
                    path: "alpha/Cargo.toml".into(),
                    package: Some("alpha".into()),
                },
                MemberManifest {
                    path: "beta/Cargo.toml".into(),
                    package: Some("beta".into()),
                },
            ],
            scanned_at: "2026-01-01T00:00:00Z".into(),
            dependencies: (0..30)
                .map(|index| Dependency {
                    manifest: if index < 2 {
                        "Cargo.toml"
                    } else {
                        "alpha/Cargo.toml"
                    }
                    .into(),
                    package: if index < 2 {
                        None
                    } else {
                        Some("alpha".into())
                    },
                    section: if index < 2 {
                        "workspace.dependencies"
                    } else {
                        "dependencies"
                    }
                    .into(),
                    target: None,
                    name: format!("dep-{index:02}"),
                    style: "table".into(),
                    version: Some("1".into()),
                    path: None,
                    workspace: Some(index >= 2),
                    default_features: None,
                    features: None,
                    same_workspace: false,
                    resolved_manifest: None,
                    raw: format!("dep-{index:02} = \"1\""),
                    line: NonZeroUsize::new(index + 1).unwrap(),
                })
                .collect(),
        }
    }

    #[test]
    fn query_filters_sections_crates_and_dependencies() {
        let inventory = inventory();

        let workspace = query_inventory(
            &inventory,
            InventoryQuerySection::WorkspaceDeps,
            None,
            None,
            0,
            25,
            4096,
        )
        .unwrap();
        assert_eq!(workspace["totalMatches"], 2);
        assert!(
            workspace["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["section"] == "workspace-deps")
        );
        assert_eq!(workspace["items"][0]["style"], "table");
        assert!(workspace["items"][0]["defaultFeatures"].is_null());
        assert_eq!(workspace["items"][0]["sameWorkspace"], false);

        let crate_page = query_inventory(
            &inventory,
            InventoryQuerySection::Crates,
            Some("beta"),
            None,
            0,
            25,
            4096,
        )
        .unwrap();
        assert_eq!(crate_page["totalMatches"], 1);
        assert_eq!(crate_page["items"][0]["package"], "beta");

        let dependency = query_inventory(
            &inventory,
            InventoryQuerySection::CrateDeps,
            Some("alpha"),
            Some("dep-07"),
            0,
            25,
            4096,
        )
        .unwrap();
        assert_eq!(dependency["totalMatches"], 1);
        assert_eq!(dependency["items"][0]["name"], "dep-07");
    }

    #[test]
    fn root_package_dependencies_are_crate_dependencies() {
        let mut inventory = inventory();
        inventory.workspace_manifest.package = Some("root-package".into());
        inventory.dependencies.push(Dependency {
            manifest: "Cargo.toml".into(),
            package: Some("root-package".into()),
            section: "build-dependencies".into(),
            target: None,
            name: "root-build".into(),
            style: "inline-table".into(),
            version: Some("1".into()),
            path: None,
            workspace: None,
            default_features: Some(false),
            features: Some(vec![]),
            same_workspace: true,
            resolved_manifest: None,
            raw: "root-build = \"1\"".into(),
            line: NonZeroUsize::new(50).unwrap(),
        });

        let page = query_inventory(
            &inventory,
            InventoryQuerySection::CrateDeps,
            Some("root-package"),
            None,
            0,
            25,
            4096,
        )
        .unwrap();

        assert_eq!(page["totalMatches"], 1);
        let row = &page["items"][0];
        assert_eq!(row["name"], "root-build");
        assert_eq!(row["defaultFeatures"], false);
        assert_eq!(row["sameWorkspace"], true);
    }

    #[test]
    fn query_paginates_within_the_serialized_budget() {
        let inventory = inventory();
        let page = query_inventory(
            &inventory,
            InventoryQuerySection::All,
            None,
            None,
            0,
            25,
            700,
        )
        .unwrap();

        assert!(serde_json::to_vec(&page).unwrap().len() < 700);
        assert!(!page["items"].as_array().unwrap().is_empty());
        assert!(!page["complete"].as_bool().unwrap());
        assert!(page["nextOffset"].as_u64().unwrap() < 25);
    }
}

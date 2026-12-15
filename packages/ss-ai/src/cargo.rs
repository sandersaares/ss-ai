//! Local Cargo inventory command and its file publication boundary.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use ohno::AppError;
use ss_ai_cargo::{
    INVENTORY_SCHEMA_VERSION, Inventory, InventoryQuerySection, generate_inventory, query_inventory,
};
use ss_ai_runtime::{
    Clock, DEFAULT_OUTPUT_BUDGET_BYTES, FileTransaction, caused_by, emit_bounded_json, fail,
    require_existing_directory,
};

/// Parses the local commands independently of provider initialization.
#[derive(Debug, Parser)]
#[command(name = "ss-ai cargo", about = "Inspect Cargo workspaces")]
struct CargoCli {
    #[command(subcommand)]
    command: CargoCommand,
}

/// The workspace inventory is a read-only scan with optional atomic publication.
#[derive(Debug, Subcommand)]
enum CargoCommand {
    /// Inventory dependency declarations in a Cargo workspace.
    Inventory {
        /// Path for workspace manifest.
        #[arg(long, default_value = "./Cargo.toml")]
        workspace_manifest: PathBuf,
        /// Optional path for output path.
        #[arg(long)]
        output_path: Option<PathBuf>,
        /// Optional path for spill dir.
        #[arg(long)]
        spill_dir: Option<PathBuf>,
    },
    /// Query a persisted Cargo inventory with bounded pagination.
    Query {
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Section value used by this command.
        #[arg(long, value_enum, default_value = "all")]
        section: QuerySection,
        /// Optional crate name value.
        #[arg(long)]
        crate_name: Option<String>,
        /// Optional dependency value.
        #[arg(long)]
        dependency: Option<String>,
        /// Offset value used by this command.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Limit value used by this command.
        #[arg(long, default_value_t = 25)]
        limit: usize,
        /// Optional path for spill dir.
        #[arg(long)]
        spill_dir: Option<PathBuf>,
    },
}

/// Maps CLI query section names to the Cargo inventory projection.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum QuerySection {
    WorkspaceDeps,
    Crates,
    CrateDeps,
    All,
}

/// Runs the local command without constructing a provider or network client.
pub fn run<I, T>(arguments: I, clock: &dyn Clock) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli =
        match CargoCli::try_parse_from(crate::command::namespace_arguments(arguments, "cargo")) {
            Ok(cli) => cli,
            Err(error)
                if matches!(
                    error.kind(),
                    ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
                ) =>
            {
                return Ok(error.to_string());
            }
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid command arguments",
                    error,
                )
                .into());
            }
        };
    match cli.command {
        CargoCommand::Inventory {
            workspace_manifest,
            output_path,
            spill_dir,
        } => {
            let inventory =
                generate_inventory(&workspace_manifest, clock.now()).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Cannot inventory workspace",
                        error,
                    )
                })?;
            let bytes = serde_json::to_vec_pretty(&inventory)?;
            let Some(output_path) = output_path else {
                let spill_dir = match spill_dir {
                    Some(path) => absolute_destination_directory(&path)?,
                    None => std::env::temp_dir(),
                };
                return emit_bounded_json(
                    &serde_json::to_value(&inventory)?,
                    &spill_dir,
                    "cargo-inventory",
                    DEFAULT_OUTPUT_BUDGET_BYTES,
                );
            };
            let output_path = absolute_destination(&output_path)?;
            let output_text = output_path.to_str().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Output path must be UTF-8",
                )
            })?;
            let transaction = FileTransaction::open(&output_path, clock)?;
            reject_manifest_alias(&inventory, &output_path)?;
            transaction.write_bytes(&bytes)?;
            Ok(serde_json::json!({
                "outputPath": output_text,
                "memberCount": inventory.member_manifests.len(),
                "dependencyCount": inventory.dependencies.len(),
            })
            .to_string())
        }
        CargoCommand::Query {
            inventory_path,
            section,
            crate_name,
            dependency,
            offset,
            limit,
            spill_dir,
        } => {
            let inventory_path = absolute_existing_destination(&inventory_path)?;
            let inventory: Inventory = serde_json::from_slice(&fs::read(inventory_path)?)?;
            validate_inventory_schema(&inventory)?;
            let section = match section {
                QuerySection::WorkspaceDeps => InventoryQuerySection::WorkspaceDeps,
                QuerySection::Crates => InventoryQuerySection::Crates,
                QuerySection::CrateDeps => InventoryQuerySection::CrateDeps,
                QuerySection::All => InventoryQuerySection::All,
            };
            let result = query_inventory(
                &inventory,
                section,
                crate_name.as_deref(),
                dependency.as_deref(),
                offset,
                limit,
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )?;
            let spill_dir = match spill_dir {
                Some(path) => absolute_destination_directory(&path)?,
                None => std::env::temp_dir(),
            };
            emit_bounded_json(
                &result,
                &spill_dir,
                "cargo-query",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
    }
}

/// Rejects inventory records owned by another utility schema before use.
fn validate_inventory_schema(inventory: &Inventory) -> Result<(), AppError> {
    if inventory.schema_version != INVENTORY_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Unsupported Cargo inventory schema version {}; expected version {INVENTORY_SCHEMA_VERSION}. Generate a new inventory with this utility version.",
                inventory.schema_version
            ),
        ));
    }
    Ok(())
}

fn absolute_destination_directory(path: &Path) -> Result<PathBuf, AppError> {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    fs::create_dir_all(&path)?;
    Ok(fs::canonicalize(path)?)
}

/// Resolves the containing directory so the reported destination is absolute.
fn absolute_destination(path: &Path) -> Result<PathBuf, AppError> {
    let name = path.file_name().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Output path requires a file name",
        )
    })?;
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let parent = absolute.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Output path requires a parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    Ok(fs::canonicalize(parent)?.join(name))
}

/// Resolves an existing file's absolute path without creating a missing parent.
fn absolute_existing_destination(path: &Path) -> Result<PathBuf, AppError> {
    let name = path.file_name().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Input path requires a file name",
        )
    })?;
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let parent = absolute.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Input path requires a parent directory",
        )
    })?;
    require_existing_directory(parent)?;
    Ok(fs::canonicalize(parent)?.join(name))
}

/// Protects every scanned manifest, including symlink and hard-link aliases.
fn reject_manifest_alias(inventory: &Inventory, output: &Path) -> Result<(), AppError> {
    if !output.try_exists()? {
        return Ok(());
    }
    let root = Path::new(&inventory.workspace_root);
    for path in std::iter::once(&inventory.workspace_manifest.path)
        .chain(inventory.member_manifests.iter().map(|member| &member.path))
    {
        if same_file::is_same_file(output, root.join(path))? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Output path aliases a scanned manifest",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::validate_inventory_schema;
    use ss_ai_cargo::Inventory;

    #[test]
    fn rejects_unsupported_inventory_schema_version() {
        let inventory: Inventory = serde_json::from_value(json!({
            "schemaVersion": 2,
            "workspaceRoot": "root",
            "workspaceManifest": {
                "path": "Cargo.toml",
                "package": null,
                "isVirtualWorkspace": true
            },
            "memberManifests": [],
            "scannedAt": "2026-01-01T00:00:00Z",
            "dependencies": []
        }))
        .unwrap();

        let error = validate_inventory_schema(&inventory).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Unsupported Cargo inventory schema version 2; expected version 1")
        );
    }
}

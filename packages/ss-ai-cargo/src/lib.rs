//! Read-only Cargo manifest inventory for the dependency tidy workflow.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

mod discovery;
mod error;
mod inventory;
mod manifest;
mod query;

pub use error::InventoryError;
pub use inventory::{
    Dependency, INVENTORY_SCHEMA_VERSION, Inventory, MemberManifest, WorkspaceManifest,
    generate_inventory,
};
pub use query::{InventoryQuerySection, query_inventory};

#[cfg(any(test, feature = "fuzzing"))]
#[cfg_attr(docsrs, doc(cfg(feature = "fuzzing")))]
pub use manifest::parse_fuzz_manifest;

//! Deterministic source inventory with parser-backed Rust analysis.

mod heuristic;
mod imports;
mod inventory;
mod rust;

pub(crate) use inventory::{SOURCE_ROLES, digest, inventory, inventory_from_commits};

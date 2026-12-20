//! Regenerates all repository-owned JSON Schemas from native contracts.

use std::path::PathBuf;

use ohno::AppError;

fn main() -> Result<(), AppError> {
    let repository_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the ss-ai package lives two levels below the repository root")
        .to_path_buf();
    ss_ai::write_generated_schemas(&repository_root)
}

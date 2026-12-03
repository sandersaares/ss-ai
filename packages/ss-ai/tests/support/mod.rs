//! Shared test-only compilation helper for the standalone provider fixture.

use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use tempfile::TempDir;

/// Compiles `tests/support/provider.rs` once per test binary and returns its executable bytes.
///
/// Compilation runs inside an OS-managed temporary directory that is dropped immediately after
/// reading the binary, avoiding checkout mutations and leaked temporary directories.
fn provider_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let scratch = TempDir::new().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/provider.rs");
        let output_path = scratch.path().join(if cfg!(windows) {
            "provider.exe"
        } else {
            "provider"
        });
        let mut command = Command::new("rustc");
        command.args(["--edition", "2024"]);
        // Match CI's warning-denial policy when requested by the environment.
        if env::var_os("SS_AI_DENY_RUST_WARNINGS").is_some_and(|value| value == "1") {
            command.args(["-D", "warnings"]);
        }
        let output = command
            .arg(&source)
            .arg("-o")
            .arg(&output_path)
            .output()
            .expect("rustc must be available to compile the provider test fixture");
        assert!(
            output.status.success(),
            "Compiling provider fixture failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read(&output_path).unwrap()
    })
}

/// Writes the compiled provider executable to `destination` and marks it executable on Unix.
pub(crate) fn write_provider_executable(destination: &Path) {
    fs::write(destination, provider_bytes()).unwrap();
    #[cfg(unix)]
    fs::set_permissions(destination, fs::Permissions::from_mode(0o755)).unwrap();
}

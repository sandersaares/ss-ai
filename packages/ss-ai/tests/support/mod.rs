//! Shared test-only compilation helper for the standalone provider fixture.

use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_runtime::{Clock, LockMode, ResourceLock};
use tempfile::TempDir;

/// Waits for another nextest process to publish the shared provider fixture.
struct CacheClock;

impl Clock for CacheClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn wait(&self, duration: Duration) -> Result<(), AppError> {
        thread::sleep(duration);
        Ok(())
    }
}

/// Compiles `tests/support/provider.rs` once per test binary and returns its executable bytes.
///
/// A content-addressed sibling lock coordinates Cargo nextest's process-per-test execution. The
/// cache stays in the OS temporary directory and is atomically published by its first user, while
/// every later process reads the same immutable executable without invoking rustc.
fn provider_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/provider.rs");
        let source_bytes = fs::read(&source).unwrap();
        let compiler = Command::new("rustc")
            .arg("-vV")
            .output()
            .expect("rustc must be available to identify the provider fixture compiler");
        assert!(
            compiler.status.success(),
            "Identifying rustc failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&compiler.stdout),
            String::from_utf8_lossy(&compiler.stderr)
        );
        let deny_warnings =
            env::var_os("SS_AI_DENY_RUST_WARNINGS").is_some_and(|value| value == "1");
        let digest = format!(
            "{:x}",
            Sha256::new()
                .chain_update(&source_bytes)
                .chain_update(&compiler.stdout)
                .chain_update(&compiler.stderr)
                .chain_update([u8::from(deny_warnings)])
                .finalize()
        );
        let cache_directory = env::temp_dir().join(format!("ss-ai-provider-{digest}"));
        fs::create_dir_all(&cache_directory).unwrap();
        let output_path = cache_directory.join(if cfg!(windows) {
            "provider.exe"
        } else {
            "provider"
        });
        let _lock = ResourceLock::open(&output_path, LockMode::Exclusive, &CacheClock).unwrap();
        if output_path.is_file() {
            return fs::read(output_path).unwrap();
        }

        let scratch = TempDir::new_in(&cache_directory).unwrap();
        let staged_path = scratch.path().join(if cfg!(windows) {
            "provider.exe"
        } else {
            "provider"
        });
        let mut command = Command::new("rustc");
        command.args(["--edition", "2024"]);
        if deny_warnings {
            command.args(["-D", "warnings"]);
        }
        let output = command
            .arg(&source)
            .arg("-o")
            .arg(&staged_path)
            .output()
            .expect("rustc must be available to compile the provider test fixture");
        assert!(
            output.status.success(),
            "Compiling provider fixture failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        #[cfg(unix)]
        if let Ok(metadata) = fs::metadata(&staged_path) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&staged_path, permissions).unwrap();
        }
        fs::rename(staged_path, &output_path).unwrap();
        fs::read(output_path).unwrap()
    })
}

/// Writes the compiled provider executable to `destination` and marks it executable on Unix.
pub(crate) fn write_provider_executable(destination: &Path) {
    fs::write(destination, provider_bytes()).unwrap();
    #[cfg(unix)]
    fs::set_permissions(destination, fs::Permissions::from_mode(0o755)).unwrap();
}

//! Executable contract for reconstructing oversized single-line spill files.
#![allow(
    clippy::indexing_slicing,
    reason = "Known response fields define the paged spill contract"
)]

use std::fs;
use std::process::Command;

use serde_json::{Value, json};
use ss_ai_runtime::DEFAULT_OUTPUT_BUDGET_BYTES;
use tempfile::TempDir;

#[test]
fn read_spill_reconstructs_a_large_string_across_bounded_utf8_pages() {
    let directory = TempDir::new().unwrap();
    let spill = directory.path().join("single-line.json");
    let original = json!({
        "owner": {
            "source": "🦀quoted-\"-backslash-\\-".repeat(4096)
        }
    });
    let expected = serde_json::to_string(&original).unwrap();
    fs::write(&spill, expected.as_bytes()).unwrap();

    let mut reconstructed = Vec::new();
    let mut offset = 0;
    let mut next_command: Option<String> = None;
    loop {
        let output = if let Some(command) = next_command {
            if cfg!(windows) {
                Command::new("pwsh")
                    .args(["-NoProfile", "-NonInteractive", "-Command", &command])
                    .output()
                    .unwrap()
            } else {
                Command::new("sh").args(["-c", &command]).output().unwrap()
            }
        } else {
            Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args(["read-spill", "--path"])
                .arg(&spill)
                .args(["--offset", &offset.to_string()])
                .output()
                .unwrap()
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.len().saturating_sub(1) <= DEFAULT_OUTPUT_BUDGET_BYTES);
        let page: Value = serde_json::from_slice(&output.stdout).unwrap();
        let content = page["content"].as_str().unwrap();
        reconstructed.extend_from_slice(content.as_bytes());
        offset = page["nextOffset"].as_u64().unwrap();
        assert_eq!(
            page["offset"].as_u64().unwrap() + u64::try_from(content.len()).unwrap(),
            offset
        );
        if page["complete"].as_bool().unwrap() {
            break;
        }
        next_command = page["nextCommand"].as_str().map(str::to_owned);
        assert!(
            next_command
                .as_deref()
                .is_some_and(|command| command.contains(spill.to_str().unwrap()))
        );
    }

    assert_eq!(reconstructed, expected.as_bytes());
    assert_eq!(
        serde_json::from_slice::<Value>(&reconstructed).unwrap(),
        original
    );
}

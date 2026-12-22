//! Integration coverage for bounded command-output delivery.
#![allow(
    clippy::indexing_slicing,
    reason = "Known metadata fields define the spill-record contract"
)]

use std::iter::repeat_with;

use serde_json::json;
use sha2::{Digest, Sha256};
use ss_ai_runtime::{DEFAULT_OUTPUT_BUDGET_BYTES, emit_bounded_json, read_spill};
use tempfile::tempdir;

#[test]
fn inline_output_is_exact_compact_json() {
    let value = json!({"text": "こんにちは", "items": [1, 2]});
    let expected = serde_json::to_string(&value).unwrap();
    let directory = tempdir().unwrap();
    let newline_bytes = if cfg!(windows) { 2 } else { 1 };

    let output = emit_bounded_json(
        &value,
        directory.path(),
        "inline-test",
        expected.len().saturating_add(newline_bytes),
    )
    .unwrap();

    assert_eq!(output, expected);
}

#[test]
fn budget_too_small_for_a_spill_descriptor_fails_boundedly() {
    let value = json!({"text": "boundary"});
    let compact = serde_json::to_string(&value).unwrap();
    let directory = tempdir().unwrap();
    let newline_bytes = if cfg!(windows) { 2 } else { 1 };

    let result = emit_bounded_json(
        &value,
        directory.path(),
        "newline-boundary",
        compact
            .len()
            .saturating_add(newline_bytes)
            .saturating_sub(1),
    )
    .unwrap_err();
    assert!(result.to_string().contains("exceeds the output budget"));
}

#[test]
fn oversized_output_uses_pretty_atomic_spill() {
    let value = json!({"text": "line ' \" $var \\\\ \n C:\\a\\b 🦀".repeat(2048)});
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    let directory = tempdir().unwrap();
    let digest = format!("{:x}", Sha256::digest(pretty.as_bytes()));

    let output = emit_bounded_json(
        &value,
        directory.path(),
        "oversized-test",
        DEFAULT_OUTPUT_BUDGET_BYTES,
    )
    .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
    let spill = std::path::Path::new(output["path"].as_str().unwrap());
    let bytes = std::fs::read(spill).unwrap();

    assert_eq!(output["sha256"], digest);
    assert_eq!(output["totalBytes"], bytes.len());
    assert_eq!(output["totalLines"], pretty.lines().count());
    assert_eq!(
        output["maxLineBytes"],
        pretty.lines().map(str::len).max().unwrap()
    );
    let read_command = output["readCommand"].as_str().unwrap();
    assert!(read_command.contains(spill.to_str().unwrap()));
    assert!(!read_command.contains("<path>"));
    assert_eq!(bytes, pretty.as_bytes());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        value
    );
}

#[test]
fn spill_envelope_preserves_claim_batch_identity() {
    let value = json!({
        "claimBatchId": "batch-0042",
        "receiptSha256": "0".repeat(64),
        "items": vec!["x".repeat(512); 100]
    });
    let directory = tempdir().unwrap();

    let envelope: serde_json::Value = serde_json::from_str(
        &emit_bounded_json(
            &value,
            directory.path(),
            "prepare-review-workers",
            DEFAULT_OUTPUT_BUDGET_BYTES,
        )
        .unwrap(),
    )
    .unwrap();

    assert_eq!(envelope["claimBatchId"], "batch-0042");
    assert_eq!(envelope["receiptSha256"], "0".repeat(64));
    assert!(
        envelope["path"]
            .as_str()
            .unwrap()
            .contains("prepare-review-workers-batch-0042-")
    );
}

#[test]
fn default_budget_is_sixteen_kibibytes() {
    assert_eq!(DEFAULT_OUTPUT_BUDGET_BYTES, 16 * 1024);
}

#[test]
fn suggested_chunk_lines_respect_the_output_budget_for_long_lines() {
    let value = json!(
        repeat_with(|| "x".repeat(2048))
            .take(64)
            .collect::<Vec<_>>()
    );
    let directory = tempdir().unwrap();

    let output = emit_bounded_json(
        &value,
        directory.path(),
        "long-lines",
        DEFAULT_OUTPUT_BUDGET_BYTES,
    )
    .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
    let suggested_chunk_lines = output["suggestedChunkLines"].as_u64().unwrap();
    let max_line_bytes = output["maxLineBytes"].as_u64().unwrap();

    assert!(suggested_chunk_lines < 20);
    assert!(suggested_chunk_lines * max_line_bytes <= DEFAULT_OUTPUT_BUDGET_BYTES as u64);
}

#[test]
fn read_spill_rejects_truncated_utf8_at_eof() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("truncated.json");
    std::fs::write(&path, b"hello\xF0\x9F").unwrap();

    let result = read_spill(&path, 0, ss_ai_runtime::MIN_SPILL_READ_BYTES);

    _ = result.unwrap_err();
}

#[test]
fn read_spill_incomplete_pages_expose_progressing_commands() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("paged.json");
    std::fs::write(&path, "🦀".repeat(4096)).unwrap();

    let page: serde_json::Value =
        serde_json::from_str(&read_spill(&path, 0, ss_ai_runtime::MIN_SPILL_READ_BYTES).unwrap())
            .unwrap();
    assert_eq!(page["complete"], false);
    assert!(!page["content"].as_str().unwrap().is_empty());
    assert!(page["nextOffset"].as_u64().unwrap() > page["offset"].as_u64().unwrap());
    let command = page["nextCommand"].as_str().unwrap();
    assert!(command.contains(path.to_str().unwrap()));
    assert!(command.contains("--max-bytes 1024"));
}

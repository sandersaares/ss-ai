//! Bounded JSON delivery for command output.

use std::path::Path;

use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{FileTransaction, SystemClock, fail};

/// Safely below Copilot's 20 KiB tool output truncation cap with ~4 KiB headroom.
pub const DEFAULT_OUTPUT_BUDGET_BYTES: usize = 16 * 1024;

/// Returns compact JSON inline or atomically publishes a pretty spill file.
///
/// # Errors
///
/// Returns an error when serialization or spill-file publication fails.
pub fn emit_bounded_json(
    value: &Value,
    spill_dir: &Path,
    file_prefix: &str,
    budget_bytes: usize,
) -> Result<String, AppError> {
    let compact = serde_json::to_string(value)?;
    if compact.len().saturating_add(1) <= budget_bytes {
        return Ok(compact);
    }

    let pretty = serde_json::to_string_pretty(value)?;
    let digest = format!("{:x}", Sha256::digest(pretty.as_bytes()));
    let digest_prefix = digest
        .get(..16)
        .ok_or_else(|| fail("invalidState", "SHA-256 digest lacks a file-name prefix"))?;
    let path = spill_dir.join(format!("{file_prefix}-{digest_prefix}.json"));
    let clock = SystemClock::default();
    let transaction = FileTransaction::open(&path, &clock)?;
    transaction.write_bytes(pretty.as_bytes())?;

    let total_lines = pretty.lines().count();
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Saturating allocation-length arithmetic cannot overflow"
    )]
    let average_line_bytes = pretty.len().saturating_div(total_lines.max(1));
    #[expect(
        clippy::arithmetic_side_effects,
        clippy::integer_division,
        reason = "The chunk target intentionally scales a bounded line count by average bytes"
    )]
    let suggested_chunk_lines = if average_line_bytes > 80 {
        (200_usize.saturating_mul(80) / average_line_bytes).clamp(20, 200)
    } else {
        200
    };
    let path = path
        .to_str()
        .ok_or_else(|| fail("invalidInput", "Spill path must be UTF-8"))?;
    Ok(json!({
        "delivery": "file",
        "path": path,
        "sha256": digest,
        "totalBytes": pretty.len(),
        "totalLines": total_lines,
        "suggestedChunkLines": suggested_chunk_lines,
        "instructions": "Output exceeded the inline budget. Read the file in bounded chunks using view with view_range or grep."
    })
    .to_string())
}

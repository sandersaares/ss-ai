//! Bounded JSON delivery for command output.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{FileTransaction, SystemClock, caused_by, fail};

/// Safely below Copilot's 20 KiB tool output truncation cap with ~4 KiB headroom.
pub const DEFAULT_OUTPUT_BUDGET_BYTES: usize = 16 * 1024;
/// Default source bytes requested for one spill read.
pub const DEFAULT_SPILL_READ_BYTES: usize = 12 * 1024;
/// Smallest source chunk accepted by the spill reader.
pub const MIN_SPILL_READ_BYTES: usize = 1024;
/// Largest source chunk accepted by the spill reader.
pub const MAX_SPILL_READ_BYTES: usize = 16 * 1024;

/// Native command output uses the platform newline after serialized JSON.
const OUTPUT_NEWLINE_BYTES: usize = if cfg!(windows) {
    "\r\n".len()
} else {
    "\n".len()
};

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
    if compact.len().saturating_add(OUTPUT_NEWLINE_BYTES) <= budget_bytes {
        return Ok(compact);
    }

    let pretty = serde_json::to_string_pretty(value)?;
    let digest = format!("{:x}", Sha256::digest(pretty.as_bytes()));
    let digest_prefix = digest.get(..16).ok_or_else(|| {
        fail(
            crate::ErrorKind::InvalidState,
            "SHA-256 digest lacks a file-name prefix",
        )
    })?;
    let batch_component = value
        .get("claimBatchId")
        .and_then(Value::as_str)
        .filter(|batch| {
            !batch.is_empty()
                && batch
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .map(|batch| format!("{batch}-"))
        .unwrap_or_default();
    let path = spill_dir.join(format!(
        "{file_prefix}-{batch_component}{digest_prefix}.json"
    ));
    let clock = SystemClock::default();
    let transaction = FileTransaction::open(&path, &clock)?;
    transaction.write_bytes(pretty.as_bytes())?;

    let total_lines = pretty.lines().count();
    let max_line_bytes = pretty.lines().map(str::len).max().unwrap_or_default();
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Saturating allocation-length arithmetic cannot overflow"
    )]
    let effective_line_bytes = pretty
        .len()
        .saturating_div(total_lines.max(1))
        .max(max_line_bytes)
        .max(1);
    #[expect(
        clippy::arithmetic_side_effects,
        clippy::integer_division,
        reason = "The byte budget and nonzero effective line size bound this integer division"
    )]
    let suggested_chunk_lines = (budget_bytes / effective_line_bytes).clamp(1, 200);
    let path = path
        .to_str()
        .ok_or_else(|| fail(crate::ErrorKind::InvalidInput, "Spill path must be UTF-8"))?;
    let read_command = format!(
        "{} read-spill --path {} --offset 0",
        native_executable_command(),
        native_quote(path)
    );
    let mut envelope = json!({
        "delivery": "file",
        "path": path,
        "sha256": digest,
        "totalBytes": pretty.len(),
        "totalLines": total_lines,
        "maxLineBytes": max_line_bytes,
        "suggestedChunkLines": suggested_chunk_lines,
        "readCommand": read_command,
        "instructions": "Output exceeded the inline budget. Use readCommand for a bounded page, or view with view_range when lines are short."
    });
    if let Some(claim_batch_id) = value.get("claimBatchId").filter(|value| !value.is_null()) {
        envelope
            .as_object_mut()
            .ok_or_else(|| {
                fail(
                    crate::ErrorKind::InvalidState,
                    "Spill envelope is not an object",
                )
            })?
            .insert("claimBatchId".to_owned(), claim_batch_id.clone());
    }
    if let Some(receipt_sha256) = value.get("receiptSha256").filter(|value| !value.is_null()) {
        envelope
            .as_object_mut()
            .ok_or_else(|| {
                fail(
                    crate::ErrorKind::InvalidState,
                    "Spill envelope is not an object",
                )
            })?
            .insert("receiptSha256".to_owned(), receipt_sha256.clone());
    }
    let envelope = envelope.to_string();
    if envelope.len().saturating_add(OUTPUT_NEWLINE_BYTES) > budget_bytes {
        return Err(fail(
            crate::ErrorKind::InvalidState,
            "Spill descriptor exceeds the output budget",
        ));
    }
    Ok(envelope)
}

/// Reads one UTF-8-safe source chunk from a spilled file.
///
/// The source range does not split scalar values, and the serialized page stays
/// within the same output budget as other native commands.
///
/// # Errors
///
/// Returns an error for an invalid range, invalid UTF-8, or inaccessible file.
pub fn read_spill(path: &Path, offset: u64, max_bytes: usize) -> Result<String, AppError> {
    if !(MIN_SPILL_READ_BYTES..=MAX_SPILL_READ_BYTES).contains(&max_bytes) {
        return Err(fail(
            crate::ErrorKind::InvalidInput,
            format!("max-bytes must be between {MIN_SPILL_READ_BYTES} and {MAX_SPILL_READ_BYTES}"),
        ));
    }
    let path_text = path
        .to_str()
        .ok_or_else(|| fail(crate::ErrorKind::InvalidInput, "Spill path must be UTF-8"))?;
    let mut file = File::open(path)?;
    let total_bytes = file.metadata()?.len();
    if offset > total_bytes {
        return Err(fail(
            crate::ErrorKind::InvalidInput,
            "Spill offset exceeds the file length",
        ));
    }
    file.seek(SeekFrom::Start(offset))?;
    let remaining = usize::try_from(total_bytes.saturating_sub(offset)).map_err(|error| {
        caused_by(
            crate::ErrorKind::InvalidInput,
            "Spill file is too large to address",
            error,
        )
    })?;
    let mut source = vec![0; remaining.min(max_bytes)];
    file.read_exact(&mut source)?;
    let content_length = match std::str::from_utf8(&source) {
        Ok(_) => source.len(),
        Err(error) if error.error_len().is_none() => {
            let source_bytes = u64::try_from(source.len()).map_err(|error| {
                caused_by(
                    crate::ErrorKind::InvalidInput,
                    "Spill read is too large to address",
                    error,
                )
            })?;
            if offset.saturating_add(source_bytes) >= total_bytes {
                return Err(fail(
                    crate::ErrorKind::InvalidInput,
                    "Spill offset or file is not valid UTF-8",
                ));
            }
            error.valid_up_to()
        }
        Err(_) => {
            return Err(fail(
                crate::ErrorKind::InvalidInput,
                "Spill offset or file is not valid UTF-8",
            ));
        }
    };
    let source = std::str::from_utf8(source.get(..content_length).ok_or_else(|| {
        fail(
            crate::ErrorKind::InvalidState,
            "UTF-8 prefix exceeds the read buffer",
        )
    })?)
    .map_err(|error| {
        caused_by(
            crate::ErrorKind::InvalidState,
            "A valid UTF-8 spill prefix became invalid",
            error,
        )
    })?;
    let boundaries = source
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(source.len()))
        .collect::<Vec<_>>();
    let serialize = |boundary: usize| -> Result<String, AppError> {
        let end = boundaries.get(boundary).copied().ok_or_else(|| {
            fail(
                crate::ErrorKind::InvalidState,
                "UTF-8 boundary index is unavailable",
            )
        })?;
        let content = source.get(..end).ok_or_else(|| {
            fail(
                crate::ErrorKind::InvalidState,
                "UTF-8 boundary exceeds the read chunk",
            )
        })?;
        let content_bytes = u64::try_from(content.len()).map_err(|error| {
            caused_by(
                crate::ErrorKind::InvalidState,
                "Read chunk byte length is too large",
                error,
            )
        })?;
        let next_offset = offset.saturating_add(content_bytes);
        let complete = next_offset == total_bytes;
        let mut page = json!({
            "path": path_text,
            "offset": offset,
            "nextOffset": next_offset,
            "totalBytes": total_bytes,
            "complete": complete,
            "content": content
        });
        if !complete {
            page.as_object_mut()
                .ok_or_else(|| {
                    fail(
                        crate::ErrorKind::InvalidState,
                        "Spill page is not an object",
                    )
                })?
                .insert(
                    "nextCommand".to_owned(),
                    json!(format!(
                        "{} read-spill --path {} --offset {next_offset} --max-bytes {max_bytes}",
                        native_executable_command(),
                        native_quote(path_text)
                    )),
                );
        }
        Ok(page.to_string())
    };
    let mut low = 0;
    let mut high = boundaries.len().saturating_sub(1);
    let mut page = serialize(low)?;
    while low < high {
        let middle = low.saturating_add(high.saturating_sub(low).div_ceil(2));
        let candidate = serialize(middle)?;
        if candidate.len().saturating_add(OUTPUT_NEWLINE_BYTES) <= DEFAULT_OUTPUT_BUDGET_BYTES {
            low = middle;
            page = candidate;
        } else {
            high = middle.saturating_sub(1);
        }
    }
    let emitted: Value = serde_json::from_str(&page)?;
    if offset < total_bytes
        && !emitted
            .get("complete")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        && emitted
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty()
    {
        return Err(fail(
            crate::ErrorKind::InvalidState,
            "Spill page cannot make forward progress within the output budget",
        ));
    }
    if page.len().saturating_add(OUTPUT_NEWLINE_BYTES) > DEFAULT_OUTPUT_BUDGET_BYTES {
        return Err(fail(
            crate::ErrorKind::InvalidState,
            "Spill page metadata exceeds the output budget",
        ));
    }
    Ok(page)
}

/// Resolves the native executable identity used in continuation commands.
fn native_executable() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ss-ai"))
}

/// Formats a native executable for the host shell.
fn native_executable_command() -> String {
    let executable = native_executable();
    let executable = executable.to_string_lossy();
    if cfg!(windows) {
        format!("& {}", native_quote(&executable))
    } else {
        native_quote(&executable)
    }
}

/// Quotes one literal without allowing host-shell expansion.
fn native_quote(value: &str) -> String {
    if cfg!(windows) {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

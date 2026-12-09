use std::collections::BTreeMap;
use std::sync::LazyLock;

use ohno::AppError;
use regex::Regex;
use serde::{Deserialize, Serialize};

use ss_ai_runtime::fail;

/// Exact patch reconstruction errors stay distinct from command-level diagnostics.
#[ohno::error]
pub struct ExactPatchError;

macro_rules! patch_error {
    ($name:ident, $message:literal) => {
        #[ohno::error]
        #[display($message)]
        struct $name;

        impl From<$name> for ExactPatchError {
            fn from(error: $name) -> Self {
                Self::caused_by(error)
            }
        }
    };
}

patch_error!(PatchBoundary, "Invalid patch boundary");
patch_error!(BlobHeader, "Unexpected isolated blob diff header");
patch_error!(UnterminatedHeader, "Unterminated patch header");
patch_error!(MalformedHunk, "Invalid exact patch hunk");
patch_error!(InvalidRange, "Invalid exact patch range");
patch_error!(OmittedGap, "Patch omits or reorders changed source");
patch_error!(TruncatedPatch, "Truncated exact patch");
patch_error!(MissingIndicator, "Missing patch line indicator");
patch_error!(UnterminatedBody, "Unterminated patch body");
patch_error!(InvalidMarker, "Invalid newline marker");
patch_error!(InvalidBody, "Invalid exact patch body");
patch_error!(UnchangedHunk, "Patch hunk contains no edit");
patch_error!(OmittedTail, "Patch omits changed source tail");
patch_error!(MismatchedLine, "Patch text differs from captured source");
patch_error!(LineOffsetOverflow, "Patch line offset overflow");

/// Changed path and commentable ranges in an exact unified comparison.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", try_from = "RawFileDiff")]
pub struct FileDiff {
    path: String,
    previous_path: Option<String>,
    status: Status,
    hunks: Vec<Hunk>,
    #[serde(skip)]
    old_changed_lines: Vec<u32>,
    #[serde(skip)]
    new_changed_lines: Vec<u32>,
}

impl FileDiff {
    /// Checks the invariants shared by parsed and deserialized file diffs.
    ///
    /// # Errors
    ///
    /// Rejects missing paths and invalid hunk ranges.
    pub fn validate(&self) -> Result<(), AppError> {
        self.check()
            .map_err(|message| fail(ss_ai_runtime::ErrorKind::InvalidInput, message))
    }

    /// Keeps structured input and parser construction under the same rules.
    fn check(&self) -> Result<(), &'static str> {
        if self.path.is_empty() {
            return Err("Diff file has no path");
        }
        for hunk in &self.hunks {
            hunk.check()?;
        }
        Ok(())
    }

    /// Returns the path used by review services for this change.
    #[inline]
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the path on the original side when the file was renamed.
    #[inline]
    #[must_use]
    pub fn previous_path(&self) -> Option<&str> {
        self.previous_path.as_deref()
    }

    /// Returns exact edited lines from a parsed patch on the original side.
    ///
    /// Deserialized saved review-anchor records intentionally omit this
    /// body-derived detail and return an empty slice.
    #[inline]
    #[must_use]
    pub fn old_changed_lines(&self) -> &[u32] {
        &self.old_changed_lines
    }

    /// Returns exact edited lines from a parsed patch on the current side.
    ///
    /// Deserialized saved review-anchor records intentionally omit this
    /// body-derived detail and return an empty slice.
    #[inline]
    #[must_use]
    pub fn new_changed_lines(&self) -> &[u32] {
        &self.new_changed_lines
    }

    /// Checks whether one hunk covers the complete range on the selected side.
    #[must_use]
    pub fn contains_range(&self, start: u32, end: u32, left: bool) -> bool {
        if start == 0 || end < start {
            return false;
        }
        self.hunks.iter().any(|hunk| {
            let (first, count) = if left {
                (hunk.old_start, hunk.old_count)
            } else {
                (hunk.new_start, hunk.new_count)
            };
            count > 0
                && start >= first
                && end.checked_sub(first).is_some_and(|offset| offset < count)
        })
    }
}

/// Receives the existing serialized shape before checking file invariants.
#[derive(Deserialize)]
#[serde(rename = "FileDiff", rename_all = "camelCase", deny_unknown_fields)]
struct RawFileDiff {
    path: String,
    previous_path: Option<String>,
    status: Status,
    hunks: Vec<Hunk>,
}

impl TryFrom<RawFileDiff> for FileDiff {
    type Error = &'static str;

    fn try_from(raw: RawFileDiff) -> Result<Self, Self::Error> {
        let file = Self {
            path: raw.path,
            previous_path: raw.previous_path,
            status: raw.status,
            hunks: raw.hunks,
            old_changed_lines: Vec::new(),
            new_changed_lines: Vec::new(),
        };
        file.check()?;
        Ok(file)
    }
}

/// Side-specific ranges, including the context displayed by review services.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(clippy::exhaustive_structs, reason = "Internal exact range record")]
pub struct Hunk {
    /// Original-side line start.
    pub old_start: u32,
    /// Original-side line count.
    pub old_count: u32,
    /// Current-side line start.
    pub new_start: u32,
    /// Current-side line count.
    pub new_count: u32,
}

impl Hunk {
    /// Allows empty sides while ensuring nonempty ranges have representable endpoints.
    fn check(&self) -> Result<(), &'static str> {
        for (start, count) in [
            (self.old_start, self.old_count),
            (self.new_start, self.new_count),
        ] {
            if count > 0 && (start == 0 || start.checked_add(count.saturating_sub(1)).is_none()) {
                return Err("Invalid Git diff line range");
            }
        }
        Ok(())
    }
}

/// File operation labels consumed by the existing review anchor model.
#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// Accumulates a file until authoritative path headers have been read.
struct PendingFile {
    path: Option<String>,
    previous_path: Option<String>,
    fallback_path: Option<String>,
    status: Status,
    hunks: Vec<Hunk>,
    old_changed_lines: Vec<u32>,
    new_changed_lines: Vec<u32>,
}

impl PendingFile {
    fn finish(self) -> Result<FileDiff, AppError> {
        let path = self
            .path
            .or(self.fallback_path)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Diff has no unambiguous file path",
                )
            })?;
        Ok(FileDiff {
            path,
            previous_path: (self.status == Status::Renamed)
                .then_some(self.previous_path)
                .flatten(),
            status: self.status,
            hunks: self.hunks,
            old_changed_lines: self.old_changed_lines,
            new_changed_lines: self.new_changed_lines,
        })
    }
}

/// Decodes Git's C-quoted UTF-8 bytes, not individual octal characters.
pub(crate) fn decode_path(value: &str) -> Result<String, AppError> {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Ok(value.to_owned());
    };
    let mut source = inner.bytes().peekable();
    let mut bytes = Vec::new();
    while let Some(byte) = source.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let escaped = source.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unterminated Git path escape",
            )
        })?;
        let byte = match escaped {
            b'a' => b'\x07',
            b'b' => b'\x08',
            b'f' => b'\x0c',
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => b'\x0b',
            b'"' => b'"',
            b'\\' => b'\\',
            b'0'..=b'7' => {
                let mut value = u16::from(escaped.saturating_sub(b'0'));
                // Git C quoting encodes a byte in at most three octal digits.
                for _ in 0..2 {
                    let Some(next @ b'0'..=b'7') = source.peek().copied() else {
                        break;
                    };
                    source.next();
                    value = value
                        .saturating_mul(8)
                        .saturating_add(u16::from(next.saturating_sub(b'0')));
                }
                u8::try_from(value)?
            }
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Unsupported Git path escape",
                ));
            }
        };
        bytes.push(byte);
    }
    Ok(String::from_utf8(bytes)?)
}

/// Normalizes service-facing paths without treating backslashes as separators.
pub fn normalize_path(value: &str, side_prefix: bool) -> Result<String, AppError> {
    let path = decode_path(value)?;
    let path = if side_prefix {
        path.strip_prefix("a/")
            .or_else(|| path.strip_prefix("b/"))
            .unwrap_or(&path)
    } else {
        &path
    };
    Ok(path
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned())
}

/// Resolves mode-only and binary headers without splitting spaces inside names.
fn header_path(header: &str) -> Result<Option<String>, AppError> {
    if header.starts_with('"') {
        let mut escaped = false;
        for (index, character) in header.char_indices().skip(1) {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                let rest = header
                    .get(index.saturating_add(1)..)
                    .and_then(|rest| rest.strip_prefix(' '))
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Missing Git header path separator",
                        )
                    })?;
                return normalize_path(rest, true).map(Some);
            }
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unterminated Git header path",
        ));
    }
    for (index, _) in header.match_indices(" b/") {
        let old = header.get(..index).unwrap_or_default().strip_prefix("a/");
        let new = header.get(index.saturating_add(3)..);
        if old.is_some() && old == new {
            return Ok(new.map(str::to_owned));
        }
    }
    // Nonmatching names require authoritative content or rename headers.
    Ok(None)
}

/// Parses complete unified hunks; incomplete evidence is never a partial success.
pub fn parse(text: &str) -> Result<Vec<FileDiff>, AppError> {
    let mut files = Vec::new();
    let mut current: Option<PendingFile> = None;
    let mut remaining = (0_u32, 0_u32);
    let mut cursors = (0_u64, 0_u64);
    for line in text.lines() {
        if remaining != (0, 0) {
            let Some(file) = &mut current else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Patch body has no file header",
                ));
            };
            let next_remaining = consume_line(line, remaining)?;
            match line.as_bytes().first().copied() {
                Some(b' ') => {
                    cursors.0 = cursors.0.checked_add(1).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Patch line offset overflow",
                        )
                    })?;
                    cursors.1 = cursors.1.checked_add(1).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Patch line offset overflow",
                        )
                    })?;
                }
                Some(b'-') => {
                    file.old_changed_lines.push(u32::try_from(cursors.0)?);
                    cursors.0 = cursors.0.checked_add(1).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Patch line offset overflow",
                        )
                    })?;
                }
                Some(b'+') => {
                    file.new_changed_lines.push(u32::try_from(cursors.1)?);
                    cursors.1 = cursors.1.checked_add(1).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Patch line offset overflow",
                        )
                    })?;
                }
                Some(b'\\') if line == "\\ No newline at end of file" => {}
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Missing patch line indicator",
                    ));
                }
            }
            remaining = next_remaining;
            continue;
        }
        if let Some(header) = line.strip_prefix("diff --git ") {
            if let Some(file) = current.take() {
                files.push(file.finish()?);
            }
            current = Some(PendingFile {
                path: None,
                previous_path: None,
                fallback_path: header_path(header)?,
                status: Status::Modified,
                hunks: Vec::new(),
                old_changed_lines: Vec::new(),
                new_changed_lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = &mut current else {
            if !line.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Expected a Git diff header",
                ));
            }
            continue;
        };
        if line.starts_with("new file mode ") {
            file.status = Status::Added;
        } else if line.starts_with("deleted file mode ") {
            file.status = Status::Deleted;
        } else if let Some(path) = line.strip_prefix("rename from ") {
            file.status = Status::Renamed;
            file.previous_path = Some(normalize_path(path, false)?);
        } else if let Some(path) = line.strip_prefix("rename to ") {
            file.status = Status::Renamed;
            file.path = Some(normalize_path(path, false)?);
        } else if let Some(path) = line.strip_prefix("--- ") {
            let path = path.strip_suffix('\t').unwrap_or(path);
            if path == "/dev/null" {
                file.status = Status::Added;
            } else if file.previous_path.is_none() {
                file.previous_path = Some(normalize_path(path, true)?);
            }
        } else if let Some(path) = line.strip_prefix("+++ ") {
            let path = path.strip_suffix('\t').unwrap_or(path);
            if path == "/dev/null" {
                file.status = Status::Deleted;
                file.path.clone_from(&file.previous_path);
            } else if file.status != Status::Renamed || file.path.is_none() {
                file.path = Some(normalize_path(path, true)?);
            }
        } else if line.starts_with("@@") {
            let hunk = parse_hunk(line)?;
            remaining = (hunk.old_count, hunk.new_count);
            cursors = (u64::from(hunk.old_start), u64::from(hunk.new_start));
            file.hunks.push(hunk);
        }
    }
    if remaining != (0, 0) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Truncated Git diff hunk",
        ));
    }
    if let Some(file) = current {
        files.push(file.finish()?);
    }
    Ok(files)
}

/// Hunk counts distinguish header-looking source lines from actual diff headers.
fn consume_line(line: &str, (old, new): (u32, u32)) -> Result<(u32, u32), AppError> {
    let reduced = match line.as_bytes().first().copied() {
        Some(b' ') | None => old.checked_sub(1).zip(new.checked_sub(1)),
        Some(b'-') => old.checked_sub(1).map(|old| (old, new)),
        Some(b'+') => new.checked_sub(1).map(|new| (old, new)),
        Some(b'\\') if line == "\\ No newline at end of file" => Some((old, new)),
        _ => None,
    };
    reduced.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git diff body disagrees with hunk counts",
        )
    })
}

/// Parses numeric ranges without allowing malformed or overflowing line numbers.
fn parse_hunk(line: &str) -> Result<Hunk, AppError> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^@@ -([0-9]+)(?:,([0-9]+))? \+([0-9]+)(?:,([0-9]+))? @@")
            .expect("The fixed unified-diff header pattern is valid")
    });
    let captures = HEADER.captures(line).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid Git diff hunk header",
        )
    })?;
    let number = |index, default| -> Result<u32, AppError> {
        captures
            .get(index)
            .map_or(Ok(default), |value| Ok(value.as_str().parse()?))
    };
    let hunk = Hunk {
        old_start: number(1, 0)?,
        old_count: number(2, 1)?,
        new_start: number(3, 0)?,
        new_count: number(4, 1)?,
    };
    hunk.check()
        .map_err(|message| fail(ss_ai_runtime::ErrorKind::InvalidInput, message))?;
    Ok(hunk)
}

/// Retains exact hunk bytes from an isolated blob comparison, without synthetic paths.
pub fn blob_patch(diff: &str) -> Result<&str, ExactPatchError> {
    let mut offset = 0_usize;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("@@ ") {
            return diff
                .get(offset..)
                .ok_or_else(|| PatchBoundary::new().into());
        }
        if !line.ends_with('\n')
            || !["diff --git ", "index ", "--- ", "+++ "]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        {
            return Err(BlobHeader::new().into());
        }
        offset = offset.saturating_add(line.len());
    }
    Ok("")
}

/// Maps `(old_path, new_path)` to exact unified-diff hunk slices within a repository diff.
pub type PatchMap<'a> = BTreeMap<(Option<String>, Option<String>), &'a str>;

/// Splits one repository-wide `git diff` into exact per-file hunk slices keyed by `(old_path, new_path)`.
///
/// Preserves exact CRLF bytes and `\ No newline at end of file` markers by slicing the
/// original buffer rather than reassembling lines.
///
/// # Errors
///
/// Rejects malformed path headers, malformed hunk headers, or truncated hunk bodies.
pub fn split_patches(diff: &str) -> Result<PatchMap<'_>, AppError> {
    struct PendingPatch {
        old_path: Option<String>,
        new_path: Option<String>,
        fallback_path: Option<String>,
        is_rename: bool,
        hunks_start: Option<usize>,
        hunks_end: usize,
    }

    fn finish<'a>(
        diff: &'a str,
        pending: PendingPatch,
        out: &mut PatchMap<'a>,
    ) -> Result<(), AppError> {
        let old_path = pending.old_path.or_else(|| {
            if pending.new_path.is_none() {
                pending.fallback_path.clone()
            } else {
                None
            }
        });
        let new_path = pending.new_path.or_else(|| {
            if old_path.is_some() && !pending.is_rename && pending.hunks_start.is_none() {
                pending.fallback_path
            } else {
                None
            }
        });
        let patch = match pending.hunks_start {
            Some(start) => diff.get(start..pending.hunks_end).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid patch slice boundary",
                )
            })?,
            None => "",
        };
        if old_path.is_some() || new_path.is_some() {
            out.insert((old_path, new_path), patch);
        }
        Ok(())
    }

    let mut patches = BTreeMap::new();
    let mut current: Option<PendingPatch> = None;
    let mut remaining = (0_u32, 0_u32);
    let mut offset = 0_usize;

    for line in diff.split_inclusive('\n') {
        let next_offset = offset.saturating_add(line.len());
        let line_no_lf = line.strip_suffix('\n').unwrap_or(line);

        if remaining != (0, 0) {
            let Some(pending) = &mut current else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Patch body has no file header",
                ));
            };
            remaining = consume_line(line_no_lf, remaining)?;
            pending.hunks_end = next_offset;
            offset = next_offset;
            continue;
        }

        // A missing-newline marker can appear immediately after the final counted line of a hunk.
        if line_no_lf == "\\ No newline at end of file"
            && let Some(pending) = &mut current
            && pending.hunks_start.is_some()
        {
            pending.hunks_end = next_offset;
            offset = next_offset;
            continue;
        }

        if let Some(header) = line_no_lf.strip_prefix("diff --git ") {
            if let Some(pending) = current.take() {
                finish(diff, pending, &mut patches)?;
            }
            current = Some(PendingPatch {
                old_path: None,
                new_path: None,
                fallback_path: header_path(header)?,
                is_rename: false,
                hunks_start: None,
                hunks_end: next_offset,
            });
            offset = next_offset;
            continue;
        }

        if let Some(pending) = &mut current {
            if line_no_lf.starts_with("@@ ") {
                let hunk = parse_hunk(line_no_lf)?;
                remaining = (hunk.old_count, hunk.new_count);
                if pending.hunks_start.is_none() {
                    pending.hunks_start = Some(offset);
                }
                pending.hunks_end = next_offset;
            } else if pending.hunks_start.is_none() {
                if let Some(path) = line_no_lf.strip_prefix("rename from ") {
                    pending.is_rename = true;
                    pending.old_path = Some(normalize_path(path, false)?);
                } else if let Some(path) = line_no_lf.strip_prefix("rename to ") {
                    pending.is_rename = true;
                    pending.new_path = Some(normalize_path(path, false)?);
                } else if let Some(path) = line_no_lf.strip_prefix("--- ") {
                    let path = path.strip_suffix('\t').unwrap_or(path);
                    if path == "/dev/null" {
                        pending.old_path = None;
                    } else if pending.old_path.is_none() {
                        pending.old_path = Some(normalize_path(path, true)?);
                    }
                } else if let Some(path) = line_no_lf.strip_prefix("+++ ") {
                    let path = path.strip_suffix('\t').unwrap_or(path);
                    if path == "/dev/null" {
                        pending.new_path = None;
                    } else if !pending.is_rename || pending.new_path.is_none() {
                        pending.new_path = Some(normalize_path(path, true)?);
                    }
                }
            }
        } else if !line_no_lf.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expected a Git diff header",
            ));
        }

        offset = next_offset;
    }

    if remaining != (0, 0) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Truncated Git diff hunk",
        ));
    }
    if let Some(pending) = current {
        finish(diff, pending, &mut patches)?;
    }
    Ok(patches)
}

/// Proves that complete ordered hunks reconstruct captured text byte for byte.
///
/// Unlike the service range parser, this retains CRLF and requires exact missing-newline
/// markers. Unchanged gaps must match on both sides, so omitted edits cannot pass.
pub fn validate_patch(patch: &str, old: &str, new: &str) -> Result<Vec<Hunk>, ExactPatchError> {
    let mut old = old.split_inclusive('\n');
    let mut new = new.split_inclusive('\n');
    let mut lines = patch.split_inclusive('\n').peekable();
    let mut cursors = (0_usize, 0_usize);
    let mut hunks = Vec::new();
    while let Some(header) = lines.next() {
        let header = header
            .strip_suffix('\n')
            .ok_or_else(UnterminatedHeader::new)?;
        let hunk =
            parse_hunk(header).map_err(|error| MalformedHunk::caused_by(error.into_std_error()))?;
        let start = |line: u32, count: u32| -> Result<usize, ExactPatchError> {
            usize::try_from(if count == 0 {
                line
            } else {
                line.saturating_sub(1)
            })
            .map_err(|error| InvalidRange::caused_by(error).into())
        };
        let starts = (
            start(hunk.old_start, hunk.old_count)?,
            start(hunk.new_start, hunk.new_count)?,
        );
        let old_gap = starts
            .0
            .checked_sub(cursors.0)
            .ok_or_else(OmittedGap::new)?;
        let new_gap = starts
            .1
            .checked_sub(cursors.1)
            .ok_or_else(OmittedGap::new)?;
        if old_gap != new_gap {
            return Err(OmittedGap::new().into());
        }
        for _ in 0..old_gap {
            let left = old.next().ok_or_else(OmittedGap::new)?;
            if new.next() != Some(left) {
                return Err(OmittedGap::new().into());
            }
        }
        cursors = starts;
        let mut remaining = (hunk.old_count, hunk.new_count);
        let mut changed = false;
        while remaining != (0, 0) {
            let line = lines.next().ok_or_else(TruncatedPatch::new)?;
            let (kind, mut text) = line.split_at_checked(1).ok_or_else(MissingIndicator::new)?;
            if !text.ends_with('\n') {
                return Err(UnterminatedBody::new().into());
            }
            if lines.peek() == Some(&"\\ No newline at end of file\n") {
                lines.next();
                text = text.strip_suffix('\n').ok_or_else(InvalidMarker::new)?;
            }
            remaining = consume_line(line, remaining)
                .map_err(|error| InvalidBody::caused_by(error.into_std_error()))?;
            match kind {
                " " => {
                    exact_line(&mut old, &mut cursors.0, text)?;
                    exact_line(&mut new, &mut cursors.1, text)?;
                }
                "-" => {
                    exact_line(&mut old, &mut cursors.0, text)?;
                    changed = true;
                }
                "+" => {
                    exact_line(&mut new, &mut cursors.1, text)?;
                    changed = true;
                }
                _ => return Err(InvalidBody::new().into()),
            }
        }
        if !changed {
            return Err(UnchangedHunk::new().into());
        }
        hunks.push(hunk);
    }
    if !old.eq(new) {
        return Err(OmittedTail::new().into());
    }
    Ok(hunks)
}

/// Checks a body line against its captured side before advancing.
fn exact_line<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    cursor: &mut usize,
    text: &str,
) -> Result<(), ExactPatchError> {
    if lines.next() != Some(text) {
        return Err(MismatchedLine::new().into());
    }
    *cursor = cursor.checked_add(1).ok_or_else(LineOffsetOverflow::new)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use ss_ai_runtime::classification;

    use std::error::Error;

    use super::*;

    #[test]
    fn range_must_fit_one_hunk_on_the_requested_side() {
        let files = parse("diff --git a/name b/name\n--- a/name\n+++ b/name\n@@ -1,2 +1,3 @@\n-old\n+new\n+extra\n context\n@@ -10 +11 @@\n-before\n+after\n").unwrap();
        let file = files.first().unwrap();
        assert_eq!(file.path(), "name");
        assert_eq!(file.old_changed_lines(), [1, 10]);
        assert_eq!(file.new_changed_lines(), [1, 2, 11]);
        assert!(file.contains_range(1, 3, false));
        assert!(!file.contains_range(1, 3, true));
        assert!(file.contains_range(10, 10, true));
        assert!(!file.contains_range(2, 11, false));
        assert!(!file.contains_range(0, 1, false));
        assert!(!file.contains_range(2, 1, false));
    }

    #[test]
    fn exact_patches_preserve_line_endings_and_reject_omitted_reordered_or_corrupt_text() {
        let patch =
            "@@ -1,3 +1,3 @@\n before\r\n-old\r\n+new\r\n last\n\\ No newline at end of file\n";
        validate_patch(patch, "before\r\nold\r\nlast", "before\r\nnew\r\nlast").unwrap();
        for corrupt in [
            patch.replace("\r\n", "\n"),
            patch.replace("-old", "-bad"),
            patch.replace("+new", "+bad"),
            patch.replace("\\ No newline at end of file\n", ""),
            patch.replace("1,3", "2,3"),
            format!("{patch}{patch}"),
            String::new(),
        ] {
            validate_patch(&corrupt, "before\r\nold\r\nlast", "before\r\nnew\r\nlast").unwrap_err();
        }
        validate_patch("", "", "").unwrap();
        validate_patch("@@ -0,0 +1 @@\n+\u{1f916}\n", "", "\u{1f916}\n").unwrap();
        validate_patch(
            "@@ -1 +0,0 @@\n-\u{1f916}\n\\ No newline at end of file\n",
            "\u{1f916}",
            "",
        )
        .unwrap();
        validate_patch(
            "@@ -2 +2 @@\n-old\n+new\n",
            "omitted\nold\n",
            "changed\nnew\n",
        )
        .unwrap_err();
        validate_patch(
            "@@ -1 +1 @@\n-old\n+new\n",
            "old\nomitted\n",
            "new\nchanged\n",
        )
        .unwrap_err();
    }

    #[test]
    fn exact_patch_failures_preserve_distinct_reconstruction_causes() {
        fn has_cause<T: Error + 'static>(error: ExactPatchError) {
            let error: AppError = error.into();
            assert!(error.find_source::<T>().is_some());
        }
        has_cause::<OmittedGap>(
            validate_patch("@@ -2 +2 @@\n-old\n+new\n", "a\nold\n", "b\nnew\n").unwrap_err(),
        );
        has_cause::<OmittedTail>(
            validate_patch("@@ -1 +1 @@\n-old\n+new\n", "old\na\n", "new\nb\n").unwrap_err(),
        );
        has_cause::<MismatchedLine>(
            validate_patch("@@ -1 +1 @@\n-bad\n+new\n", "old\n", "new\n").unwrap_err(),
        );
        has_cause::<TruncatedPatch>(
            validate_patch("@@ -1 +1 @@\n-old\n", "old\n", "new\n").unwrap_err(),
        );
        has_cause::<UnchangedHunk>(
            validate_patch("@@ -1 +1 @@\n same\n", "same\n", "same\n").unwrap_err(),
        );
    }

    #[test]
    fn quoted_paths_are_lossless() {
        for (encoded, expected) in [
            (r#""a/caf\303\251.rs""#, "a/caf\u{e9}.rs"),
            (r#""a/\360\237\244\226.rs""#, "a/\u{1f916}.rs"),
            (r#""a/name\\with\tquote\".rs""#, "a/name\\with\tquote\".rs"),
            ("a/trailing ", "a/trailing "),
        ] {
            assert_eq!(decode_path(encoded).unwrap(), expected);
        }
        for encoded in [r#""\777""#, r#""\q""#, r#""\377""#, "\"a\\\""] {
            decode_path(encoded).unwrap_err();
        }
    }

    #[test]
    fn service_paths_preserve_case_backslashes_and_spaces() {
        assert_eq!(normalize_path("./a/File ", false).unwrap(), "a/File ");
        assert_eq!(normalize_path("a/a/File", true).unwrap(), "a/File");
        assert_eq!(normalize_path(r".\File", false).unwrap(), r".\File");
    }

    #[test]
    fn truncated_or_overflowing_evidence_is_rejected() {
        let prefix = "diff --git a/file b/file\n--- a/file\n+++ b/file\n";
        for hunk in [
            "@@ -1,2 +1,2 @@\n-a\n+b",
            "@@ -1 +1 @@\n\n",
            "@@ -4294967295,1 +1,1 @@\n-old\n-old",
            "@@ -1 +1 @@\n--- file\n+++ file\n@@ broken",
            "@@ -4294967295,2 +1 @@\n-a\n+b",
            "@@ -1 +1 @@\n-a",
        ] {
            parse(&format!("{prefix}{hunk}")).unwrap_err();
        }
    }

    #[test]
    fn parser_enforces_range_bounds_but_accepts_empty_sides() {
        let prefix = "diff --git a/file b/file\n--- a/file\n+++ b/file\n";
        for header in [
            "@@ -0,1 +1,0 @@\n-old",
            "@@ -1,0 +0,1 @@\n+new",
            "@@ -4294967295,2 +1,0 @@\n-old\n-old",
            "@@ -1,0 +4294967295,2 @@\n+new\n+new",
        ] {
            let error = parse(&format!("{prefix}{header}")).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
            assert!(error.to_string().contains("Invalid Git diff line range"));
        }
        let files = parse(&format!("{prefix}@@ -4294967295,0 +4294967295 @@\n+new")).unwrap();
        let file = files.first().unwrap();
        file.validate().unwrap();
        assert!(file.contains_range(u32::MAX, u32::MAX, false));
        assert!(!file.contains_range(u32::MAX, u32::MAX, true));

        let error = parse(&format!("{prefix}@@ -4294967295,2 +1,0 @@\n-old\n-old")).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert!(error.to_string().contains("Invalid Git diff line range"));

        let files = parse(&format!(
            "{prefix}@@ -4294967295 +4294967295 @@\n-old\n+new"
        ))
        .unwrap();
        let file = files.first().unwrap();
        assert_eq!(file.old_changed_lines(), [u32::MAX]);
        assert_eq!(file.new_changed_lines(), [u32::MAX]);
    }

    #[test]
    fn hunk_capacity_is_validated_before_edited_line_cursor_mutation() {
        let diff = concat!(
            "diff --git a/file b/file\n",
            "--- a/file\n",
            "+++ b/file\n",
            "@@ -4294967295,1 +1,1 @@\n",
            "-old\n",
            "-old\n"
        );
        let error = parse(diff).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert!(
            error
                .to_string()
                .contains("Git diff body disagrees with hunk counts")
        );
    }

    #[test]
    fn split_patches_preserves_exact_hunks_crlf_and_missing_newline_markers() {
        let diff = concat!(
            "diff --git a/first.txt b/first.txt\n",
            "index 1111111..2222222 100644\n",
            "--- a/first.txt\n",
            "+++ b/first.txt\n",
            "@@ -1,2 +1,2 @@\n",
            " keep\r\n",
            "-old\r\n",
            "+new\r\n",
            "\\ No newline at end of file\n",
            "diff --git a/old name.txt b/new name.txt\n",
            "similarity index 50%\n",
            "rename from old name.txt\n",
            "rename to new name.txt\n",
            "--- a/old name.txt\n",
            "+++ b/new name.txt\n",
            "@@ -1 +1 @@\n",
            "-before\n",
            "+after\n",
            "diff --git a/mode.txt b/mode.txt\n",
            "old mode 100644\n",
            "new mode 100755\n",
        );
        let patches = split_patches(diff).unwrap();
        let first = patches
            .get(&(Some("first.txt".to_owned()), Some("first.txt".to_owned())))
            .unwrap();
        validate_patch(first, "keep\r\nold\r\n", "keep\r\nnew\r").unwrap();
        let renamed = patches
            .get(&(
                Some("old name.txt".to_owned()),
                Some("new name.txt".to_owned()),
            ))
            .unwrap();
        validate_patch(renamed, "before\n", "after\n").unwrap();
        let mode = patches
            .get(&(Some("mode.txt".to_owned()), Some("mode.txt".to_owned())))
            .unwrap();
        assert_eq!(*mode, "");
    }

    #[test]
    fn bounded_generated_parser_inputs_always_terminate() {
        let fragments = [
            "diff --git a/file b/file\n",
            "@@ -1 +1 @@\n",
            "--- a/file\n",
            "+++ b/file\n",
            "-a\n",
            "+a\n",
            " context\n",
            "\\ No newline at end of file\n",
        ];
        // Exhaust every short fragment sequence; length bounds guarantee progress
        // even when fragments resemble headers inside an incomplete hunk.
        for first in fragments {
            for second in fragments {
                for third in fragments {
                    let _result = parse(&format!("{first}{second}{third}"));
                    let _exact = validate_patch(&format!("{first}{second}{third}"), "a\n", "b\n");
                }
            }
        }
    }
}

//! Stable, exact-spelling source snapshots for focus-area preparation.
#![allow(
    clippy::indexing_slicing,
    reason = "BOM and chunk lengths are checked, and text offsets come from character boundaries"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Line offsets and counters are bounded by the allocated source text"
)]

use std::any::type_name;
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt::{self, Debug};
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use ss_ai_runtime::{Clock, caused_by, fail, read_bytes};

/// A one-based, inclusive selection from a materialized instruction source.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The wire schema defines these exact fields"
)]
pub struct Span {
    /// The named source tree.
    pub root: String,
    /// Exact relative spelling, with either separator.
    pub path: String,
    /// First selected line.
    pub start_line: u64,
    /// Last selected line.
    pub end_line: u64,
}

/// A complete in-memory generation of both instruction trees.
pub struct SourceSnapshot {
    /// Materialized raw root for formatting absolute diagnostic paths.
    raw_root: Option<PathBuf>,
    files: BTreeMap<(String, String), Vec<String>>,
}

// Keep the classified diagnostic in the cause chain so callers retain their
// existing recovery category while tests can identify the rejected invariant.
macro_rules! selection_error {
    ($name:ident, $message:literal) => {
        #[ohno::error]
        struct $name;

        impl $name {
            fn classified() -> AppError {
                Self::caused_by(
                    fail(ss_ai_runtime::ErrorKind::InvalidInput, $message).into_std_error(),
                )
                .into()
            }
        }
    };
}

selection_error!(MissingSource, "Source file not found with exact spelling");
selection_error!(InvalidSourceLine, "Invalid source line");
selection_error!(InvalidSourceRange, "Invalid source line range");
selection_error!(BlankSourceSpan, "Source span is blank");

impl Debug for SourceSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("file_count", &self.files.len())
            .finish_non_exhaustive()
    }
}

impl SourceSnapshot {
    /// Builds a snapshot from caller-provided lines for pure validation tests.
    #[cfg(test)]
    pub(crate) fn from_files(files: BTreeMap<(String, String), Vec<String>>) -> Self {
        Self {
            raw_root: None,
            files,
        }
    }

    /// Reads both source trees while the caller owns the cache-operation lock.
    ///
    /// # Errors
    ///
    /// Returns an error for links, unreadable entries, invalid paths, or
    /// distinct paths that normalize to the same source name.
    pub fn read(session: &Path, clock: &dyn Clock) -> Result<Self, AppError> {
        Self::read_split(
            &session.join("instruction-set-source"),
            &session.join("instruction-set-raw"),
            clock,
        )
    }

    /// Reads one logical snapshot whose source and raw trees have separate roots.
    ///
    /// # Errors
    ///
    /// Returns an error for links, unreadable entries, invalid paths, or
    /// distinct paths that normalize to the same source name.
    pub fn read_split(
        source_root: &Path,
        raw_root: &Path,
        clock: &dyn Clock,
    ) -> Result<Self, AppError> {
        let mut files = BTreeMap::new();
        for (root, directory) in [
            ("instruction-set-source", source_root),
            ("instruction-set-raw", raw_root),
        ] {
            let metadata = fs::symlink_metadata(directory).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect source root",
                    error,
                )
            })?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Source root must be a directory without links",
                ));
            }
            read_directory(directory, directory, root, clock, &mut files)?;
        }
        Ok(Self {
            raw_root: Some(raw_root.to_path_buf()),
            files: files
                .into_iter()
                .map(|(key, (_, lines))| (key, lines))
                .collect(),
        })
    }

    /// Resolves an exact source selection and checks its contents.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid paths, line ranges, or blank spans.
    pub fn span(&self, span: &Span) -> Result<&[String], AppError> {
        let path = source_path(&span.path)?;
        let lines = self
            .files
            .get(&(span.root.clone(), path))
            .ok_or_else(MissingSource::classified)?;
        let start = usize::try_from(span.start_line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .ok_or_else(InvalidSourceLine::classified)?;
        let end = usize::try_from(span.end_line).map_err(|error| {
            InvalidSourceLine::caused_by(caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid source line",
                error,
            ))
        })?;
        let selected = lines
            .get(start..end)
            .filter(|lines| !lines.is_empty())
            .ok_or_else(InvalidSourceRange::classified)?;
        if selected.iter().all(|line| line.trim().is_empty()) {
            return Err(BlankSourceSpan::classified());
        }
        Ok(selected)
    }

    /// Returns the full lines of an expanded raw output.
    ///
    /// # Errors
    ///
    /// Returns an error when the named output is missing or blank.
    pub fn raw_output(&self, path: &str) -> Result<&[String], AppError> {
        let path = source_path(path)?;
        let lines = self
            .files
            .get(&("instruction-set-raw".to_owned(), path))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Expanded output does not exist",
                )
            })?;
        if lines.iter().all(|line| line.trim().is_empty()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expanded output is blank",
            ));
        }
        Ok(lines)
    }

    /// Iterates source files in a stable order for complete-coverage checks.
    pub fn files(&self) -> impl Iterator<Item = (&str, &str, &[String])> {
        self.files
            .iter()
            .map(|((root, path), lines)| (root.as_str(), path.as_str(), lines.as_slice()))
    }

    /// Reports whether a materialized direct source exists at `path`.
    pub(crate) fn has_direct_source(&self, path: &str) -> Result<bool, AppError> {
        let path = source_path(path)?;
        Ok(self
            .files
            .contains_key(&("instruction-set-source".to_owned(), path)))
    }

    /// Checks whether the direct and raw copies have identical lines.
    ///
    /// Compares `instruction-set-source` and `instruction-set-raw` at `path` so
    /// callers know whether line numbers correspond 1:1 between both trees.
    pub(crate) fn direct_source_matches_raw(&self, path: &str) -> Result<bool, AppError> {
        let path = source_path(path)?;
        let Some(direct) = self
            .files
            .get(&("instruction-set-source".to_owned(), path.clone()))
        else {
            return Ok(false);
        };
        Ok(self
            .files
            .get(&("instruction-set-raw".to_owned(), path))
            .is_some_and(|raw| raw == direct))
    }

    /// Formats the filesystem path of a raw chapter file for repair diagnostics.
    ///
    /// Returns an absolute path under `<session>/instruction-set-raw` when the
    /// snapshot came from disk, or `instruction-set-raw\<path>` in pure in-memory tests.
    pub(crate) fn raw_chapter_path(&self, path: &str) -> Result<String, AppError> {
        let normalized = source_path(path)?;
        if let Some(root) = &self.raw_root {
            let mut full = root.clone();
            for segment in normalized.split(['/', '\\']) {
                full.push(segment);
            }
            Ok(full.display().to_string())
        } else {
            Ok(format!("instruction-set-raw/{normalized}"))
        }
    }
}

/// Validates that `path` is a safe relative source path without allocating.
fn validate_source_path(path: &str) -> Result<(), AppError> {
    if path.split(['/', '\\']).any(|part| {
        part.is_empty()
            || matches!(part, "." | "..")
            || part
                .chars()
                .any(|ch| matches!(ch, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    }) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Source path must be safe and relative",
        ));
    }
    Ok(())
}

/// Compares `candidate` and `normalized` as POSIX-normalized relative paths.
///
/// Shares the exact relative-path safety validation of [`source_path`] and
/// compares both separator spellings after normalizing each byte to `/`,
/// while preserving exact case.
pub(crate) fn same_source_path(candidate: &str, normalized: &str) -> Result<bool, AppError> {
    validate_source_path(candidate)?;
    validate_source_path(normalized)?;
    if candidate.len() != normalized.len() {
        return Ok(false);
    }
    Ok(candidate
        .bytes()
        .zip(normalized.bytes())
        .all(|(left, right)| {
            let left = if left == b'\\' { b'/' } else { left };
            let right = if right == b'\\' { b'/' } else { right };
            left == right
        }))
}

/// Converts both accepted separators into a safe, exact relative spelling.
pub fn source_path(path: &str) -> Result<String, AppError> {
    validate_source_path(path)?;
    Ok(path.replace('\\', "/"))
}

/// Captures each file only once so validation and rendering see identical bytes.
fn read_directory(
    root_path: &Path,
    directory: &Path,
    root: &str,
    clock: &dyn Clock,
    files: &mut BTreeMap<(String, String), (PathBuf, Vec<String>)>,
) -> Result<(), AppError> {
    let entries = fs::read_dir(directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot enumerate source directory",
            error,
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot read source entry",
                error,
            )
        })?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect source entry",
                error,
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Source trees must not contain links",
            ));
        }
        if metadata.is_dir() {
            read_directory(root_path, &path, root, clock, files)?;
        } else if metadata.is_file() {
            let relative = path.strip_prefix(root_path).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid source path",
                    error,
                )
            })?;
            let relative = relative
                .components()
                .map(|part| {
                    part.as_os_str().to_str().ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Source path is not Unicode",
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
                .join("/");
            let key = (root.to_owned(), source_path(&relative)?);
            match files.entry(key) {
                Entry::Occupied(previous) => {
                    // Both separators are accepted in source names, so these
                    // files cannot be distinguished by coverage records.
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Source paths {:?} and {:?} collide after separator normalization; rename one of the files",
                            previous.get().0,
                            path
                        ),
                    ));
                }
                Entry::Vacant(entry) => {
                    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Source disappeared during snapshot",
                        )
                    })?;
                    entry.insert((path, text_lines(&decode_text(&bytes)?)));
                }
            }
        } else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Source tree contains a non-file entry",
            ));
        }
    }
    Ok(())
}

/// Decodes a complete BOM-selected Unicode text without replacement characters.
///
/// # Errors
///
/// Returns an error when the encoded text is incomplete or malformed.
pub fn decode_text(bytes: &[u8]) -> Result<String, AppError> {
    if bytes.starts_with(&[0xff, 0xfe, 0, 0]) || bytes.starts_with(&[0, 0, 0xfe, 0xff]) {
        let little = bytes.starts_with(&[0xff, 0xfe, 0, 0]);
        let mut result = String::new();
        for chunk in bytes[4..].chunks(4) {
            if chunk.len() != 4 {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Incomplete UTF-32 source",
                ));
            }
            let data = [chunk[0], chunk[1], chunk[2], chunk[3]];
            let scalar = if little {
                u32::from_le_bytes(data)
            } else {
                u32::from_be_bytes(data)
            };
            result.push(char::from_u32(scalar).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid UTF-32 source",
                )
            })?);
        }
        return Ok(result);
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let little = bytes.starts_with(&[0xff, 0xfe]);
        let (words, remainder) = bytes[2..].as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Incomplete UTF-16 source",
            ));
        }
        let units = words.iter().map(|word| {
            if little {
                u16::from_le_bytes(*word)
            } else {
                u16::from_be_bytes(*word)
            }
        });
        return char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid UTF-16 source",
                    error,
                )
                .into()
            });
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8(bytes.to_vec()).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid UTF-8 source",
            error,
        )
        .into()
    })
}

/// Splits the three newline forms without inventing a final empty line.
#[expect(
    clippy::string_slice,
    reason = "Offsets come from char_indices or the end of an ASCII newline"
)]
fn text_lines(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch == '\r' || ch == '\n' {
            result.push(text[start..index].to_owned());
            start = index + ch.len_utf8();
            if ch == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
                chars.next();
                start += 1;
            }
        }
    }
    if start < text.len() {
        result.push(text[start..].to_owned());
    }
    result
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(
    clippy::assertions_on_result_states,
    reason = "Boolean result checks make invalid-path cases concise"
)]
mod tests {
    use std::collections::BTreeMap;

    use ss_ai_runtime::classification;

    use super::{SourceSnapshot, Span, decode_text, same_source_path, source_path, text_lines};

    #[test]
    fn paths_reject_escape_without_changing_case() {
        assert_eq!(source_path("A\\b.md").unwrap(), "A/b.md");
        assert!(same_source_path(r"nested\guide\rule.md", "nested/guide/rule.md").unwrap());
        assert!(same_source_path("nested/guide/rule.md", r"nested\guide\rule.md").unwrap());
        assert!(!same_source_path("Nested/guide.md", "nested/guide.md").unwrap());
        for path in ["", "/a", "../a", "a\\..\\b", "C:\\a", "a//b"] {
            assert!(source_path(path).is_err());
        }
    }

    #[test]
    fn source_decoding_preserves_line_boundaries() {
        assert_eq!(text_lines("a\r\nb\rc\n"), ["a", "b", "c"]);
        assert_eq!(decode_text(&[0xff, 0xfe, b'a', 0]).unwrap(), "a");
        assert!(decode_text(&[0xff, 0xfe, b'a']).is_err());
    }

    #[test]
    fn span_failures_retain_the_recovery_category() {
        let files = BTreeMap::from([(
            ("instruction-set-source".to_owned(), "a.md".to_owned()),
            vec!["content".to_owned(), "  ".to_owned()],
        )]);
        let snapshot = SourceSnapshot::from_files(files);
        let mut span = Span {
            root: "instruction-set-source".to_owned(),
            path: "missing.md".to_owned(),
            start_line: 1,
            end_line: 1,
        };
        let error = snapshot.span(&span).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        span.path = "a.md".to_owned();
        span.start_line = 0;
        let error = snapshot.span(&span).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        span.start_line = 2;
        span.end_line = 1;
        let error = snapshot.span(&span).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        span.end_line = 2;
        let error = snapshot.span(&span).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn unicode_decoding_is_strict_for_each_encoding() {
        for bytes in [
            &[0xef, 0xbb, 0xbf, b'a'][..],
            &[0xff, 0xfe, b'a', 0][..],
            &[0xfe, 0xff, 0, b'a'][..],
            &[0xff, 0xfe, 0, 0, b'a', 0, 0, 0][..],
            &[0, 0, 0xfe, 0xff, 0, 0, 0, b'a'][..],
        ] {
            assert_eq!(decode_text(bytes).unwrap(), "a");
        }
        for bytes in [
            &[0xff][..],
            &[0xff, 0xfe, 0][..],
            &[0xff, 0xfe, 0, 0xd8][..],
            &[0xfe, 0xff, 0xdc, 0][..],
            &[0xff, 0xfe, 0, 0, 0][..],
            &[0, 0, 0xfe, 0xff, 0, 0x11, 0, 0][..],
        ] {
            assert!(decode_text(bytes).is_err());
        }
        assert_eq!(
            decode_text(&[0xff, 0xfe, 0x3d, 0xd8, 0, 0xde]).unwrap(),
            "😀"
        );
    }

    #[test]
    fn snapshot_debug_does_not_panic() {
        let snapshot = SourceSnapshot::from_files(BTreeMap::new());
        drop(format!("{snapshot:?}"));
    }
}

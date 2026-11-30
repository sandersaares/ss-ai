//! Repository discovery and evidence-index assembly.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_runtime::{caused_by, fail};
use syn::{Item, TraitItem, Visibility};

use crate::model::{
    AUDIT_STATE_SCHEMA_VERSION, AssertionSite, CandidateDisposition, CandidateRole, IndexEntry,
    IndexedFile, Inventory, InventoryCorrection, RevisionKind, ScanDiagnostic, TestCase,
};

use super::imports::resolve_imported_callers;
use super::rust::{ScanInput, parser_line, scan_file};

/// Names every structural role emitted by the evidence index.
///
/// Contract profiles reuse this closed vocabulary so initialization can reject
/// labels that native citation provenance can never produce.
pub(crate) const SOURCE_ROLES: [&str; 8] = [
    "markdownDocumentation",
    "markdownExample",
    "rustExample",
    "rustItemDoc",
    "rustModuleDoc",
    "rustPublicExample",
    "rustTraitDoc",
    "sourceLine",
];

/// Prevents one generated or unexpected file from making an audit unbounded.
///
/// This cap accommodates ordinary source and generated documentation files
/// while preserving a predictable local-memory ceiling per file.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Keeps search previews concise while the index retains exact range text.
const MAX_INDEX_EXCERPT_CHARACTERS: usize = 2_000;

/// Scans selected repository paths without modifying the working tree.
pub(crate) fn inventory(
    repository_root: &Path,
    repository_revision: &str,
    revision_kind: RevisionKind,
    scope_paths: &[String],
) -> Result<(Inventory, Vec<IndexEntry>), AppError> {
    let mut indexed_files = Vec::new();
    let mut tests = Vec::new();
    let mut assertions = Vec::new();
    let mut diagnostics = Vec::new();
    let mut cross_checks = Vec::new();
    let mut entries = Vec::new();
    let evidence_files = collect_files(repository_root, &[".".to_owned()], &mut diagnostics)?;
    let mut scope_diagnostics = Vec::new();
    let assertion_files = collect_files(repository_root, scope_paths, &mut scope_diagnostics)?;
    for diagnostic in scope_diagnostics {
        if !diagnostics
            .iter()
            .any(|entry| entry.path == diagnostic.path && entry.kind == diagnostic.kind)
        {
            diagnostics.push(diagnostic);
        }
    }
    // An explicitly selected root overrides ordinary traversal exclusions.
    // Add only those selected files to the default evidence walk, so assertions
    // have provenance without exposing neighboring excluded source.
    let files = evidence_files.union(&assertion_files);
    for path in files {
        let relative = relative_path(repository_root, path)?;
        let bytes = match read_source(path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                diagnostics.push(ScanDiagnostic {
                    kind: "oversizedFile".to_owned(),
                    path: relative,
                    line: None,
                    detail: "The file exceeds the scan safety limit and was not analyzed"
                        .to_owned(),
                });
                continue;
            }
            Err(error) => {
                diagnostics.push(ScanDiagnostic {
                    kind: "unreadableFile".to_owned(),
                    path: relative,
                    line: None,
                    detail: error.to_string(),
                });
                continue;
            }
        };
        if bytes.contains(&0) {
            diagnostics.push(ScanDiagnostic {
                kind: "binaryFile".to_owned(),
                path: relative,
                line: None,
                detail: "The file contains NUL bytes and cannot be indexed as text".to_owned(),
            });
            continue;
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => {
                diagnostics.push(ScanDiagnostic {
                    kind: "nonUtf8File".to_owned(),
                    path: relative,
                    line: None,
                    detail: error.to_string(),
                });
                continue;
            }
        };
        let language = language_for(path);
        let file_sha256 = digest(text.as_bytes());
        let lines: Vec<&str> = text.lines().collect();
        indexed_files.push(IndexedFile {
            path: relative.clone(),
            language: language.to_owned(),
            kind: file_kind(&relative),
            sha256: file_sha256.clone(),
            line_count: lines.len(),
            byte_count: text.len(),
        });
        append_index(
            &mut entries,
            &relative,
            language,
            repository_revision,
            &file_sha256,
            &lines,
        );
        if assertion_files.contains(path) {
            scan_file(
                &mut tests,
                &mut assertions,
                &mut diagnostics,
                &mut cross_checks,
                ScanInput {
                    path: &relative,
                    language,
                    file_sha256: &file_sha256,
                    text: &text,
                    lines: &lines,
                },
            );
        }
    }

    let mut assertion_ids = BTreeSet::new();
    for assertion in &assertions {
        if !assertion_ids.insert(assertion.id.clone()) {
            return Err(fail(
                "invalidState",
                format!("Assertion ID collision at {}", assertion.id),
            ));
        }
    }
    // Exclusion happens after source-site IDs have been assigned, so removing
    // one proven fixture check cannot renumber later assertions.
    let corrections = assertions
        .iter()
        .filter(|assertion| assertion.fixture_excluded)
        .map(|assertion| InventoryCorrection {
            assertion_id: assertion.id.clone(),
            path: assertion.path.clone(),
            line: assertion.line,
            end_line: assertion.end_line,
            column: assertion.column,
            expression: assertion.expression.clone(),
            file_sha256: assertion.file_sha256.clone(),
            candidate_role: CandidateRole::FixtureSetup,
            candidate_disposition: CandidateDisposition::Excluded,
            reason: assertion
                .fixture_exclusion_reason
                .clone()
                .unwrap_or_else(|| {
                    "The source extracts test-owned fixture state rather than a fallible audited API value"
                        .to_owned()
                }),
        })
        .collect::<Vec<_>>();
    diagnostics.extend(corrections.iter().map(|correction| ScanDiagnostic {
        kind: "fixtureAccessExcluded".to_owned(),
        path: correction.path.clone(),
        line: Some(correction.line.get()),
        detail: format!(
            "Assertion '{}' was excluded from this audit: {}",
            correction.assertion_id, correction.reason
        ),
    }));
    assertions.retain(|assertion| !assertion.fixture_excluded);
    resolve_imported_callers(repository_root, &tests, &mut assertions)?;
    attach_assertions(&mut tests, &mut assertions);
    publish_cross_checks(&mut diagnostics, &cross_checks, &assertions);
    verify_indexed_files(repository_root, &indexed_files)?;

    let inventory = Inventory {
        schema_version: AUDIT_STATE_SCHEMA_VERSION,
        audit_id: String::new(),
        repository_root: repository_root
            .to_str()
            .ok_or_else(|| fail("invalidInput", "Repository path must be UTF-8"))?
            .to_owned(),
        repository_revision: repository_revision.to_owned(),
        revision_kind,
        scope_paths: scope_paths.to_vec(),
        tool_version: String::new(),
        rubric_version: String::new(),
        content_sha256: String::new(),
        contract_profile: None,
        files: indexed_files,
        tests,
        assertions,
        diagnostics,
        corrections,
    };
    Ok((inventory, entries))
}

/// Reads at most one byte past the cap so a growing file cannot bypass it.
pub(super) fn read_source(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES.saturating_add(1) as u64)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() <= MAX_FILE_BYTES).then_some(bytes))
}

/// Computes a stable hash used for source and snapshot identity.
pub(crate) fn digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Expands repository-relative or absolute scopes into an ordered unique file set.
fn collect_files(
    repository_root: &Path,
    scopes: &[String],
    diagnostics: &mut Vec<ScanDiagnostic>,
) -> Result<BTreeSet<PathBuf>, AppError> {
    let mut paths = BTreeSet::new();
    for scope in scopes {
        let requested = Path::new(scope);
        let requested = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            repository_root.join(requested)
        };
        let canonical = fs::canonicalize(&requested).map_err(|error| {
            caused_by(
                "invalidInput",
                format!("Cannot access scope '{}'", requested.display()),
                error,
            )
        })?;
        if !canonical.starts_with(repository_root) {
            return Err(fail(
                "invalidInput",
                format!("Scope '{}' is outside the repository", requested.display()),
            ));
        }
        if canonical
            .strip_prefix(repository_root)
            .is_ok_and(|relative| relative.iter().any(|component| component == ".git"))
        {
            return Err(fail(
                "invalidInput",
                "Git administrative files cannot be audited",
            ));
        }
        collect_path(&canonical, repository_root, true, &mut paths, diagnostics)?;
    }
    Ok(paths)
}

/// Walks a scope without following symbolic links outside or inside the repository.
fn collect_path(
    path: &Path,
    repository_root: &Path,
    is_scope_root: bool,
    paths: &mut BTreeSet<PathBuf>,
    diagnostics: &mut Vec<ScanDiagnostic>,
) -> Result<(), AppError> {
    // Worktrees and submodules can have a Git administrative file instead of a directory.
    if path != repository_root && path.file_name() == Some(OsStr::new(".git")) {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        diagnostics.push(ScanDiagnostic {
            kind: "symbolicLinkSkipped".to_owned(),
            path: relative_path(repository_root, path)?,
            line: None,
            detail: "Symbolic links are not followed during source inventory".to_owned(),
        });
        return Ok(());
    }
    if metadata.is_file() {
        paths.insert(path.to_owned());
        return Ok(());
    }
    if !metadata.is_dir() || (!is_scope_root && should_skip_directory(path, repository_root)?) {
        return Ok(());
    }
    let mut children = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
    children.sort_by_key(fs::DirEntry::file_name);
    for entry in children {
        collect_path(&entry.path(), repository_root, false, paths, diagnostics)?;
    }
    Ok(())
}

/// Excludes reserved directories and build outputs identified by their project layout.
fn should_skip_directory(path: &Path, root: &Path) -> io::Result<bool> {
    if path == root {
        return Ok(false);
    }
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    if matches!(
        name,
        ".hg" | ".svn" | "node_modules" | ".venv" | ".idea" | ".vs" | ".ss-ai-test-audit"
    ) {
        return Ok(true);
    }
    let Some(parent) = path.parent() else {
        return Ok(false);
    };
    match name {
        "target" => parent.join("Cargo.toml").try_exists(),
        "venv" => path.join("pyvenv.cfg").try_exists(),
        // Cargo reserves `src/bin` for source targets, even in a mixed-language project.
        "bin" if parent.file_name() == Some(OsStr::new("src")) => Ok(false),
        "bin" | "obj" => {
            for entry in fs::read_dir(parent)? {
                let entry = entry?;
                if matches!(
                    entry.path().extension().and_then(OsStr::to_str),
                    Some("csproj" | "fsproj" | "vbproj")
                ) && entry.file_type()?.is_file()
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// Produces stable slash-separated paths for reports on every platform.
fn relative_path(repository_root: &Path, path: &Path) -> Result<String, AppError> {
    let relative = path.strip_prefix(repository_root).map_err(|_error| {
        fail(
            "invalidState",
            format!("Scanned path '{}' left the repository", path.display()),
        )
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

/// Assigns the parser or heuristic profile used for a text file.
fn language_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => "rust",
        "md" | "mdx" => "markdown",
        "cs" => "csharp",
        "fs" => "fsharp",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" => "json",
        "ps1" | "psm1" | "psd1" => "powershell",
        "sh" | "bash" => "shell",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        _ => "text",
    }
}

/// Summarizes why a file is likely useful as source, test, or evidence.
fn file_kind(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("docs/")
        || lower.contains("/docs/")
        || lower.starts_with("readme")
        || lower.starts_with("changelog")
    {
        "documentation".to_owned()
    } else if lower.contains("/test/")
        || lower.contains("/tests/")
        || lower.starts_with("test/")
        || lower.starts_with("tests/")
        || lower.contains("_test.")
        || lower.ends_with(".tests.rs")
    {
        "test".to_owned()
    } else {
        "source".to_owned()
    }
}

/// Adds one provenance-bearing searchable entry per nonempty source line.
fn append_index(
    entries: &mut Vec<IndexEntry>,
    path: &str,
    language: &str,
    repository_revision: &str,
    file_sha256: &str,
    lines: &[&str],
) {
    let ranges = evidence_ranges(lines, language);
    for range in ranges {
        let Some(excerpt) = range.excerpt(lines) else {
            continue;
        };
        if !has_meaningful_excerpt(&excerpt) {
            continue;
        }
        let text = excerpt.trim().to_owned();
        let (preview, preview_truncated) = preview_text(&text, MAX_INDEX_EXCERPT_CHARACTERS);
        entries.push(IndexEntry {
            path: path.to_owned(),
            line: parser_line(range.start),
            end_line: parser_line(range.end),
            language: language.to_owned(),
            kind: index_kind(path, &excerpt),
            owner: range.owner,
            source_role: range.source_role,
            text,
            excerpt: preview,
            preview_truncated,
            repository_revision: repository_revision.to_owned(),
            file_sha256: file_sha256.to_owned(),
        });
    }
}

/// Bounds only presentation while retaining exact text for matching and citations.
fn preview_text(text: &str, max: usize) -> (String, bool) {
    let mut characters = text.chars();
    let preview = characters.by_ref().take(max).collect::<String>();
    let truncated = characters.next().is_some();
    (
        if truncated {
            format!("{preview}...")
        } else {
            preview
        },
        truncated,
    )
}

/// Bounds one complete paragraph, list item, doc block, or source line.
struct EvidenceRange {
    start: usize,
    end: usize,
    owner: String,
    source_role: String,
}

impl EvidenceRange {
    /// Joins its exact source lines before the bounded index projection.
    fn excerpt(&self, lines: &[&str]) -> Option<String> {
        let slice = lines.get(self.start.saturating_sub(1)..self.end)?;
        Some(slice.join("\n"))
    }
}

/// Groups documentation without broadening ordinary source lines.
fn evidence_ranges(lines: &[&str], language: &str) -> Vec<EvidenceRange> {
    let mut ranges = Vec::new();
    let public_rust_items = (language == "rust").then(|| public_rust_item_lines(lines));
    let mut current_heading = String::new();
    let mut index = 0;
    while index < lines.len() {
        let Some(text) = lines.get(index).copied() else {
            break;
        };
        let trimmed = text.trim_start();
        if text.trim().is_empty() {
            index = index.saturating_add(1);
            continue;
        }
        if language == "markdown" {
            if trimmed.starts_with('#') {
                current_heading.clear();
                current_heading.push_str(trimmed.trim_start_matches('#').trim());
            }
            if trimmed.starts_with("```") {
                let mut fence_end = index.saturating_add(1);
                while fence_end < lines.len() {
                    let Some(next) = lines.get(fence_end) else {
                        break;
                    };
                    fence_end = fence_end.saturating_add(1);
                    if next.trim_start().starts_with("```") {
                        break;
                    }
                }
                ranges.push(EvidenceRange {
                    start: index.saturating_add(1),
                    end: fence_end,
                    owner: current_heading.clone(),
                    source_role: "markdownExample".to_owned(),
                });
                index = fence_end;
                continue;
            }
            let end = lines
                .iter()
                .enumerate()
                .skip(index.saturating_add(1))
                .find(|(_, next)| next.trim().is_empty())
                .map_or(lines.len(), |(next, _)| next);
            ranges.push(EvidenceRange {
                start: index.saturating_add(1),
                end,
                owner: current_heading.clone(),
                source_role: "markdownDocumentation".to_owned(),
            });
            index = end.saturating_add(1);
            continue;
        }
        if trimmed.starts_with("///") || trimmed.starts_with("//!") {
            let end = lines
                .iter()
                .enumerate()
                .skip(index.saturating_add(1))
                .find(|(_, next)| {
                    !next.trim_start().starts_with("///") && !next.trim_start().starts_with("//!")
                })
                .map_or(lines.len(), |(next, _)| next);
            // This display-only lookahead is a practical estimate for ordinary
            // attributes and layout noise. A shorter window can miss a nearby
            // owner; a longer one can associate remote declarations. The
            // module label is a best-effort fallback, separate from the AST
            // public-item check below.
            let owner = lines
                .iter()
                .skip(end)
                .take(12)
                .map(|line| line.trim())
                .find(|line| {
                    !line.is_empty()
                        && !line.starts_with('#')
                        && !line.starts_with("///")
                        && !line.starts_with("//!")
                })
                .map_or_else(|| "module documentation".to_owned(), path_owner);
            rust_doc_ranges(
                lines,
                index,
                end,
                &owner,
                trimmed.starts_with("//!"),
                public_rust_items
                    .as_ref()
                    .is_some_and(|items| items.contains(&end.saturating_add(1))),
                &mut ranges,
            );
            index = end;
            continue;
        }
        ranges.push(EvidenceRange {
            start: index.saturating_add(1),
            end: index.saturating_add(1),
            owner: path_owner(text),
            source_role: "sourceLine".to_owned(),
        });
        index = index.saturating_add(1);
    }
    ranges
}

/// Splits rustdoc prose from fenced examples while retaining complete paragraphs.
fn rust_doc_ranges(
    lines: &[&str],
    start: usize,
    end: usize,
    owner: &str,
    module_doc: bool,
    public_owner: bool,
    ranges: &mut Vec<EvidenceRange>,
) {
    let mut cursor = start;
    while cursor < end {
        let Some(line) = lines.get(cursor).copied() else {
            break;
        };
        let content = rust_doc_content(line);
        if content.trim().is_empty() {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let mut range_end = cursor.saturating_add(1);
        let example = content.trim_start().starts_with("```");
        if example {
            let mut closed = false;
            while range_end < end {
                let Some(line) = lines.get(range_end).copied() else {
                    break;
                };
                let following = rust_doc_content(line);
                range_end = range_end.saturating_add(1);
                if following.trim_start().starts_with("```") {
                    closed = true;
                    break;
                }
            }
            if !closed {
                range_end = end;
            }
        } else {
            while range_end < end {
                let Some(line) = lines.get(range_end).copied() else {
                    break;
                };
                let following = rust_doc_content(line);
                if following.trim().is_empty() || following.trim_start().starts_with("```") {
                    break;
                }
                range_end = range_end.saturating_add(1);
            }
        }
        let source_role = if example && (owner.trim_start().starts_with("pub ") || public_owner) {
            "rustPublicExample"
        } else if example {
            "rustExample"
        } else if module_doc {
            "rustModuleDoc"
        } else if owner.trim_start().starts_with("pub trait")
            || owner.trim_start().starts_with("trait ")
        {
            "rustTraitDoc"
        } else {
            "rustItemDoc"
        }
        .to_owned();
        ranges.push(EvidenceRange {
            start: cursor.saturating_add(1),
            end: range_end,
            owner: owner.to_owned(),
            source_role,
        });
        cursor = range_end;
    }
}

/// Resolves rustdoc methods inherited by a structurally public parent trait.
fn public_rust_item_lines(lines: &[&str]) -> BTreeSet<usize> {
    fn collect(items: &[Item], result: &mut BTreeSet<usize>) {
        for item in items {
            match item {
                Item::Trait(trait_) if matches!(trait_.vis, Visibility::Public(_)) => {
                    result.insert(trait_.ident.span().start().line);
                    for item in &trait_.items {
                        if let TraitItem::Fn(function) = item {
                            result.insert(function.sig.ident.span().start().line);
                        }
                    }
                }
                Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        collect(items, result);
                    }
                }
                _ => {}
            }
        }
    }

    let source = lines.join("\n");
    let mut result = BTreeSet::new();
    if let Ok(file) = syn::parse_file(&source) {
        collect(&file.items, &mut result);
    }
    result
}

/// Removes the documentation marker before paragraph and fence detection.
fn rust_doc_content(line: &str) -> &str {
    let line = line.trim_start();
    line.strip_prefix("///")
        .or_else(|| line.strip_prefix("//!"))
        .unwrap_or(line)
        .trim_start()
}

/// Names the nearest obvious declaration without treating it as semantic authority.
fn path_owner(line: &str) -> String {
    let line = line.trim();
    if line.starts_with("fn ")
        || line.starts_with("pub fn ")
        || line.starts_with("pub(crate) fn ")
        || line.starts_with("struct ")
        || line.starts_with("pub struct ")
        || line.starts_with("trait ")
        || line.starts_with("pub trait ")
    {
        line.split(['{', ';'])
            .next()
            .unwrap_or(line)
            .trim()
            .to_owned()
    } else {
        String::new()
    }
}

/// Rejects comment-marker-only records rather than presenting them as evidence.
fn has_meaningful_excerpt(excerpt: &str) -> bool {
    excerpt.lines().any(|line| {
        let line = line
            .trim()
            .trim_start_matches("///")
            .trim_start_matches("//!")
            .trim();
        !line.is_empty() && line != "*" && line != "/**" && line != "*/"
    })
}

/// Labels evidence shapes while retaining every indexed source line.
fn index_kind(path: &str, text: &str) -> String {
    if file_kind(path) == "documentation"
        || text.trim_start().starts_with("///")
        || text.trim_start().starts_with("//!")
        || text.trim_start().starts_with("'''")
        || text.trim_start().starts_with("\"\"\"")
    {
        "documentation".to_owned()
    } else if text.contains(" impl ") || text.trim_start().starts_with("impl ") {
        "traitImplementation".to_owned()
    } else if text.contains("pub fn ")
        || text.contains("pub struct ")
        || text.contains("pub trait ")
        || text.contains("public ")
        || text.contains("export ")
    {
        "publicDeclaration".to_owned()
    } else if file_kind(path) == "test" {
        "test".to_owned()
    } else {
        "source".to_owned()
    }
}

/// Retains independent marker observations until assertion retention is final.
pub(super) struct SourceCrossCheck {
    pub(super) path: String,
    pub(super) marker_lines: usize,
    pub(super) source_matchers: usize,
    pub(super) source_call_counts: usize,
}

/// Attaches surviving predicates to their owning and calling tests.
fn attach_assertions(tests: &mut [TestCase], assertions: &mut Vec<AssertionSite>) {
    // Test-owned callbacks remain visible even without a resolvable caller.
    assertions.retain(|assertion| {
        assertion.test_code
            || assertion.containing_test_id.is_some()
            || !assertion.calling_test_ids.is_empty()
            || !assertion.unresolved_caller_candidates.is_empty()
    });
    for assertion in assertions.iter() {
        if let Some(test_id) = &assertion.containing_test_id
            && let Some(test) = tests.iter_mut().find(|test| test.id == *test_id)
        {
            test.direct_assertion_ids.push(assertion.id.clone());
            continue;
        }
        for test_id in &assertion.calling_test_ids {
            if let Some(test) = tests.iter_mut().find(|test| test.id == *test_id) {
                test.shared_assertion_ids.push(assertion.id.clone());
            }
        }
    }
}

/// Formats cross-check diagnostics after assertion retention and attribution.
fn publish_cross_checks(
    diagnostics: &mut Vec<ScanDiagnostic>,
    cross_checks: &[SourceCrossCheck],
    assertions: &[AssertionSite],
) {
    for cross_check in cross_checks {
        let count = assertions
            .iter()
            .filter(|assertion| assertion.path == cross_check.path)
            .count();
        diagnostics.push(ScanDiagnostic {
            kind: "sourceCrossCheck".to_owned(),
            path: cross_check.path.clone(),
            line: None,
            detail: format!(
                "Independent marker lines: {}; inventoried assertion sites: {count}",
                cross_check.marker_lines
            ),
        });
        if cross_check.source_matchers == 0 && cross_check.source_call_counts == 0 {
            continue;
        }
        let matcher_count = assertions
            .iter()
            .filter(|assertion| {
                assertion.path == cross_check.path && assertion.kind == "mockArgumentCheck"
            })
            .count();
        let call_count = assertions
            .iter()
            .filter(|assertion| {
                assertion.path == cross_check.path && assertion.kind == "mockCallCount"
            })
            .count();
        diagnostics.push(ScanDiagnostic {
            kind: "mockPredicateCrossCheck".to_owned(),
            path: cross_check.path.clone(),
            line: None,
            detail: format!(
                "Independent mock markers: {} argument matchers, {} call counts; structured inventory supplies exact mock predicate spans before classification; inventoried mock predicates: {matcher_count} argument matchers, {call_count} call counts",
                cross_check.source_matchers, cross_check.source_call_counts
            ),
        });
    }
}

/// Verifies that no source moved while the complete inventory was assembled.
fn verify_indexed_files(repository_root: &Path, files: &[IndexedFile]) -> Result<(), AppError> {
    for file in files {
        let bytes = read_source(&repository_root.join(Path::new(&file.path))).map_err(|error| {
            caused_by(
                "staleState",
                format!(
                    "Cannot reread audited file '{}' before publication",
                    file.path
                ),
                error,
            )
        })?;
        if bytes.is_none_or(|bytes| digest(&bytes) != file.sha256) {
            return Err(fail(
                "staleState",
                format!("Audited file changed during initialization: {}", file.path),
            ));
        }
    }
    Ok(())
}

/// Assigns a sequential test ID within this audit inventory.
pub(super) fn next_test_id(tests: &[TestCase]) -> String {
    format!("T{:06}", tests.len().saturating_add(1))
}

/// Assigns a sequential assertion ID within this audit inventory.
pub(super) fn next_assertion_id(assertions: &[AssertionSite]) -> String {
    format!("A{:06}", assertions.len().saturating_add(1))
}

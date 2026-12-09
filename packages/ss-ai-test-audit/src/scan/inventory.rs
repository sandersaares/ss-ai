//! Repository discovery and evidence-index assembly.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::str::from_utf8;

use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_git::{FileDiff, compare};
use ss_ai_runtime::{Process, caused_by, fail};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    AttrStyle, Attribute, File as SynFile, ImplItem, Item, ItemEnum, ItemStruct, Meta, Token,
    TraitItem, Type, UseTree, Visibility, parse_file,
};

use crate::model::{
    AUDIT_STATE_SCHEMA_VERSION, AssertionSite, CandidateDisposition, CandidateRole,
    ChangedFileSelection, DeletedTest, DiffEndpoints, DiffSelection, IndexEntry, IndexedFile,
    Inventory, InventoryCorrection, RevisionKind, ScanDiagnostic, SelectedTest, TestCase,
};

use super::heuristic::heuristic_owner_end;
use super::imports::{resolve_imported_callers, resolve_imported_callers_from_files};
use super::rust::{ScanInput, parser_line, scan_file};

/// Names every structural role emitted by the evidence index.
///
/// Contract profiles reuse this closed vocabulary so initialization can reject
/// labels that native citation provenance can never produce.
pub(crate) const SOURCE_ROLES: [&str; 11] = [
    "markdownDocumentation",
    "markdownExample",
    "rustExample",
    "rustItemDoc",
    "rustPublicItemDoc",
    "rustModuleDoc",
    "rustPrivateModuleDoc",
    "rustReachabilityUnresolvedDoc",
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
    let mut diagnostics = Vec::new();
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
    let evidence_files = evidence_files
        .iter()
        .map(|path| relative_path(repository_root, path))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let assertion_files = assertion_files
        .iter()
        .map(|path| relative_path(repository_root, path))
        .collect::<Result<BTreeSet<_>, _>>()?;
    inventory_from_paths(
        repository_root,
        repository_revision,
        revision_kind,
        scope_paths,
        &evidence_files,
        &assertion_files,
        diagnostics,
        true,
        false,
        true,
        false,
        |path| read_source(&repository_root.join(path)),
    )
}

/// Scans a complete file set with one shared scanner and source-provenance path.
#[expect(
    clippy::too_many_arguments,
    reason = "The scanner keeps source identity, discovery sets, and immutability policy explicit"
)]
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "The four booleans independently select caller resolution, provisional helpers, indexing, and retained bytes"
)]
fn inventory_from_paths(
    repository_root: &Path,
    repository_revision: &str,
    revision_kind: RevisionKind,
    scope_paths: &[String],
    evidence_files: &BTreeSet<String>,
    assertion_files: &BTreeSet<String>,
    mut diagnostics: Vec<ScanDiagnostic>,
    resolve_cross_file_callers: bool,
    defer_unlinked_helpers: bool,
    index_evidence: bool,
    retain_source: bool,
    mut read_file: impl FnMut(&str) -> io::Result<Option<Vec<u8>>>,
) -> Result<(Inventory, Vec<IndexEntry>), AppError> {
    let mut indexed_files = Vec::new();
    let mut tests = Vec::new();
    let mut assertions = Vec::new();
    let mut cross_checks = Vec::new();
    let mut entries = Vec::new();
    let file_paths = evidence_files
        .union(assertion_files)
        .cloned()
        .collect::<Vec<_>>();
    let (public_rust_files, reachability_reads) = if index_evidence {
        public_rust_files(&file_paths, &mut read_file)?
    } else {
        (BTreeSet::new(), BTreeMap::new())
    };
    for relative in &file_paths {
        let bytes = match read_file(relative) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                if matches!(
                    reachability_reads.get(relative),
                    Some(RustReachabilityRead::Digest { .. })
                ) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::StaleState,
                        format!("Reachability source disappeared before indexing: {relative}"),
                    ));
                }
                diagnostics.push(ScanDiagnostic {
                    kind: "oversizedFile".to_owned(),
                    path: relative.clone(),
                    line: None,
                    detail: "The file exceeds the scan safety limit and was not analyzed"
                        .to_owned(),
                });
                continue;
            }
            Err(error) => {
                if matches!(
                    reachability_reads.get(relative),
                    Some(RustReachabilityRead::Digest { .. })
                ) {
                    return Err(caused_by(
                        ss_ai_runtime::ErrorKind::StaleState,
                        format!("Cannot reread reachability source before indexing: {relative}"),
                        error,
                    )
                    .into());
                }
                diagnostics.push(ScanDiagnostic {
                    kind: "unreadableFile".to_owned(),
                    path: relative.clone(),
                    line: None,
                    detail: error.to_string(),
                });
                continue;
            }
        };
        if matches!(
            reachability_reads.get(relative),
            Some(RustReachabilityRead::Missing)
        ) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleState,
                format!("Reachability source became available before indexing: {relative}"),
            ));
        }
        let file_sha256 = digest(&bytes);
        if reachability_reads.get(relative).is_some_and(|expected| {
            matches!(
                expected,
                RustReachabilityRead::Digest { sha256, .. } if sha256 != &file_sha256
            )
        }) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleState,
                format!(
                    "Audited file changed between reachability analysis and indexing: {relative}"
                ),
            ));
        }
        if bytes.contains(&0) {
            if matches!(
                reachability_reads.get(relative),
                Some(RustReachabilityRead::Digest { .. })
            ) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::StaleState,
                    format!(
                        "Reachability source changed to binary data before indexing: {relative}"
                    ),
                ));
            }
            diagnostics.push(ScanDiagnostic {
                kind: "binaryFile".to_owned(),
                path: relative.clone(),
                line: None,
                detail: "The file contains NUL bytes and cannot be indexed as text".to_owned(),
            });
            continue;
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => {
                if matches!(
                    reachability_reads.get(relative),
                    Some(RustReachabilityRead::Digest { text: true, .. })
                ) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::StaleState,
                        format!(
                            "Reachability source changed to non-UTF-8 before indexing: {relative}: {error}"
                        ),
                    ));
                }
                diagnostics.push(ScanDiagnostic {
                    kind: "nonUtf8File".to_owned(),
                    path: relative.clone(),
                    line: None,
                    detail: error.to_string(),
                });
                continue;
            }
        };
        let language = language_for(Path::new(relative));
        debug_assert_eq!(file_sha256, digest(text.as_bytes()));
        let lines: Vec<&str> = text.lines().collect();
        indexed_files.push(IndexedFile {
            path: relative.clone(),
            language: language.to_owned(),
            kind: file_kind(relative),
            sha256: file_sha256.clone(),
            line_count: lines.len(),
            byte_count: text.len(),
            source: if retain_source {
                Some(text.clone())
            } else {
                None
            },
        });
        if index_evidence {
            append_index(
                &mut entries,
                relative,
                language,
                repository_revision,
                &file_sha256,
                &lines,
                public_rust_files.contains(relative),
            );
        }
        if assertion_files.contains(relative) {
            scan_file(
                &mut tests,
                &mut assertions,
                &mut diagnostics,
                &mut cross_checks,
                ScanInput {
                    path: relative,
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
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Assertion ID collision at {}", assertion.id),
            ));
        }
    }
    // Exclusion happens after source-site IDs have been assigned, so removing
    // one proven fixture check cannot renumber later assertions.
    let corrections = assertions
        .iter()
        .filter_map(|assertion| {
            Some(InventoryCorrection {
                assertion_id: assertion.id.clone(),
                path: assertion.path.clone(),
                line: assertion.line,
                end_line: assertion.end_line,
                column: assertion.column,
                expression: assertion.expression.clone(),
                file_sha256: assertion.file_sha256.clone(),
                candidate_role: CandidateRole::FixtureSetup,
                candidate_disposition: CandidateDisposition::Excluded,
                reason: assertion.fixture_exclusion_reason.clone()?,
            })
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
    assertions.retain(|assertion| assertion.fixture_exclusion_reason.is_none());
    if resolve_cross_file_callers {
        resolve_imported_callers(repository_root, &tests, &mut assertions)?;
    }
    attach_assertions(&mut tests, &mut assertions, defer_unlinked_helpers);
    publish_cross_checks(&mut diagnostics, &cross_checks, &assertions);
    if !retain_source {
        verify_indexed_files(repository_root, &indexed_files)?;
    }

    let inventory = Inventory {
        schema_version: AUDIT_STATE_SCHEMA_VERSION,
        audit_id: String::new(),
        repository_root: repository_root
            .to_str()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Repository path must be UTF-8",
                )
            })?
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
        selection: None,
    };
    Ok((inventory, entries))
}

/// Scans immutable committed head content and selects only tests touched by exact edits.
pub(crate) fn inventory_from_commits(
    repository_root: &Path,
    endpoints: DiffEndpoints<'_>,
    scope_paths: &[String],
    process: &dyn Process,
) -> Result<(Inventory, Vec<IndexEntry>), AppError> {
    let diff = compare(
        process,
        repository_root,
        endpoints.base_revision,
        endpoints.head_revision,
    )?;
    let old_paths = diff
        .files()
        .iter()
        .filter(|file| !file.old_changed_lines().is_empty())
        .map(|file| {
            file.previous_path()
                .unwrap_or_else(|| file.path())
                .to_owned()
        })
        .collect::<BTreeSet<_>>();
    let changed_head_paths = diff
        .files()
        .iter()
        .filter(|file| !file.old_changed_lines().is_empty() || !file.new_changed_lines().is_empty())
        .map(|file| file.path().to_owned())
        .collect::<BTreeSet<_>>();
    let old_tree = load_commit_tree(
        repository_root,
        endpoints.base_revision,
        scope_paths,
        &old_paths,
        false,
        process,
    )?;
    let head_tree = load_commit_tree(
        repository_root,
        endpoints.head_revision,
        scope_paths,
        &changed_head_paths,
        true,
        process,
    )?;
    for scope in scope_paths.iter().filter(|scope| scope.as_str() != ".") {
        if !head_tree
            .files
            .keys()
            .any(|path| path_is_in_scope(path, scope))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Commit scope '{scope}' does not exist at {}",
                    endpoints.head_revision
                ),
            ));
        }
    }
    let head_evidence = head_tree.files.keys().cloned().collect::<BTreeSet<_>>();
    let head_assertions = head_evidence
        .iter()
        .filter(|path| {
            changed_head_paths.contains(path.as_str())
                || Path::new(path.as_str()).extension() == Some(OsStr::new("rs"))
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let (mut head, index) = inventory_from_paths(
        repository_root,
        endpoints.head_revision,
        RevisionKind::Git,
        scope_paths,
        &head_evidence,
        &head_assertions,
        head_tree.diagnostics,
        false,
        true,
        true,
        true,
        |path| Ok(head_tree.files.get(path).cloned()),
    )?;
    let scoped_old_paths = diff
        .files()
        .iter()
        .filter(|file| path_is_in_scopes(file.path(), scope_paths))
        .map(|file| {
            file.previous_path()
                .unwrap_or_else(|| file.path())
                .to_owned()
        })
        .collect::<BTreeSet<_>>();
    let old_assertions = scoped_old_paths
        .iter()
        .filter(|path| old_tree.files.contains_key(path.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>();
    let (old, _) = inventory_from_paths(
        repository_root,
        endpoints.base_revision,
        RevisionKind::Git,
        scope_paths,
        &BTreeSet::new(),
        &old_assertions,
        Vec::new(),
        false,
        false,
        false,
        true,
        |path| Ok(old_tree.files.get(path).cloned()),
    )?;
    resolve_imported_callers_from_files(
        repository_root,
        &head.tests,
        &mut head.assertions,
        &head.files,
    )?;
    apply_diff_selection(&mut head, &old, diff.files(), endpoints);
    Ok((head, index))
}

/// Holds exact text loaded from one immutable Git tree.
struct CommitTree {
    /// Maps repository-relative paths to complete UTF-8 or binary blob bytes.
    files: BTreeMap<String, Vec<u8>>,
    /// Preserves bounded traversal omissions on the same immutable tree.
    diagnostics: Vec<ScanDiagnostic>,
}

/// Loads selected committed blobs through exact object IDs in one bounded batch.
fn load_commit_tree(
    repository_root: &Path,
    revision: &str,
    scopes: &[String],
    changed_paths: &BTreeSet<String>,
    include_evidence: bool,
    process: &dyn Process,
) -> Result<CommitTree, AppError> {
    let repository = repository_root.to_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git repository path must be UTF-8",
        )
    })?;
    let listing = git_bytes(
        process,
        repository,
        &["ls-tree", "-r", "-z", "--long", "--full-tree", revision],
        &[],
    )?;
    let mut blobs = Vec::new();
    let mut paths = BTreeSet::new();
    for record in listing
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let (header, path_bytes) = record.split_once_strict(b'\t')?;
        let path = String::from_utf8(path_bytes.to_vec())?;
        let header = String::from_utf8(header.to_vec())?;
        let mut fields = header.split_whitespace();
        let mode = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        let object = fields.next().unwrap_or_default();
        let size = fields.next().unwrap_or_default();
        if mode.is_empty() || kind.is_empty() || object.is_empty() || size.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git tree entry is incomplete",
            ));
        }
        paths.insert(path.clone());
        if mode == "120000" {
            blobs.push(TreeBlob::Skipped {
                path,
                kind: "symbolicLinkSkipped",
                detail: "Symbolic links are not followed during source inventory",
            });
            continue;
        }
        if kind != "blob" {
            continue;
        }
        let size = size.parse::<u64>()?;
        blobs.push(TreeBlob::Regular {
            path,
            object: object.to_owned(),
            size,
        });
    }
    let mut diagnostics = Vec::new();
    let mut selected = Vec::new();
    for blob in blobs {
        let TreeBlob::Regular { path, object, size } = blob else {
            if let TreeBlob::Skipped { path, kind, detail } = blob {
                diagnostics.push(ScanDiagnostic {
                    kind: kind.to_owned(),
                    path,
                    line: None,
                    detail: detail.to_owned(),
                });
            }
            continue;
        };
        let explicitly_selected = commit_path_explicitly_selected(&path, scopes, &paths);
        let included = if commit_excluded_directory(&path, &paths).is_some() {
            explicitly_selected
        } else {
            changed_paths.contains(&path) || explicitly_selected || include_evidence
        };
        if !included {
            continue;
        }
        if size > MAX_FILE_BYTES as u64 {
            diagnostics.push(ScanDiagnostic {
                kind: "oversizedFile".to_owned(),
                path,
                line: None,
                detail: "The file exceeds the scan safety limit and was not analyzed".to_owned(),
            });
            continue;
        }
        selected.push((path, object));
    }
    let mut object_paths = BTreeMap::<String, Vec<String>>::new();
    for (path, object) in selected {
        object_paths.entry(object).or_default().push(path);
    }
    let mut input = Vec::new();
    for object in object_paths.keys() {
        input.extend_from_slice(object.as_bytes());
        input.push(b'\n');
    }
    let output = git_bytes(process, repository, &["cat-file", "--batch"], &input)?;
    let object_bytes = parse_blob_batch(&object_paths, &output)?;
    let mut files = BTreeMap::new();
    for (object, bytes) in object_bytes {
        if let Some(paths) = object_paths.get(&object) {
            for path in paths {
                files.insert(path.clone(), bytes.clone());
            }
        }
    }
    Ok(CommitTree { files, diagnostics })
}

/// Separates tree entries that can carry source from skipped symbolic links.
enum TreeBlob {
    Regular {
        path: String,
        object: String,
        size: u64,
    },
    Skipped {
        path: String,
        kind: &'static str,
        detail: &'static str,
    },
}

/// Runs exact Git reads without inheriting replacement-object behavior.
fn git_bytes(
    process: &dyn Process,
    repository: &str,
    arguments: &[&str],
    input: &[u8],
) -> Result<Vec<u8>, AppError> {
    let arguments = ["--no-pager", "--no-replace-objects", "-C", repository]
        .into_iter()
        .chain(arguments.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let output = process.execute("git", &arguments, input)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git source read failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

/// Splits one NUL-delimited tree record without accepting malformed headers.
trait SplitOnceStrict {
    /// Returns exactly one left and right side around the first separator.
    fn split_once_strict(&self, separator: u8) -> Result<(&[u8], &[u8]), AppError>;
}

impl SplitOnceStrict for [u8] {
    fn split_once_strict(&self, separator: u8) -> Result<(&[u8], &[u8]), AppError> {
        let offset = self
            .iter()
            .position(|byte| *byte == separator)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Git tree entry has no path separator",
                )
            })?;
        let left = self.get(..offset).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git tree entry has an invalid header",
            )
        })?;
        let right = self.get(offset.saturating_add(1)..).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git tree entry has an invalid path",
            )
        })?;
        Ok((left, right))
    }
}

/// Decodes cat-file batch framing against the exact requested object IDs.
fn parse_blob_batch(
    expected: &BTreeMap<String, Vec<String>>,
    output: &[u8],
) -> Result<BTreeMap<String, Vec<u8>>, AppError> {
    let mut offset = 0_usize;
    let mut blobs = BTreeMap::new();
    for expected_object in expected.keys() {
        let newline = output
            .get(offset..)
            .and_then(|tail| tail.iter().position(|byte| *byte == b'\n'))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Git blob batch has a truncated header",
                )
            })?;
        let header_end = offset.checked_add(newline).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git blob batch offset overflow",
            )
        })?;
        let header = from_utf8(output.get(offset..header_end).unwrap_or_default())?;
        let mut fields = header.split_whitespace();
        let object = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        let size = fields.next().unwrap_or_default().parse::<usize>()?;
        if object != expected_object || kind != "blob" || fields.next().is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git blob batch did not return the requested object",
            ));
        }
        offset = header_end
            .checked_add(1)
            .and_then(|value| value.checked_add(size))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Git blob batch size overflow",
                )
            })?;
        let bytes = output
            .get(header_end.saturating_add(1)..offset)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Git blob batch content is truncated",
                )
            })?;
        if output.get(offset) != Some(&b'\n') {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git blob batch has invalid content framing",
            ));
        }
        offset = offset.checked_add(1).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Git blob batch offset overflow",
            )
        })?;
        blobs.insert(object.to_owned(), bytes.to_vec());
    }
    if offset != output.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Git blob batch returned unexpected trailing data",
        ));
    }
    Ok(blobs)
}

/// Locates the excluded directory containing one slash-separated Git path.
fn commit_excluded_directory(path: &str, all_paths: &BTreeSet<String>) -> Option<String> {
    let components = path.split('/').collect::<Vec<_>>();
    for (offset, component) in components.iter().enumerate() {
        if matches!(
            *component,
            ".hg"
                | ".svn"
                | ".git"
                | "node_modules"
                | ".venv"
                | ".idea"
                | ".vs"
                | ".ss-ai-test-audit"
        ) {
            return Some(components.get(..offset.saturating_add(1))?.join("/"));
        }
        if *component == "target" {
            let parent = components.get(..offset).map_or_else(String::new, |parts| {
                if parts.is_empty() {
                    String::new()
                } else {
                    format!("{}/", parts.join("/"))
                }
            });
            if all_paths.contains(&format!("{parent}Cargo.toml")) {
                return Some(components.get(..offset.saturating_add(1))?.join("/"));
            }
        }
        if *component == "venv" {
            let directory = components
                .get(..offset.saturating_add(1))
                .map_or_else(String::new, |parts| parts.join("/"));
            if all_paths.contains(&format!("{directory}/pyvenv.cfg")) {
                return Some(components.get(..offset.saturating_add(1))?.join("/"));
            }
        }
        if *component == "bin" || *component == "obj" {
            if *component == "bin"
                && components
                    .get(offset.saturating_sub(1))
                    .is_some_and(|parent| *parent == "src")
            {
                continue;
            }
            let parent = components.get(..offset).map_or_else(String::new, |parts| {
                if parts.is_empty() {
                    String::new()
                } else {
                    parts.join("/")
                }
            });
            if all_paths.iter().any(|candidate| {
                let prefix = if parent.is_empty() {
                    String::new()
                } else {
                    format!("{parent}/")
                };
                candidate.starts_with(&prefix)
                    && !candidate.trim_start_matches(&prefix).contains('/')
                    && matches!(
                        Path::new(candidate).extension().and_then(OsStr::to_str),
                        Some("csproj" | "fsproj" | "vbproj")
                    )
            }) {
                return Some(components.get(..offset.saturating_add(1))?.join("/"));
            }
        }
    }
    None
}

/// Detects when a scope explicitly selects an otherwise excluded pinned path.
fn commit_path_explicitly_selected(
    path: &str,
    scopes: &[String],
    all_paths: &BTreeSet<String>,
) -> bool {
    let excluded = commit_excluded_directory(path, all_paths);
    scopes
        .iter()
        .filter(|scope| scope.as_str() != ".")
        .any(|scope| {
            path_is_in_scope(path, scope)
                && excluded
                    .as_deref()
                    .is_none_or(|excluded| path_is_in_scope(scope, excluded))
        })
}

/// Checks repository-relative scope membership without filesystem aliases.
fn path_is_in_scopes(path: &str, scopes: &[String]) -> bool {
    scopes.iter().any(|scope| path_is_in_scope(path, scope))
}

/// Checks one normalized scope with an explicit root convention.
fn path_is_in_scope(path: &str, scope: &str) -> bool {
    scope == "."
        || path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|remainder| remainder.starts_with('/'))
}

/// Filters the live inventory to tests and helpers proved by exact changed lines.
fn apply_diff_selection(
    inventory: &mut Inventory,
    old: &Inventory,
    files: &[FileDiff],
    endpoints: DiffEndpoints<'_>,
) {
    let changed_files = files
        .iter()
        .map(|file| ChangedFileSelection {
            path: file.path().to_owned(),
            previous_path: file.previous_path().map(str::to_owned),
            old_changed_lines: file.old_changed_lines().to_vec(),
            new_changed_lines: file.new_changed_lines().to_vec(),
        })
        .collect::<Vec<_>>();
    let mut selected_tests = BTreeMap::<String, String>::new();
    let mut deleted_tests = Vec::new();
    let mut matched_survivors = BTreeSet::new();
    for file in &changed_files {
        let current_path = &file.path;
        let old_path = file.previous_path.as_deref().unwrap_or(current_path);
        for test in inventory
            .tests
            .iter()
            .filter(|test| test.path == *current_path)
            .filter(|test| path_is_in_scopes(&test.path, &inventory.scope_paths))
        {
            if overlaps_lines(test.line.get(), test.end_line, &file.new_changed_lines) {
                selected_tests
                    .entry(test.id.clone())
                    .or_insert_with(|| "head edit intersects the complete test".to_owned());
            }
        }
        for old_test in old
            .tests
            .iter()
            .filter(|test| test.path == old_path)
            .filter(|test| overlaps_lines(test.line.get(), test.end_line, &file.old_changed_lines))
        {
            let survivor = inventory
                .tests
                .iter()
                .filter(|test| {
                    test.path == *current_path
                        && test_structural_key(inventory, test)
                            == test_structural_key(old, old_test)
                        && !matched_survivors.contains(&test.id)
                })
                .min_by_key(|test| test.line.get().abs_diff(old_test.line.get()));
            if let Some(survivor) = survivor {
                matched_survivors.insert(survivor.id.clone());
                selected_tests
                    .entry(survivor.id.clone())
                    .and_modify(|reason| {
                        if !reason.contains("old-side") {
                            reason.push_str("; old-side edit intersects the surviving test");
                        }
                    })
                    .or_insert_with(|| "old-side edit intersects the surviving test".to_owned());
            } else {
                deleted_tests.push(DeletedTest {
                    name: old_test.name.clone(),
                    path: old_test.path.clone(),
                    line: old_test.line,
                    end_line: old_test.end_line,
                    reason: "old-side edit touched a test with no live head declaration".to_owned(),
                });
            }
        }
    }
    deleted_tests.sort_by(|left, right| {
        (&left.path, left.line, &left.name).cmp(&(&right.path, right.line, &right.name))
    });
    deleted_tests.dedup_by(|left, right| {
        left.path == right.path && left.line == right.line && left.name == right.name
    });

    let selected_ids = selected_tests.keys().cloned().collect::<BTreeSet<_>>();
    let mut selected_helpers = BTreeSet::new();
    for file in &changed_files {
        let old_path = file.previous_path.as_deref().unwrap_or(&file.path);
        if !path_is_in_scopes(&file.path, &inventory.scope_paths) {
            continue;
        }
        for assertion in inventory
            .assertions
            .iter()
            .filter(|assertion| assertion.path == file.path)
            .filter(|assertion| assertion.containing_test_id.is_none())
        {
            let has_caller_evidence = assertion.test_code
                || !assertion.calling_test_ids.is_empty()
                || !assertion.caller_evidence.is_empty();
            if (has_caller_evidence
                || assertion
                    .calling_test_ids
                    .iter()
                    .any(|id| selected_ids.contains(id)))
                && overlaps_lines(
                    assertion.owner_line.get(),
                    assertion.owner_end_line,
                    &file.new_changed_lines,
                )
            {
                selected_helpers.insert(assertion.id.clone());
            }
        }
        let old_helper_keys = old
            .assertions
            .iter()
            .filter(|assertion| assertion.path == old_path)
            .filter(|assertion| assertion.containing_test_id.is_none())
            .filter(|assertion| {
                overlaps_lines(
                    assertion.owner_line.get(),
                    assertion.owner_end_line,
                    &file.old_changed_lines,
                )
            })
            .filter_map(|assertion| helper_structural_key(old, assertion))
            .collect::<BTreeSet<_>>();
        for assertion in inventory
            .assertions
            .iter()
            .filter(|assertion| assertion.path == file.path)
            .filter(|assertion| assertion.containing_test_id.is_none())
        {
            let has_caller_evidence = assertion.test_code
                || !assertion.calling_test_ids.is_empty()
                || !assertion.caller_evidence.is_empty();
            if (has_caller_evidence
                || assertion
                    .calling_test_ids
                    .iter()
                    .any(|id| selected_ids.contains(id)))
                && helper_structural_key(inventory, assertion)
                    .is_some_and(|key| old_helper_keys.contains(&key))
            {
                selected_helpers.insert(assertion.id.clone());
            }
        }
    }

    inventory.assertions.retain(|assertion| {
        assertion
            .containing_test_id
            .as_deref()
            .is_some_and(|id| selected_ids.contains(id))
            || assertion
                .calling_test_ids
                .iter()
                .any(|id| selected_ids.contains(id))
            || selected_helpers.contains(&assertion.id)
    });
    // Retain all discovered test identities only when a selected helper assertion
    // can receive agent-confirmed indirect callers; otherwise keep only selected
    // tests and statically linked callers of selected assertions.
    let has_selected_helper = inventory
        .assertions
        .iter()
        .any(|assertion| assertion.containing_test_id.is_none());
    if !has_selected_helper {
        let mut retained_test_ids = selected_ids.clone();
        for assertion in &inventory.assertions {
            retained_test_ids.extend(assertion.calling_test_ids.iter().cloned());
        }
        inventory
            .tests
            .retain(|test| retained_test_ids.contains(&test.id));
    }
    for test in &mut inventory.tests {
        test.direct_assertion_ids.clear();
        test.shared_assertion_ids.clear();
    }
    for assertion in &inventory.assertions {
        if let Some(test_id) = assertion.containing_test_id.as_deref()
            && let Some(test) = inventory.tests.iter_mut().find(|test| test.id == test_id)
        {
            test.direct_assertion_ids.push(assertion.id.clone());
        }
        for test_id in &assertion.calling_test_ids {
            if let Some(test) = inventory.tests.iter_mut().find(|test| test.id == *test_id)
                && assertion.containing_test_id.as_deref() != Some(test_id.as_str())
            {
                test.shared_assertion_ids.push(assertion.id.clone());
            }
        }
    }
    let selected_test_ranges = inventory
        .tests
        .iter()
        .filter(|test| selected_ids.contains(&test.id))
        .map(|test| (test.path.as_str(), test.line.get(), test.end_line))
        .collect::<Vec<_>>();
    let selected_owner_ranges = inventory
        .assertions
        .iter()
        .map(|assertion| {
            (
                assertion.path.as_str(),
                assertion.owner_line.get(),
                assertion.owner_end_line,
            )
        })
        .collect::<Vec<_>>();
    inventory.diagnostics.retain(|diagnostic| {
        if diagnostic.line.is_none() {
            return true;
        }
        diagnostic.line.is_some_and(|line| {
            selected_test_ranges
                .iter()
                .chain(&selected_owner_ranges)
                .any(|(path, start, end)| {
                    *path == diagnostic.path && line >= *start && line <= *end
                })
        })
    });
    inventory.corrections.retain(|correction| {
        selected_test_ranges
            .iter()
            .chain(&selected_owner_ranges)
            .any(|(path, start, end)| {
                *path == correction.path
                    && correction.line.get() >= *start
                    && correction.end_line <= *end
            })
    });
    let selected_tests = inventory
        .tests
        .iter()
        .filter(|test| selected_ids.contains(&test.id))
        .map(|test| SelectedTest {
            id: test.id.clone(),
            name: test.name.clone(),
            path: test.path.clone(),
            line: test.line,
            end_line: test.end_line,
            reason: selected_tests
                .get(&test.id)
                .cloned()
                .unwrap_or_else(|| "selected by exact diff evidence".to_owned()),
        })
        .collect();
    inventory.selection = Some(DiffSelection {
        base_ref: endpoints.base_ref.map(str::to_owned),
        head_ref: endpoints.head_ref.map(str::to_owned),
        comparison: endpoints.comparison.to_owned(),
        base_revision: endpoints.base_revision.to_owned(),
        head_revision: endpoints.head_revision.to_owned(),
        changed_files,
        selected_tests,
        deleted_tests,
    });
}

/// Matches exact edited lines against one complete source owner.
fn overlaps_lines(start: usize, end: usize, lines: &[u32]) -> bool {
    lines
        .iter()
        .any(|line| usize::try_from(*line).is_ok_and(|line| line >= start && line <= end))
}

/// Keys a test by declaration and structural owner instead of a non-unique name.
fn test_structural_key(inventory: &Inventory, test: &TestCase) -> String {
    source_owner_key(
        inventory,
        &test.path,
        test.line.get(),
        &test.name,
        test.end_line,
        &test.kind,
    )
}

/// Keys an edited helper assertion by its declaration and structural owner.
fn helper_structural_key(inventory: &Inventory, assertion: &AssertionSite) -> Option<String> {
    assertion.helper_name.as_deref().map(|name| {
        source_owner_key(
            inventory,
            &assertion.path,
            assertion.owner_line.get(),
            name,
            assertion.owner_end_line,
            &assertion.kind,
        )
    })
}

/// Builds line-stable old/new identity from enclosing types and the declaration.
fn source_owner_key(
    inventory: &Inventory,
    path: &str,
    start: usize,
    name: &str,
    end: usize,
    kind: &str,
) -> String {
    let Some(file) = inventory.files.iter().find(|file| file.path == path) else {
        return format!("{path}:{kind}:{name}:{start}-{end}");
    };
    let Some(source) = file.source.as_deref() else {
        return format!("{path}:{kind}:{name}:{start}-{end}");
    };
    let lines = source.lines().collect::<Vec<_>>();
    let declaration = declaration_lines(&lines, start, end, name);
    let owners = structural_owners(&lines, &file.language, start);
    format!("{owners}:{kind}:{name}:{declaration}")
}

/// Captures a normalized declaration without line-number dependence.
fn declaration_lines(lines: &[&str], start: usize, end: usize, name: &str) -> String {
    let start = start.saturating_sub(1);
    let end = end.min(lines.len());
    let mut declaration = Vec::new();
    for line in lines
        .get(start..end)
        .unwrap_or_default()
        .iter()
        .skip_while(|line| {
            let trimmed = line.trim_start();
            !trimmed.contains(name)
                && !trimmed.starts_with("def ")
                && !trimmed.starts_with("async def ")
        })
    {
        if line.trim_start().starts_with('#') {
            break;
        }
        let normalized = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some((prefix, _)) = normalized.split_once('{') {
            declaration.push(prefix.trim_end().to_owned());
            break;
        }
        declaration.push(normalized);
        if declaration.last().is_some_and(|line| line.ends_with(':')) {
            break;
        }
    }
    declaration.join(" ")
}

/// Names enclosing structural declarations that contain a source owner.
fn structural_owners(lines: &[&str], language: &str, line: usize) -> String {
    let mut owners = Vec::new();
    for (index, source) in lines.iter().enumerate().take(line.saturating_sub(1)) {
        let trimmed = source.trim();
        let name = structural_name(trimmed);
        let Some(name) = name else {
            continue;
        };
        if structural_declaration_is_out_of_line(source) {
            continue;
        }
        let end = heuristic_owner_end(language, lines, index);
        if end >= line {
            owners.push(name);
        }
    }
    owners.join("::")
}

/// Rejects declarations whose semicolon terminates their syntactic owner.
fn structural_declaration_is_out_of_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed
        .strip_prefix("mod ")
        .is_some_and(|rest| rest.contains(';') && !rest.contains('{'))
}

/// Extracts a conservative class, module, namespace, impl, or struct name.
fn structural_name(line: &str) -> Option<String> {
    for marker in [
        "public class ",
        "internal class ",
        "private class ",
        "class ",
        "struct ",
        "interface ",
        "record ",
        "namespace ",
        "mod ",
        "impl ",
    ] {
        if let Some(rest) = line.split_once(marker).map(|(_, rest)| rest.trim()) {
            let name = rest
                .split([' ', '{', ':', '(', '<'])
                .next()
                .filter(|name| !name.is_empty())?;
            return Some(name.to_owned());
        }
    }
    None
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
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Cannot access scope '{}'", requested.display()),
                error,
            )
        })?;
        if !canonical.starts_with(repository_root) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Scope '{}' is outside the repository", requested.display()),
            ));
        }
        if canonical
            .strip_prefix(repository_root)
            .is_ok_and(|relative| relative.iter().any(|component| component == ".git"))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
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
            ss_ai_runtime::ErrorKind::InvalidState,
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
    public_rust_file: bool,
) {
    let ranges = evidence_ranges(lines, language, public_rust_file);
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
/// Records the first reachability observation needed to bind later indexing.
enum RustReachabilityRead {
    /// No source bytes existed for this candidate during reachability analysis.
    Missing,
    /// Reachability analysis observed these exact source bytes, including non-UTF-8 bytes.
    Digest {
        /// Binds the later indexing read to the first-pass byte sequence.
        sha256: String,
        /// Records whether the pinned bytes can enter the UTF-8 parsing path.
        text: bool,
    },
}

/// Resolves crate roots and directly declared public child modules conservatively.
fn public_rust_files(
    file_paths: &[String],
    read_file: &mut impl FnMut(&str) -> io::Result<Option<Vec<u8>>>,
) -> Result<(BTreeSet<String>, BTreeMap<String, RustReachabilityRead>), AppError> {
    let paths = file_paths
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut reads = BTreeMap::new();
    let mut result = BTreeSet::new();
    for manifest in paths
        .iter()
        .copied()
        .filter(|path| *path == "Cargo.toml" || path.ends_with("/Cargo.toml"))
    {
        let bytes = read_file(manifest).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::StaleState,
                format!("Cannot read Cargo manifest '{manifest}'"),
                error,
            )
        })?;
        let Some(bytes) = bytes else {
            reads.insert(manifest.to_owned(), RustReachabilityRead::Missing);
            continue;
        };
        reads.insert(
            manifest.to_owned(),
            RustReachabilityRead::Digest {
                sha256: digest(&bytes),
                text: from_utf8(&bytes).is_ok(),
            },
        );
        let Ok(source) = from_utf8(&bytes) else {
            continue;
        };
        let target = cargo_library_target(manifest, source);
        if let Some(target) = target
            && paths.contains(target.as_str())
        {
            result.insert(target);
        }
    }
    // When no root Cargo.toml exists (such as minimal non-Cargo layouts),
    // treat a top-level `src/lib.rs` as a library crate root, but never `src/main.rs`.
    if !paths.contains("Cargo.toml") && paths.contains("src/lib.rs") {
        result.insert("src/lib.rs".to_owned());
    }
    let crate_roots = result.clone();
    let mut queue = result.iter().cloned().collect::<Vec<_>>();
    while let Some(path) = queue.pop() {
        // `Ok(None)` means the scanner safely treated the source as unavailable.
        // An I/O error instead prevents establishing the reachability property,
        // so it is fatal even though no source change has been inferred yet.
        let bytes = read_file(&path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::StaleState,
                format!("Cannot read Rust reachability root '{path}'"),
                error,
            )
        })?;
        let Some(bytes) = bytes else {
            reads.insert(path, RustReachabilityRead::Missing);
            continue;
        };
        // Every byte sequence is pinned before parsing so a later byte-level
        // transition cannot turn a skipped source into new reachability facts.
        reads.insert(
            path.clone(),
            RustReachabilityRead::Digest {
                sha256: digest(&bytes),
                text: from_utf8(&bytes).is_ok(),
            },
        );
        let Ok(source) = from_utf8(&bytes) else {
            continue;
        };
        let Ok(file) = parse_file(source) else {
            continue;
        };
        if item_is_test_only(&file.attrs) {
            result.remove(&path);
            continue;
        }
        let path = Path::new(&path);
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let module_parent = if crate_roots.contains(path.to_string_lossy().as_ref())
            || path
                .file_name()
                .is_some_and(|name| matches!(name.to_str(), Some("lib.rs" | "mod.rs")))
        {
            parent.to_owned()
        } else {
            parent.join(path.file_stem().and_then(OsStr::to_str).unwrap_or_default())
        };
        for item in file.items {
            let Item::Mod(module) = item else {
                continue;
            };
            if !matches!(module.vis, Visibility::Public(_))
                || module.content.is_some()
                || item_is_test_only(&module.attrs)
            {
                continue;
            }
            if module.attrs.iter().any(module_has_path_override) {
                continue;
            }
            let name = module.ident.to_string();
            for candidate in [
                module_parent
                    .join(format!("{name}.rs"))
                    .to_string_lossy()
                    .replace('\\', "/"),
                module_parent
                    .join(&name)
                    .join("mod.rs")
                    .to_string_lossy()
                    .replace('\\', "/"),
            ] {
                if paths.contains(candidate.as_str()) && result.insert(candidate.clone()) {
                    queue.push(candidate);
                }
            }
        }
    }
    Ok((result, reads))
}

/// Identifies attributes that make an item absent from non-test builds.
fn item_is_test_only(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        if attribute.path().is_ident("cfg") {
            return attribute
                .parse_args::<Meta>()
                .is_ok_and(|meta| cfg_is_test_only(&meta));
        }
        attribute.path().is_ident("cfg_attr") && cfg_attr_is_test_only(&attribute.meta)
    })
}

/// Recognizes cfg expressions that can only select test builds.
fn cfg_is_test_only(meta: &Meta) -> bool {
    if matches!(meta, Meta::Path(path) if path.is_ident("test")) {
        return true;
    }
    let Meta::List(list) = meta else {
        return false;
    };
    let Ok(conditions) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
    else {
        return false;
    };
    if list.path.is_ident("all") {
        conditions.iter().any(cfg_is_test_only)
    } else if list.path.is_ident("any") {
        !conditions.is_empty() && conditions.iter().all(cfg_is_test_only)
    } else {
        false
    }
}

/// Recognizes an unconditional `cfg_attr` whose payload contains a test-only gate.
fn cfg_attr_is_test_only(meta: &Meta) -> bool {
    let Meta::List(list) = meta else {
        return false;
    };
    if !list.path.is_ident("cfg_attr") {
        return false;
    }
    let Ok(arguments) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
    else {
        return false;
    };
    let arguments = arguments.iter().collect::<Vec<_>>();
    let Some((condition, payload)) = arguments.split_first() else {
        return false;
    };
    let Meta::List(all) = condition else {
        return false;
    };
    if !all.path.is_ident("all")
        || !all
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|conditions| conditions.is_empty())
    {
        return false;
    }
    payload.iter().any(|meta| match meta {
        Meta::List(list) if list.path.is_ident("cfg") => list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|conditions| conditions.iter().any(cfg_is_test_only)),
        Meta::List(list) if list.path.is_ident("cfg_attr") => cfg_attr_is_test_only(meta),
        _ => false,
    })
}

/// Returns the explicit test gate attached to a concrete syntax item.
fn item_test_only(item: &Item) -> bool {
    match item {
        Item::Const(item) => item_is_test_only(&item.attrs),
        Item::Enum(item) => item_is_test_only(&item.attrs),
        Item::ExternCrate(item) => item_is_test_only(&item.attrs),
        Item::Fn(item) => item_is_test_only(&item.attrs),
        Item::ForeignMod(item) => item_is_test_only(&item.attrs),
        Item::Impl(item) => item_is_test_only(&item.attrs),
        Item::Macro(item) => item_is_test_only(&item.attrs),
        Item::Mod(item) => item_is_test_only(&item.attrs),
        Item::Static(item) => item_is_test_only(&item.attrs),
        Item::Struct(item) => item_is_test_only(&item.attrs),
        Item::Trait(item) => item_is_test_only(&item.attrs),
        Item::TraitAlias(item) => item_is_test_only(&item.attrs),
        Item::Type(item) => item_is_test_only(&item.attrs),
        Item::Union(item) => item_is_test_only(&item.attrs),
        Item::Use(item) => item_is_test_only(&item.attrs),
        _ => false,
    }
}

/// Rejects direct and conditional path overrides from default module resolution.
fn module_has_path_override(attribute: &Attribute) -> bool {
    attribute.path().is_ident("path")
        || attribute.path().is_ident("cfg_attr") && cfg_attr_has_path_override(&attribute.meta)
}

/// Recursively inspects `cfg_attr` payloads while ignoring conditions and other attributes.
fn cfg_attr_has_path_override(meta: &Meta) -> bool {
    let Meta::List(list) = meta else {
        return false;
    };
    list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .is_ok_and(|arguments| {
            arguments.iter().skip(1).any(|meta| match meta {
                Meta::Path(path) => path.is_ident("path"),
                Meta::NameValue(value) => value.path.is_ident("path"),
                Meta::List(list) if list.path.is_ident("path") => true,
                Meta::List(list) if list.path.is_ident("cfg_attr") => {
                    cfg_attr_has_path_override(meta)
                }
                _ => false,
            })
        })
}

/// Resolves the one library target selected by a Cargo manifest.
fn cargo_library_target(manifest: &str, source: &str) -> Option<String> {
    let mut section = "";
    let mut autolib = true;
    let mut explicit_path = None;
    for raw_line in source.lines() {
        let line = raw_line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line.trim_start_matches('[').trim_end_matches(']');
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if section == "package" && key == "autolib" {
            autolib = value != "false";
        } else if section == "lib" && key == "path" {
            explicit_path = parse_toml_string(value);
        }
    }
    let root = manifest.strip_suffix("Cargo.toml").unwrap_or_default();
    if let Some(path) = explicit_path {
        normalize_repository_path(&format!("{root}{path}"))
    } else if autolib {
        normalize_repository_path(&format!("{root}src/lib.rs"))
    } else {
        None
    }
}

/// Parses the basic and literal TOML string forms accepted for Cargo paths.
fn parse_toml_string(value: &str) -> Option<String> {
    if let Some(value) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        Some(value.replace("\\\"", "\"").replace("\\\\", "\\"))
    } else {
        value
            .strip_prefix('\'')
            .and_then(|value| value.strip_suffix('\''))
            .map(str::to_owned)
    }
}

/// Normalizes manifest target paths without allowing a target outside the repository.
fn normalize_repository_path(path: &str) -> Option<String> {
    let mut components = Vec::new();
    let normalized = path.replace('\\', "/");
    for component in normalized.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop()?;
            }
            component => components.push(component),
        }
    }
    (!components.is_empty()).then(|| components.join("/"))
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
fn evidence_ranges(lines: &[&str], language: &str, public_rust_file: bool) -> Vec<EvidenceRange> {
    let mut ranges = Vec::new();
    let rust_file = (language == "rust").then(|| {
        let source = lines.join("\n");
        parse_file(&source).ok()
    });
    let rust_file = rust_file.flatten();
    let public_rust_items = rust_file
        .as_ref()
        .map(|file| public_rust_item_lines(&file.items, public_rust_file, &file.attrs));
    let test_only_rust_items = rust_file
        .as_ref()
        .map(|file| test_only_rust_item_lines(&file.items, item_is_test_only(&file.attrs)));
    let rust_modules = rust_file
        .as_ref()
        .map(|file| rust_module_doc_lines(file, public_rust_file));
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
            let declaration = lines
                .iter()
                .skip(end)
                .take(12)
                .enumerate()
                .find(|(_, line)| {
                    let line = line.trim();
                    !line.is_empty()
                        && !line.starts_with('#')
                        && !line.starts_with("///")
                        && !line.starts_with("//!")
                })
                .map(|(offset, line)| (end.saturating_add(offset.saturating_add(1)), line));
            let owner = declaration
                .map(|(_, line)| line.trim())
                .map_or_else(|| "module documentation".to_owned(), path_owner);
            rust_doc_ranges(
                lines,
                index,
                end,
                RustDocOwner {
                    owner: &owner,
                    module_doc: trimmed.starts_with("//!"),
                    public_owner: declaration.is_some_and(|(line, _)| {
                        public_rust_items
                            .as_ref()
                            .is_some_and(|items| items.contains(&line))
                    }),
                    test_only_owner: declaration.is_some_and(|(line, _)| {
                        test_only_rust_items
                            .as_ref()
                            .is_some_and(|items| items.contains(&line))
                    }),
                    module_reachability: (index.saturating_add(1)..=end)
                        .find_map(|line| {
                            let items = rust_modules.as_ref()?;
                            items.get(&line)
                        })
                        .copied()
                        .unwrap_or(RustModuleReachability::Unresolved),
                },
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

/// Represents the one external-reachability outcome of module documentation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RustModuleReachability {
    Public,
    Private,
    Unresolved,
}

/// Carries owner identity and independent item and module reachability evidence.
#[derive(Clone, Copy)]
struct RustDocOwner<'a> {
    /// Display identity used for ownership and receiver-level example classification.
    owner: &'a str,
    /// Distinguishes inner module prose from outer item prose.
    module_doc: bool,
    /// Identifies items established as externally reachable.
    public_owner: bool,
    /// Prevents a test-gated declaration's spelling from implying public authority.
    test_only_owner: bool,
    /// Module reachability remains unresolved unless the collectors establish it.
    module_reachability: RustModuleReachability,
}

/// Splits rustdoc prose from fenced examples while retaining complete paragraphs.
fn rust_doc_ranges(
    lines: &[&str],
    start: usize,
    end: usize,
    owner: RustDocOwner<'_>,
    ranges: &mut Vec<EvidenceRange>,
) {
    let RustDocOwner {
        owner,
        module_doc,
        public_owner,
        test_only_owner,
        module_reachability,
    } = owner;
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
        let source_role = if example
            && !test_only_owner
            && ((module_doc && matches!(module_reachability, RustModuleReachability::Public))
                || (!module_doc && public_owner))
        {
            "rustPublicExample"
        } else if example {
            "rustExample"
        } else if module_doc {
            match module_reachability {
                RustModuleReachability::Public => "rustModuleDoc",
                RustModuleReachability::Private => "rustPrivateModuleDoc",
                RustModuleReachability::Unresolved => "rustReachabilityUnresolvedDoc",
            }
        } else if public_owner && !test_only_owner {
            "rustPublicItemDoc"
        } else if !test_only_owner
            && (owner.trim_start().starts_with("pub trait")
                || owner.trim_start().starts_with("trait "))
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

/// Resolves rustdoc owners inherited by structurally reachable declarations.
fn public_rust_item_lines(
    items: &[Item],
    public_file: bool,
    file_attributes: &[Attribute],
) -> BTreeSet<usize> {
    #[expect(
        clippy::cognitive_complexity,
        reason = "The visitor mirrors distinct Rust item variants so public reachability stays explicit."
    )]
    fn collect(
        items: &[Item],
        reachable: bool,
        exported_names: &BTreeSet<String>,
        test_only: bool,
        result: &mut BTreeSet<usize>,
    ) {
        if test_only {
            return;
        }
        let public_types = items
            .iter()
            .filter(|item| !item_test_only(item))
            .filter_map(|item| match item {
                Item::Enum(item)
                    if matches!(item.vis, Visibility::Public(_))
                        && (reachable || exported_names.contains(&item.ident.to_string())) =>
                {
                    Some(item.ident.to_string())
                }
                Item::Struct(item)
                    if matches!(item.vis, Visibility::Public(_))
                        && (reachable || exported_names.contains(&item.ident.to_string())) =>
                {
                    Some(item.ident.to_string())
                }
                Item::Trait(item)
                    if matches!(item.vis, Visibility::Public(_))
                        && (reachable || exported_names.contains(&item.ident.to_string())) =>
                {
                    Some(item.ident.to_string())
                }
                Item::Type(item)
                    if matches!(item.vis, Visibility::Public(_))
                        && (reachable || exported_names.contains(&item.ident.to_string())) =>
                {
                    Some(item.ident.to_string())
                }
                Item::Union(item)
                    if matches!(item.vis, Visibility::Public(_))
                        && (reachable || exported_names.contains(&item.ident.to_string())) =>
                {
                    Some(item.ident.to_string())
                }
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        for item in items {
            let test_only = item_test_only(item);
            if test_only {
                continue;
            }
            match item {
                Item::Mod(item) if reachable && matches!(item.vis, Visibility::Public(_)) => {
                    result.insert(item.ident.span().start().line);
                    if let Some((_, children)) = &item.content {
                        collect(children, true, &BTreeSet::new(), false, result);
                    }
                }
                Item::Mod(item) if reachable && !matches!(item.vis, Visibility::Public(_)) => {
                    if let Some((_, children)) = &item.content {
                        let exports = public_reexports(items, &item.ident.to_string());
                        collect(children, false, &exports, false, result);
                    }
                }
                Item::Const(item) if reachable && matches!(item.vis, Visibility::Public(_)) => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Enum(item)
                    if reachable && matches!(item.vis, Visibility::Public(_))
                        || exported_names.contains(&item.ident.to_string()) =>
                {
                    collect_enum_lines(item, result);
                }
                Item::Impl(item)
                    if item.trait_.is_none()
                        && is_public_self_type(&item.self_ty, &public_types) =>
                {
                    for item in &item.items {
                        if let ImplItem::Fn(function) = item
                            && !item_is_test_only(&function.attrs)
                            && matches!(function.vis, Visibility::Public(_))
                        {
                            result.insert(function.sig.ident.span().start().line);
                        }
                    }
                }
                Item::Static(item) if reachable && matches!(item.vis, Visibility::Public(_)) => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Struct(item)
                    if reachable && matches!(item.vis, Visibility::Public(_))
                        || exported_names.contains(&item.ident.to_string()) =>
                {
                    collect_struct_lines(item, result);
                }
                Item::Type(item) if reachable && matches!(item.vis, Visibility::Public(_)) => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Union(item) if reachable && matches!(item.vis, Visibility::Public(_)) => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Trait(trait_) if reachable && matches!(trait_.vis, Visibility::Public(_)) => {
                    result.insert(trait_.ident.span().start().line);
                    for item in &trait_.items {
                        if let TraitItem::Fn(function) = item
                            && !item_is_test_only(&function.attrs)
                        {
                            result.insert(function.sig.ident.span().start().line);
                        }
                    }
                }
                Item::Fn(item)
                    if reachable && matches!(item.vis, Visibility::Public(_))
                        || exported_names.contains(&item.sig.ident.to_string()) =>
                {
                    result.insert(item.sig.ident.span().start().line);
                }
                _ => {}
            }
        }
    }

    fn collect_struct_lines(item: &ItemStruct, result: &mut BTreeSet<usize>) {
        result.insert(item.ident.span().start().line);
        for field in &item.fields {
            if matches!(field.vis, Visibility::Public(_)) && !item_is_test_only(&field.attrs) {
                result.insert(field.ident.as_ref().map_or_else(
                    || item.ident.span().start().line,
                    |ident| ident.span().start().line,
                ));
            }
        }
    }

    fn collect_enum_lines(item: &ItemEnum, result: &mut BTreeSet<usize>) {
        result.insert(item.ident.span().start().line);
        for variant in &item.variants {
            if item_is_test_only(&variant.attrs) {
                continue;
            }
            result.insert(variant.ident.span().start().line);
            for field in &variant.fields {
                if !item_is_test_only(&field.attrs) {
                    result.insert(field.ident.as_ref().map_or_else(
                        || variant.ident.span().start().line,
                        |ident| ident.span().start().line,
                    ));
                }
            }
        }
    }

    /// Resolves explicitly named exports from an inline private module.
    fn public_reexports(items: &[Item], module: &str) -> BTreeSet<String> {
        let mut result = BTreeSet::new();
        for item in items {
            let Item::Use(use_) = item else {
                continue;
            };
            if !matches!(use_.vis, Visibility::Public(_)) || item_is_test_only(&use_.attrs) {
                continue;
            }
            collect_reexport_names(&use_.tree, module, &mut result);
        }
        result
    }

    fn collect_reexport_names(tree: &UseTree, module: &str, result: &mut BTreeSet<String>) {
        match tree {
            UseTree::Path(path) if path.ident == module => {
                collect_reexport_leaf_names(&path.tree, result);
            }
            UseTree::Group(group) => {
                for tree in &group.items {
                    collect_reexport_names(tree, module, result);
                }
            }
            _ => {}
        }
    }

    fn collect_reexport_leaf_names(tree: &UseTree, result: &mut BTreeSet<String>) {
        match tree {
            UseTree::Name(name) => {
                result.insert(name.ident.to_string());
            }
            UseTree::Rename(rename) => {
                result.insert(rename.ident.to_string());
            }
            UseTree::Group(group) => {
                for tree in &group.items {
                    collect_reexport_leaf_names(tree, result);
                }
            }
            // Nested exports need complete path resolution, which this conservative
            // inline-module pass intentionally does not infer.
            UseTree::Path(_) | UseTree::Glob(_) => {}
        }
    }
    let mut result = BTreeSet::new();
    collect(
        items,
        public_file,
        &BTreeSet::new(),
        item_is_test_only(file_attributes),
        &mut result,
    );
    result
}

/// Collects declarations whose direct or inherited gate excludes them from normal builds.
fn test_only_rust_item_lines(items: &[Item], file_test_only: bool) -> BTreeSet<usize> {
    #[expect(
        clippy::cognitive_complexity,
        reason = "Syn item variants encode distinct test-only inheritance rules in one recursive traversal"
    )]
    fn collect(items: &[Item], ancestor_test_only: bool, result: &mut BTreeSet<usize>) {
        for item in items {
            let test_only = ancestor_test_only || item_test_only(item);
            match item {
                Item::Const(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Enum(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                    for variant in &item.variants {
                        result.insert(variant.ident.span().start().line);
                        for field in &variant.fields {
                            result.insert(field.ident.as_ref().map_or_else(
                                || variant.ident.span().start().line,
                                |ident| ident.span().start().line,
                            ));
                        }
                    }
                }
                Item::Fn(item) if test_only => {
                    result.insert(item.sig.ident.span().start().line);
                }
                Item::Impl(item) => {
                    for item in &item.items {
                        if let ImplItem::Fn(function) = item
                            && (test_only || item_is_test_only(&function.attrs))
                        {
                            result.insert(function.sig.ident.span().start().line);
                        }
                    }
                }
                Item::Mod(item) => {
                    if test_only {
                        result.insert(item.ident.span().start().line);
                    }
                    if let Some((_, children)) = &item.content {
                        collect(children, test_only, result);
                    }
                }
                Item::Static(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Struct(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                    for field in &item.fields {
                        result.insert(field.ident.as_ref().map_or_else(
                            || item.ident.span().start().line,
                            |ident| ident.span().start().line,
                        ));
                    }
                }
                Item::Struct(item) => {
                    for field in &item.fields {
                        if item_is_test_only(&field.attrs) {
                            result.insert(field.ident.as_ref().map_or_else(
                                || item.ident.span().start().line,
                                |ident| ident.span().start().line,
                            ));
                        }
                    }
                }
                Item::Enum(item) => {
                    for variant in &item.variants {
                        if item_is_test_only(&variant.attrs) {
                            result.insert(variant.ident.span().start().line);
                            for field in &variant.fields {
                                result.insert(field.ident.as_ref().map_or_else(
                                    || variant.ident.span().start().line,
                                    |ident| ident.span().start().line,
                                ));
                            }
                            continue;
                        }
                        for field in &variant.fields {
                            if item_is_test_only(&field.attrs) {
                                result.insert(field.ident.as_ref().map_or_else(
                                    || variant.ident.span().start().line,
                                    |ident| ident.span().start().line,
                                ));
                            }
                        }
                    }
                }
                Item::Trait(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                    for item in &item.items {
                        if let TraitItem::Fn(function) = item {
                            result.insert(function.sig.ident.span().start().line);
                        }
                    }
                }
                Item::Type(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                }
                Item::Union(item) if test_only => {
                    result.insert(item.ident.span().start().line);
                }
                _ => {}
            }
        }
    }

    let mut result = BTreeSet::new();
    collect(items, file_test_only, &mut result);
    result
}

/// Identifies an inherent method receiver whose type was exported in the same module.
fn is_public_self_type(ty: &Type, public_types: &BTreeSet<String>) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    path.path.segments.len() == 1
        && path
            .path
            .segments
            .first()
            .is_some_and(|segment| public_types.contains(&segment.ident.to_string()))
}

/// Partitions module documentation by one reachability traversal.
fn rust_module_doc_lines(
    file: &SynFile,
    public_file: bool,
) -> BTreeMap<usize, RustModuleReachability> {
    fn collect(
        items: &[Item],
        parent_state: RustModuleReachability,
        result: &mut BTreeMap<usize, RustModuleReachability>,
    ) {
        for item in items {
            let Item::Mod(module) = item else {
                continue;
            };
            let state = if !matches!(module.vis, Visibility::Public(_))
                || item_test_only(item)
                || parent_state == RustModuleReachability::Private
            {
                RustModuleReachability::Private
            } else if parent_state == RustModuleReachability::Public {
                RustModuleReachability::Public
            } else {
                RustModuleReachability::Unresolved
            };
            for attribute in &module.attrs {
                if matches!(attribute.style, AttrStyle::Inner(_))
                    && state != RustModuleReachability::Unresolved
                {
                    result.insert(attribute.span().start().line, state);
                }
            }
            if let Some((_, children)) = &module.content {
                collect(children, state, result);
            }
        }
    }
    let mut result = BTreeMap::new();
    let root_state = if item_is_test_only(&file.attrs) {
        RustModuleReachability::Private
    } else if public_file {
        RustModuleReachability::Public
    } else {
        RustModuleReachability::Unresolved
    };
    if root_state != RustModuleReachability::Unresolved {
        for attribute in &file.attrs {
            if matches!(attribute.style, AttrStyle::Inner(_)) {
                result.insert(attribute.span().start().line, root_state);
            }
        }
    }
    collect(&file.items, root_state, &mut result);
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
fn attach_assertions(
    tests: &mut [TestCase],
    assertions: &mut Vec<AssertionSite>,
    defer_unlinked_helpers: bool,
) {
    // Test-owned callbacks remain visible even without a resolvable caller.
    assertions.retain(|assertion| {
        assertion.test_code
            || assertion.containing_test_id.is_some()
            || !assertion.calling_test_ids.is_empty()
            || !assertion.unresolved_caller_candidates.is_empty()
            || (defer_unlinked_helpers && assertion.helper_name.is_some())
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
                ss_ai_runtime::ErrorKind::StaleState,
                format!(
                    "Cannot reread audited file '{}' before publication",
                    file.path
                ),
                error,
            )
        })?;
        if bytes.is_none_or(|bytes| digest(&bytes) != file.sha256) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleState,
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::inventory_from_paths;
    use crate::model::RevisionKind;

    #[test]
    fn reachability_reads_are_bound_to_indexed_bytes() {
        let reads = Cell::new(0_usize);
        let result = inventory_from_paths(
            Path::new("repository"),
            "unversioned",
            RevisionKind::Unversioned,
            &[],
            &BTreeSet::from(["Cargo.toml".to_owned(), "src/lib.rs".to_owned()]),
            &BTreeSet::new(),
            Vec::new(),
            false,
            false,
            true,
            true,
            |path| {
                let read = reads.replace(reads.get().saturating_add(1));
                if path == "Cargo.toml" {
                    Ok(Some(b"[package]\nname = \"fixture\"\n".to_vec()))
                } else if path == "src/lib.rs" && read <= 1 {
                    Ok(Some(b"pub mod api;\n".to_vec()))
                } else if path == "src/lib.rs" {
                    Ok(Some(b"mod api;\n".to_vec()))
                } else {
                    Ok(Some(Vec::new()))
                }
            },
        );
        let Err(error) = result else {
            panic!("Changing source must invalidate reachability");
        };
        assert!(
            error
                .to_string()
                .contains("between reachability analysis and indexing"),
            "{error}"
        );
    }

    #[test]
    fn missing_reachability_source_is_not_silently_skipped() {
        let reads = Cell::new(0_usize);
        let result = inventory_from_paths(
            Path::new("repository"),
            "unversioned",
            RevisionKind::Unversioned,
            &[],
            &BTreeSet::from(["Cargo.toml".to_owned(), "src/lib.rs".to_owned()]),
            &BTreeSet::new(),
            Vec::new(),
            false,
            false,
            true,
            true,
            |path| {
                let read = reads.replace(reads.get().saturating_add(1));
                if path == "Cargo.toml" {
                    Ok(Some(b"[package]\nname = \"fixture\"\n".to_vec()))
                } else if path == "src/lib.rs" && read <= 1 {
                    Ok(Some(b"pub mod api;\n".to_vec()))
                } else {
                    Ok(None)
                }
            },
        );
        let Err(error) = result else {
            panic!("Missing reachability source must invalidate the inventory");
        };
        assert!(
            error
                .to_string()
                .contains("Reachability source disappeared"),
            "{error}"
        );
    }

    #[test]
    fn reachability_rejects_source_that_appears_after_a_skip() {
        let reads = Cell::new(0_usize);
        let result = inventory_from_paths(
            Path::new("repository"),
            "unversioned",
            RevisionKind::Unversioned,
            &[],
            &BTreeSet::from(["Cargo.toml".to_owned(), "src/lib.rs".to_owned()]),
            &BTreeSet::new(),
            Vec::new(),
            false,
            false,
            true,
            true,
            |path| {
                let read = reads.replace(reads.get().saturating_add(1));
                if path == "Cargo.toml" {
                    Ok(Some(b"[package]\nname = \"fixture\"\n".to_vec()))
                } else if path == "src/lib.rs" && read <= 1 {
                    Ok(None)
                } else {
                    Ok(Some(b"pub mod api;\n".to_vec()))
                }
            },
        );
        let Err(error) = result else {
            panic!("A newly available source must invalidate reachability");
        };
        assert!(
            error
                .to_string()
                .contains("became available before indexing"),
            "{error}"
        );
    }

    #[test]
    fn bounded_rustdoc_authority_classification_uses_reachability_reads() {
        for seed in 0_u8..24 {
            let depth = seed % 3;
            let visibility = if seed % 2 == 0 { "pub " } else { "" };
            let cfg = if seed % 5 == 0 { "#[cfg(test)]\n" } else { "" };
            let fence = if seed % 3 == 0 {
                "/// ```\n/// assert!(true);\n/// ```\n"
            } else {
                "/// generated contract.\n"
            };
            let item = format!("{cfg}{fence}{visibility}fn generated() {{}}");
            let source = match depth {
                0 => item,
                1 => format!("pub mod generated {{\n{item}\n}}"),
                _ => format!("mod generated {{\n    pub mod inner {{\n{item}\n    }}\n}}"),
            };
            let reads = Cell::new(0_usize);
            let (_, entries) = inventory_from_paths(
                Path::new("repository"),
                "unversioned",
                RevisionKind::Unversioned,
                &[],
                &BTreeSet::from(["Cargo.toml".to_owned(), "src/lib.rs".to_owned()]),
                &BTreeSet::new(),
                Vec::new(),
                false,
                false,
                true,
                true,
                |path| {
                    reads.set(reads.get().saturating_add(1));
                    (path == "Cargo.toml")
                        .then(|| b"[package]\nname = \"fixture\"\n".to_vec())
                        .or_else(|| (path == "src/lib.rs").then(|| source.as_bytes().to_vec()))
                        .map_or(Ok(None), |bytes| Ok(Some(bytes)))
                },
            )
            .unwrap();
            assert!(
                reads.get() >= 3,
                "generated case must pass through both reads"
            );
            let expected = if cfg.is_empty() && visibility == "pub " && depth != 2 {
                if seed % 3 == 0 {
                    "rustPublicExample"
                } else {
                    "rustPublicItemDoc"
                }
            } else if seed % 3 == 0 {
                "rustExample"
            } else {
                "rustItemDoc"
            };
            assert!(
                entries.iter().any(|entry| entry.source_role == expected
                    && entry.text.contains("assert!(true)")
                    || entry.source_role == expected && entry.text.contains("generated contract")),
                "seed {seed} did not retain expected role {expected}"
            );
        }
    }
}

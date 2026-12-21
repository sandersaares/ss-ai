//! Immutable focus-area source indexing and reference discovery.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "Offsets and line counters are bounded by the loaded source bytes"
)]
#![allow(
    clippy::indexing_slicing,
    reason = "Parsers use checked character boundaries and bounded collection positions"
)]
#![allow(
    clippy::string_slice,
    reason = "Every slice offset is derived from a checked character boundary"
)]
#![allow(
    clippy::cast_possible_truncation,
    reason = "All persisted byte offsets originate from the current allocation length"
)]
#![allow(
    clippy::map_err_ignore,
    reason = "Integer conversion failures all violate the same offset contract"
)]
#![allow(
    clippy::naive_bytecount,
    reason = "The line-count path is bounded and an extra dependency would not simplify it"
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Debug;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, caused_by, fail, read_bytes};

use crate::instruction_sources::{
    InstructionSourceMode, InstructionSourceRoot, InstructionSourceSnapshot,
};

/// The persisted source-index schema version.
pub const FOCUS_AREA_INDEX_SCHEMA_VERSION: u32 = 1;
/// The traversal target cap selected for bounded coordinator prompts.
pub const DEFAULT_MAX_DOCUMENTS: usize = 256;
/// The traversal depth cap selected to contain cyclic or deeply nested references.
pub const DEFAULT_MAX_DEPTH: usize = 12;

/// Bounds deterministic source traversal before normative classification.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct IndexLimits {
    /// Maximum number of direct and imported documents in the index.
    pub max_documents: usize,
    /// Maximum number of document hops from a direct source.
    pub max_depth: usize,
}

impl Default for IndexLimits {
    fn default() -> Self {
        Self {
            max_documents: DEFAULT_MAX_DOCUMENTS,
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

impl IndexLimits {
    /// Constructs traversal limits after CLI validation.
    #[must_use]
    pub const fn new(max_documents: usize, max_depth: usize) -> Self {
        Self {
            max_documents,
            max_depth,
        }
    }
}

/// A compact byte range into the immutable decoded document.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted index owns the exact byte-span schema"
)]
pub struct ByteSpan {
    /// Inclusive UTF-8 byte offset.
    pub start: u64,
    /// Exclusive UTF-8 byte offset.
    pub end: u64,
}

/// A compact line range into the immutable decoded document.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted index owns the exact line-span schema"
)]
pub struct LineSpan {
    /// One-based inclusive starting line.
    pub start: u64,
    /// One-based inclusive ending line.
    pub end: u64,
}

/// One immutable document copied or selected for focus-area preparation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted index owns the exact document schema"
)]
pub struct IndexedDocument {
    /// Stable local document identifier.
    pub id: String,
    /// Snapshot-relative path containing the exact immutable bytes.
    pub snapshot_path: String,
    /// Source origin namespace used to render provenance.
    pub origin_root: String,
    /// Original path relative to the configured source root.
    pub origin_path: String,
    /// SHA-256 of the exact immutable file bytes.
    pub sha256: String,
    /// Whether this document is a direct configured instruction source.
    pub direct: bool,
    /// YAML frontmatter range, including delimiters when present.
    pub frontmatter: Option<ByteSpan>,
    /// Preamble range between frontmatter and the first heading.
    pub preamble: ByteSpan,
    /// Applicability globs declared by frontmatter or the file preamble.
    pub apply_to: Vec<String>,
    /// Sections in document order.
    pub section_ids: Vec<String>,
}

/// One source-defined Markdown section and its exact offsets.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted index owns the exact section schema"
)]
pub struct IndexedSection {
    /// Stable local section identifier.
    pub id: String,
    /// Owning immutable document.
    pub document_id: String,
    /// Heading level, or zero for a headingless document.
    pub level: u8,
    /// Exact heading text without Markdown prefix.
    pub title: String,
    /// GitHub-style heading fragment.
    pub fragment: String,
    /// Exact byte range of the heading and body.
    pub bytes: ByteSpan,
    /// Exact line range of the heading and body.
    pub lines: LineSpan,
    /// Nearest enclosing heading section.
    pub parent_section_id: Option<String>,
    /// Applicability globs declared in this section body.
    pub apply_to: Vec<String>,
    /// IDs of candidate links discovered in this section.
    pub link_ids: Vec<String>,
    /// Whether a direct source or imported subtree makes this section reachable.
    pub reachable: bool,
}

/// The result of retrieving one candidate link target.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The persisted index has a closed retrieval-state schema"
)]
pub enum RetrievalStatus {
    /// The target document exists and its fragment matched when requested.
    Complete,
    /// Retrieval or fragment selection failed.
    Failed(String),
}

/// One compact link edge selected from exact immutable offsets.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted index owns the compact link-edge schema"
)]
pub struct IndexedLink {
    /// Stable local link identifier.
    pub id: String,
    /// Section containing the Markdown link.
    pub from_section_id: String,
    /// Exact source range covering the Markdown link or URL.
    pub link_byte_span: ByteSpan,
    /// Relative, absolute, or URL target as authored.
    pub target: String,
    /// Canonical retrieved target document, when retrieval succeeded.
    pub target_document_id: Option<String>,
    /// Matched target section subtree; an absent fragment selects all sections.
    pub target_section_ids: Vec<String>,
    /// Retrieval and fragment-selection result.
    pub retrieval_status: RetrievalStatus,
}

/// Complete immutable source index emitted by Phase 1.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted index is one closed versioned record"
)]
pub struct FocusAreaIndex {
    /// Version of the index record.
    #[schemars(extend("const" = FOCUS_AREA_INDEX_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// Snapshot mode copied into the index for cache consumers.
    pub mode: InstructionSourceMode,
    /// Whether a traversal cap prevented classification of a candidate link.
    pub truncated: bool,
    /// Direct and retrieved immutable documents.
    pub documents: Vec<IndexedDocument>,
    /// All parsed sections in stable identifier order.
    pub sections: Vec<IndexedSection>,
    /// All compact candidate link edges in stable identifier order.
    pub links: Vec<IndexedLink>,
}

impl FocusAreaIndex {
    /// Parses a strict versioned index record.
    ///
    /// # Errors
    ///
    /// Returns an error for an incompatible or malformed record.
    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let index: Self = serde_json::from_slice(bytes)?;
        if index.schema_version != FOCUS_AREA_INDEX_SCHEMA_VERSION {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unsupported focus-area index schema version",
            ));
        }
        Ok(index)
    }

    /// Returns a document by its stable local identifier.
    #[must_use]
    pub fn document(&self, id: &str) -> Option<&IndexedDocument> {
        self.documents.iter().find(|document| document.id == id)
    }

    /// Returns a section by its stable local identifier.
    #[must_use]
    pub fn section(&self, id: &str) -> Option<&IndexedSection> {
        self.sections.iter().find(|section| section.id == id)
    }

    /// Returns a link by its stable local identifier.
    #[must_use]
    pub fn link(&self, id: &str) -> Option<&IndexedLink> {
        self.links.iter().find(|link| link.id == id)
    }
}

/// Obtains immutable bytes for one remote HTTPS candidate link.
pub trait RemoteDocumentFetcher: Debug + Send + Sync {
    /// Retrieves a bounded HTTPS document without mutating external state.
    ///
    /// # Errors
    ///
    /// Returns an error when the target cannot be retrieved within the
    /// implementation's deterministic size and transport bounds.
    fn fetch(&self, url: &str) -> Result<Vec<u8>, AppError>;
}

/// Records remote candidates as unavailable without performing network I/O.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct DisabledRemoteFetcher;

impl RemoteDocumentFetcher for DisabledRemoteFetcher {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Remote focus-area source fetching is disabled",
        ))
    }
}

/// Identifies an origin root and the file under that root.
#[derive(Clone, Debug)]
struct Origin {
    namespace: String,
    path: String,
}

/// Internal state for a document queued for retrieval and parsing.
#[derive(Clone, Debug)]
struct PendingDocument {
    snapshot_path: String,
    origin: Origin,
    direct: bool,
    depth: usize,
    bytes: Vec<u8>,
    reachable_sections: Option<BTreeSet<String>>,
}

/// Builds an immutable index from the active source snapshot.
///
/// Local links resolve relative to the referring source document. Remote HTTPS
/// candidates use the injected fetcher, allowing unit tests to remain offline.
///
/// # Errors
///
/// Returns an error for malformed snapshot paths, source files, or traversal.
pub fn index_sources(
    source_directory: &Path,
    snapshot: &InstructionSourceSnapshot,
    limits: IndexLimits,
    fetcher: &dyn RemoteDocumentFetcher,
    clock: &dyn Clock,
) -> Result<FocusAreaIndex, AppError> {
    if limits.max_documents == 0 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Maximum focus-area document count must be positive",
        ));
    }

    let mut pending = VecDeque::new();
    let mut pending_targets = BTreeMap::<String, PendingDocument>::new();
    let mut direct_paths = Vec::new();
    collect_direct_files(source_directory, source_directory, &mut direct_paths, clock)?;
    direct_paths.sort();
    for snapshot_path in direct_paths {
        let origin = resolve_direct_origin(&snapshot_path, snapshot)?;
        let path = source_directory.join(&snapshot_path);
        let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Direct instruction source disappeared during indexing",
            )
        })?;
        let pending_document = PendingDocument {
            snapshot_path: portable_path(&snapshot_path)?,
            origin,
            direct: true,
            depth: 0,
            bytes,
            reachable_sections: None,
        };
        pending_targets.insert(
            canonical_origin_key(&pending_document.origin),
            pending_document.clone(),
        );
        pending.push_back(pending_document);
    }

    let mut documents = Vec::new();
    let mut sections = Vec::new();
    let mut links = Vec::new();
    let mut seen_targets = BTreeSet::new();
    let mut truncated = false;
    let link_pattern = Regex::new(
        r#"!?\[[^\]]*\]\(([^)[:space:]]+(?:[[:space:]]+['"][^'"]*['"])?)\)"#,
    )
    .map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Cannot compile Markdown link parser",
            error,
        )
    })?;

    while let Some(document) = pending.pop_front() {
        if documents.len() >= limits.max_documents {
            truncated = true;
            continue;
        }
        let key = target_key(&document.origin, &document.snapshot_path);
        if !seen_targets.insert(key) {
            continue;
        }
        pending_targets.remove(&canonical_origin_key(&document.origin));
        if !document.direct {
            let immutable_path = source_directory.join(&document.snapshot_path);
            if let Some(parent) = immutable_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if !immutable_path.exists() {
                fs::write(&immutable_path, &document.bytes)?;
            }
        }
        let document_id = format!(
            "d{}",
            documents.len().checked_add(1).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Focus-area document count overflow",
                )
            })?
        );
        let text = decode_text(&document.bytes)?;
        let parsed = parse_document(
            &document_id,
            &text,
            sections.len(),
            links.len(),
            &link_pattern,
        )?;
        let section_ids = parsed
            .sections
            .iter()
            .map(|section| section.id.clone())
            .collect();
        let document_apply_to = parse_apply_to(
            text.get(parsed.preamble.start as usize..parsed.preamble.end as usize)
                .unwrap_or(""),
        )
        .into_iter()
        .chain(
            parsed
                .frontmatter
                .as_ref()
                .and_then(|span| text.get(span.start as usize..span.end as usize))
                .map(parse_apply_to)
                .unwrap_or_default(),
        )
        .collect();
        documents.push(IndexedDocument {
            id: document_id.clone(),
            snapshot_path: document.snapshot_path.clone(),
            origin_root: document.origin.namespace.clone(),
            origin_path: document.origin.path.clone(),
            sha256: bytes_hash(&document.bytes).to_ascii_lowercase(),
            direct: document.direct,
            frontmatter: parsed.frontmatter,
            preamble: parsed.preamble,
            apply_to: document_apply_to,
            section_ids,
        });
        let imported_reachability = document.reachable_sections.clone();
        for mut section in parsed.sections {
            section.reachable = document.direct
                || imported_reachability
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&section.fragment));
            sections.push(section);
        }
        for link_candidate in parsed.links {
            let link_id = format!(
                "l{}",
                links.len().checked_add(1).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Focus-area link count overflow",
                    )
                })?
            );
            if document.depth >= limits.max_depth {
                links.push(IndexedLink {
                    id: link_id,
                    from_section_id: link_candidate.from_section_id,
                    link_byte_span: link_candidate.span,
                    target: link_candidate.target,
                    target_document_id: None,
                    target_section_ids: Vec::new(),
                    retrieval_status: RetrievalStatus::Failed(
                        "Reference traversal depth limit reached".to_owned(),
                    ),
                });
                truncated = true;
                continue;
            }
            let target = strip_link_title(&link_candidate.target);
            let canonical = canonical_link_target(snapshot, &document, target);
            let (target_document_id, target_section_ids, retrieval_status) = match canonical {
                Ok((canonical_key, fragment)) => {
                    let known = documents
                        .iter()
                        .find(|known| {
                            canonical_origin_key(&Origin {
                                namespace: known.origin_root.clone(),
                                path: known.origin_path.clone(),
                            }) == canonical_key
                        })
                        .map(|known| (known.id.clone(), known.clone()));
                    if let Some((document_id, known)) = known {
                        match selected_indexed_fragments(&sections, &known.id, fragment.as_ref()) {
                            Ok(section_ids) => {
                                (Some(document_id), section_ids, RetrievalStatus::Complete)
                            }
                            Err(error) => (
                                Some(known.id.clone()),
                                Vec::new(),
                                RetrievalStatus::Failed(error.to_string()),
                            ),
                        }
                    } else if let Some(retrieved) = pending_targets.get(&canonical_key) {
                        match selected_section_fragments(&retrieved.bytes, fragment.as_ref()) {
                            Ok(section_ids) => (None, section_ids, RetrievalStatus::Complete),
                            Err(error) => {
                                (None, Vec::new(), RetrievalStatus::Failed(error.to_string()))
                            }
                        }
                    } else {
                        let (retrieved, status) = retrieve_document(
                            source_directory,
                            snapshot,
                            &document,
                            target,
                            fetcher,
                            clock,
                        );
                        match retrieved {
                            Ok((retrieved, fragment)) => {
                                let section_fragments =
                                    selected_section_fragments(&retrieved.bytes, fragment.as_ref());
                                let section_status = section_fragments.as_ref().err().map_or_else(
                                    || RetrievalStatus::Complete,
                                    |error| RetrievalStatus::Failed(error.to_string()),
                                );
                                if documents.len().saturating_add(pending_targets.len())
                                    >= limits.max_documents
                                {
                                    truncated = true;
                                    (
                                        None,
                                        Vec::new(),
                                        RetrievalStatus::Failed(
                                            "Reference target count limit reached".to_owned(),
                                        ),
                                    )
                                } else {
                                    pending_targets.insert(canonical_key, retrieved.clone());
                                    pending.push_back(retrieved);
                                    (None, section_fragments.unwrap_or_default(), section_status)
                                }
                            }
                            Err(_error) => (None, Vec::new(), status),
                        }
                    }
                }
                Err(error) => (None, Vec::new(), RetrievalStatus::Failed(error.to_string())),
            };
            links.push(IndexedLink {
                id: link_id,
                from_section_id: link_candidate.from_section_id,
                link_byte_span: link_candidate.span,
                target: link_candidate.target,
                target_document_id,
                target_section_ids,
                retrieval_status,
            });
        }
    }

    resolve_pending_target_ids(&documents, &sections, &mut links);
    resolve_target_section_ids(&documents, &sections, &mut links)?;
    mark_reachable_sections(&mut sections, &links);
    Ok(FocusAreaIndex {
        schema_version: FOCUS_AREA_INDEX_SCHEMA_VERSION,
        mode: snapshot.mode,
        truncated,
        documents,
        sections,
        links,
    })
}

/// Serializes the complete index deterministically.
pub fn write_index(
    source_directory: &Path,
    snapshot: &InstructionSourceSnapshot,
    limits: IndexLimits,
    fetcher: &dyn RemoteDocumentFetcher,
    clock: &dyn Clock,
) -> Result<FocusAreaIndex, AppError> {
    let index = index_sources(source_directory, snapshot, limits, fetcher, clock)?;
    fs::write(
        source_directory.join("focus-area-index.json"),
        serde_json::to_vec(&index)?,
    )?;
    Ok(index)
}

/// Decodes a complete BOM-selected Unicode document without replacement.
///
/// # Errors
///
/// Returns an error for incomplete UTF-16/UTF-32 or malformed UTF-8.
pub fn decode_text(bytes: &[u8]) -> Result<String, AppError> {
    if bytes.starts_with(&[0xff, 0xfe, 0, 0]) || bytes.starts_with(&[0, 0, 0xfe, 0xff]) {
        let little = bytes.starts_with(&[0xff, 0xfe, 0, 0]);
        let mut result = String::new();
        let (chunks, remainder) = bytes.get(4..).unwrap_or_default().as_chunks::<4>();
        for chunk in chunks {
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
        if !remainder.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Incomplete UTF-32 source",
            ));
        }
        return Ok(result);
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let little = bytes.starts_with(&[0xff, 0xfe]);
        let content = bytes.get(2..).unwrap_or_default();
        let (words, remainder) = content.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Incomplete UTF-16 source",
            ));
        }
        return char::decode_utf16(words.iter().map(|word| {
            if little {
                u16::from_le_bytes(*word)
            } else {
                u16::from_be_bytes(*word)
            }
        }))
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

/// Parsed document pieces before stable IDs are attached to links.
#[derive(Debug)]
struct ParsedDocument {
    frontmatter: Option<ByteSpan>,
    preamble: ByteSpan,
    sections: Vec<IndexedSection>,
    links: Vec<LinkCandidate>,
}

/// A discovered Markdown link before it receives a stable local ID.
#[derive(Debug)]
struct LinkCandidate {
    from_section_id: String,
    span: ByteSpan,
    target: String,
}

/// Parses frontmatter, preamble, heading ancestry, and inline Markdown links.
fn parse_document(
    document_id: &str,
    text: &str,
    section_offset: usize,
    link_offset: usize,
    link_pattern: &Regex,
) -> Result<ParsedDocument, AppError> {
    let frontmatter = parse_frontmatter(text);
    let content_start = frontmatter.as_ref().map_or(0, |span| span.end as usize);
    let mut headings = Vec::new();
    let lines = line_offsets(text);
    for (start, end, line_number) in lines {
        if start < content_start {
            continue;
        }
        let line = text.get(start..end).unwrap_or("");
        let trimmed = line.trim_start();
        let Some(level) = heading_level(trimmed) else {
            continue;
        };
        let title = trimmed
            .get(level as usize + 1..)
            .unwrap_or("")
            .trim()
            .trim_end_matches('#')
            .trim()
            .to_owned();
        headings.push((start, end, line_number, level, title));
    }
    let preamble_end = headings.first().map_or(text.len(), |heading| heading.0);
    let preamble = ByteSpan {
        start: u64::try_from(content_start).map_err(|_| invalid_offset())?,
        end: u64::try_from(preamble_end).map_err(|_| invalid_offset())?,
    };
    if headings.is_empty() {
        let id = format!("s{}", section_offset.saturating_add(1));
        let apply_to = parse_apply_to(text.get(content_start..).unwrap_or(""));
        let section = IndexedSection {
            id: id.clone(),
            document_id: document_id.to_owned(),
            level: 0,
            title: "Document".to_owned(),
            fragment: String::new(),
            bytes: ByteSpan {
                start: 0,
                end: u64::try_from(text.len()).map_err(|_| invalid_offset())?,
            },
            lines: LineSpan {
                start: 1,
                end: line_count(text),
            },
            parent_section_id: None,
            apply_to,
            link_ids: Vec::new(),
            reachable: true,
        };
        let links = discover_links(text, &id, 0, link_offset, link_pattern)?;
        let mut section = section;
        section.link_ids = links
            .iter()
            .enumerate()
            .map(|(index, _)| format!("l{}", link_offset.saturating_add(index).saturating_add(1)))
            .collect();
        return Ok(ParsedDocument {
            frontmatter,
            preamble,
            sections: vec![section],
            links,
        });
    }

    let mut sections = Vec::new();
    let mut parents: Vec<(u8, String)> = Vec::new();
    for (index, (start, _, line_start, level, title)) in headings.iter().enumerate() {
        parents.retain(|(parent_level, _)| *parent_level < *level);
        let id = format!(
            "s{}",
            section_offset.saturating_add(index).saturating_add(1)
        );
        let end = headings
            .get(index.saturating_add(1))
            .map_or(text.len(), |next| next.0);
        let body = text.get(*start..end).unwrap_or("");
        let fragment = slug(title);
        let section = IndexedSection {
            id: id.clone(),
            document_id: document_id.to_owned(),
            level: *level,
            title: title.clone(),
            fragment,
            bytes: ByteSpan {
                start: u64::try_from(*start).map_err(|_| invalid_offset())?,
                end: u64::try_from(end).map_err(|_| invalid_offset())?,
            },
            lines: LineSpan {
                start: *line_start,
                end: line_number_at(text, end.saturating_sub(1)),
            },
            parent_section_id: parents.last().map(|(_, id)| id.clone()),
            apply_to: parse_apply_to(body),
            link_ids: Vec::new(),
            reachable: true,
        };
        parents.push((*level, id));
        sections.push(section);
    }
    let mut links = Vec::new();
    if let Some(first) = sections.first_mut() {
        let preamble_text = text
            .get(preamble.start as usize..preamble.end as usize)
            .unwrap_or("");
        let preamble_links = discover_links(
            preamble_text,
            &first.id,
            preamble.start as usize,
            link_offset,
            link_pattern,
        )?;
        first.link_ids.extend(
            preamble_links.iter().enumerate().map(|(index, _)| {
                format!("l{}", link_offset.saturating_add(index).saturating_add(1))
            }),
        );
        links.extend(preamble_links);
    }
    for section in &mut sections {
        let range = section.bytes.start as usize..section.bytes.end as usize;
        let body = text.get(range).unwrap_or("");
        let discovered = discover_links(
            body,
            &section.id,
            section.bytes.start as usize,
            links.len().saturating_add(link_offset),
            link_pattern,
        )?;
        section
            .link_ids
            .extend(discovered.iter().enumerate().map(|(index, _)| {
                format!(
                    "l{}",
                    links
                        .len()
                        .saturating_add(link_offset)
                        .saturating_add(index)
                        .saturating_add(1)
                )
            }));
        links.extend(discovered);
    }
    Ok(ParsedDocument {
        frontmatter,
        preamble,
        sections,
        links,
    })
}

/// Finds exact Markdown links while retaining only offsets and target text.
fn discover_links(
    text: &str,
    section_id: &str,
    base: usize,
    link_offset: usize,
    pattern: &Regex,
) -> Result<Vec<LinkCandidate>, AppError> {
    let mut links = Vec::new();
    for capture in pattern.captures_iter(text) {
        let full = capture.get(0).ok_or_else(invalid_offset)?;
        let target = capture.get(1).ok_or_else(invalid_offset)?.as_str();
        links.push(LinkCandidate {
            from_section_id: section_id.to_owned(),
            span: ByteSpan {
                start: u64::try_from(base.saturating_add(full.start()))
                    .map_err(|_| invalid_offset())?,
                end: u64::try_from(base.saturating_add(full.end()))
                    .map_err(|_| invalid_offset())?,
            },
            target: target.to_owned(),
        });
    }
    _ = link_offset;
    Ok(links)
}

/// Retrieves a relative or remote target without mixing retrieval and selection.
fn retrieve_document(
    source_directory: &Path,
    snapshot: &InstructionSourceSnapshot,
    referring: &PendingDocument,
    target: &str,
    fetcher: &dyn RemoteDocumentFetcher,
    clock: &dyn Clock,
) -> (
    Result<(PendingDocument, Option<String>), AppError>,
    RetrievalStatus,
) {
    let (path, fragment) = target
        .split_once('#')
        .map_or((target, None), |(path, fragment)| {
            (path, Some(percent_decode_fragment(fragment)))
        });
    if target.starts_with("https://") {
        let bytes = match fetcher.fetch(target.split('#').next().unwrap_or(target)) {
            Ok(bytes) => bytes,
            Err(error) => {
                return (
                    Err(error),
                    RetrievalStatus::Failed(format!("Remote retrieval failed: {target}")),
                );
            }
        };
        let hash = bytes_hash(&bytes).to_ascii_lowercase();
        let origin = Origin {
            namespace: "remote".to_owned(),
            path: target.split('#').next().unwrap_or(target).to_owned(),
        };
        return (
            Ok((
                PendingDocument {
                    snapshot_path: format!("refs/{hash}.md"),
                    origin,
                    direct: false,
                    depth: referring.depth.saturating_add(1),
                    bytes,
                    reachable_sections: None,
                },
                fragment,
            )),
            RetrievalStatus::Complete,
        );
    }
    if path.is_empty() {
        let source = source_directory.join(&referring.snapshot_path);
        let bytes = match read_bytes(&source, clock) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return (
                    Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Referring source disappeared",
                    )),
                    RetrievalStatus::Failed("Referring source disappeared".to_owned()),
                );
            }
            Err(error) => {
                return (
                    Err(error),
                    RetrievalStatus::Failed("Cannot read referring source".to_owned()),
                );
            }
        };
        return (
            Ok((
                PendingDocument {
                    snapshot_path: referring.snapshot_path.clone(),
                    origin: referring.origin.clone(),
                    direct: false,
                    depth: referring.depth.saturating_add(1),
                    bytes,
                    reachable_sections: None,
                },
                fragment,
            )),
            RetrievalStatus::Complete,
        );
    }
    if Path::new(path).is_absolute() || target.starts_with('/') {
        return (
            Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Reference target must be relative or HTTPS",
            )),
            RetrievalStatus::Failed("Absolute local reference is not authorized".to_owned()),
        );
    }

    let origin_parent = Path::new(&referring.origin.path)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let resolved_origin = normalize_relative(&origin_parent.join(path));
    let root = configured_root(&referring.origin.namespace, snapshot);
    let resolved = match resolved_origin {
        Ok(path) => path,
        Err(error) => {
            return (
                Err(error),
                RetrievalStatus::Failed("Reference escapes its configured root".to_owned()),
            );
        }
    };
    let original = if let Some(root) = root {
        Path::new(&root.path).join(&resolved)
    } else if referring.origin.namespace == "skill" {
        source_directory.join("skill").join(&resolved)
    } else if referring.origin.namespace == "direct" {
        source_directory.join(&resolved)
    } else {
        return (
            Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot resolve configured reference root",
            )),
            RetrievalStatus::Failed("Reference root is unavailable".to_owned()),
        );
    };
    let bytes = match read_bytes(&original, clock) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return (
                Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Normative reference target is missing",
                )),
                RetrievalStatus::Failed("Reference target is missing".to_owned()),
            );
        }
        Err(error) => {
            return (
                Err(error),
                RetrievalStatus::Failed("Reference target is unreadable".to_owned()),
            );
        }
    };
    let hash = bytes_hash(&bytes).to_ascii_lowercase();
    let snapshot_path = format!("refs/{hash}.md");
    (
        Ok((
            PendingDocument {
                snapshot_path,
                origin: Origin {
                    namespace: referring.origin.namespace.clone(),
                    path: portable_path(&resolved).unwrap_or_else(|_| path.replace('\\', "/")),
                },
                direct: false,
                depth: referring.depth.saturating_add(1),
                bytes,
                reachable_sections: None,
            },
            fragment,
        )),
        RetrievalStatus::Complete,
    )
}

/// Resolves a link to its canonical source identity before any retrieval.
fn canonical_link_target(
    snapshot: &InstructionSourceSnapshot,
    referring: &PendingDocument,
    target: &str,
) -> Result<(String, Option<String>), AppError> {
    let (path, fragment) = target
        .split_once('#')
        .map_or((target, None), |(path, fragment)| {
            (path, Some(percent_decode_fragment(fragment)))
        });
    if path.starts_with("https://") {
        return Ok((
            canonical_origin_key(&Origin {
                namespace: "remote".to_owned(),
                path: path.to_owned(),
            }),
            fragment,
        ));
    }
    if Path::new(path).is_absolute() || path.starts_with('/') {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Reference target must be relative or HTTPS",
        ));
    }
    let referring_path = Path::new(&referring.origin.path)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let resolved = if path.is_empty() {
        Path::new(&referring.origin.path).to_path_buf()
    } else {
        normalize_relative(&referring_path.join(path))?
    };
    if !matches!(referring.origin.namespace.as_str(), "skill" | "direct")
        && configured_root(&referring.origin.namespace, snapshot).is_none()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve configured reference root",
        ));
    }
    Ok((
        canonical_origin_key(&Origin {
            namespace: referring.origin.namespace.clone(),
            path: portable_path(&resolved)?,
        }),
        fragment,
    ))
}

/// Resolves one direct snapshot file to its configured root and original path.
fn resolve_direct_origin(
    path: &Path,
    snapshot: &InstructionSourceSnapshot,
) -> Result<Origin, AppError> {
    let relative = portable_path(path)?;
    let roots = snapshot.roots.iter().chain(snapshot.repository_root.iter());
    for root in roots {
        if let Some(suffix) = relative.strip_prefix(&format!("{}/", root.prefix)) {
            return Ok(Origin {
                namespace: root.prefix.clone(),
                path: suffix.to_owned(),
            });
        }
    }
    if relative.starts_with("skill/") {
        return Ok(Origin {
            namespace: "skill".to_owned(),
            path: relative.trim_start_matches("skill/").to_owned(),
        });
    }
    Ok(Origin {
        namespace: "direct".to_owned(),
        path: relative,
    })
}

/// Selects fragment heading slugs and their heading descendants.
fn selected_section_fragments(
    bytes: &[u8],
    fragment: Option<&String>,
) -> Result<Vec<String>, AppError> {
    let text = decode_text(bytes)?;
    let parsed = parse_document("target", &text, 0, 0, &Regex::new(r"\A\zX")?)?;
    let Some(fragment) = fragment else {
        return Ok(parsed
            .sections
            .iter()
            .map(|section| section.fragment.clone())
            .collect());
    };
    let target = parsed
        .sections
        .iter()
        .position(|section| section.fragment == *fragment)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Reference fragment does not match a heading",
            )
        })?;
    let target_level = parsed.sections[target].level;
    let mut selected = vec![parsed.sections[target].fragment.clone()];
    for section in parsed.sections.iter().skip(target.saturating_add(1)) {
        if section.level <= target_level {
            break;
        }

        selected.push(section.fragment.clone());
    }
    Ok(selected)
}

/// Selects fragments from an already parsed target document.
fn selected_indexed_fragments(
    sections: &[IndexedSection],
    document_id: &str,
    fragment: Option<&String>,
) -> Result<Vec<String>, AppError> {
    let sections = sections
        .iter()
        .filter(|section| section.document_id == document_id)
        .collect::<Vec<_>>();
    let Some(fragment) = fragment else {
        return Ok(sections.iter().map(|section| section.id.clone()).collect());
    };
    let target = sections
        .iter()
        .position(|section| section.fragment == *fragment)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Reference fragment does not match a heading",
            )
        })?;
    let target_level = sections[target].level;
    let mut selected = vec![sections[target].id.clone()];
    for section in sections.iter().skip(target.saturating_add(1)) {
        if section.level <= target_level {
            break;
        }
        selected.push(section.id.clone());
    }
    Ok(selected)
}

/// Finds imported targets after queued documents receive stable IDs.
fn resolve_pending_target_ids(
    documents: &[IndexedDocument],
    sections: &[IndexedSection],
    links: &mut [IndexedLink],
) {
    for link in links {
        if link.target_document_id.is_some()
            || !matches!(link.retrieval_status, RetrievalStatus::Complete)
        {
            continue;
        }
        let Some(target) = link.target.split('#').next() else {
            continue;
        };
        if target.starts_with("https://") {
            link.target_document_id = documents
                .iter()
                .find(|document| document.origin_root == "remote" && document.origin_path == target)
                .map(|document| document.id.clone());
            continue;
        }
        let referring = sections
            .iter()
            .find(|section| section.id == link.from_section_id)
            .and_then(|section| {
                documents
                    .iter()
                    .find(|document| document.id == section.document_id)
            });
        let Some(referring) = referring else {
            continue;
        };
        let referring_path = Path::new(&referring.origin_path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let expected = normalize_relative(&referring_path.join(target))
            .ok()
            .map(|path| portable_path(&path).unwrap_or_else(|_| target.replace('\\', "/")));
        if let Some(expected) = expected {
            link.target_document_id = documents
                .iter()
                .find(|document| {
                    document.origin_root == referring.origin_root
                        && document.origin_path == expected
                })
                .map(|document| document.id.clone());
        }
    }
}

/// Converts selected heading fragments into stable indexed section identifiers.
fn resolve_target_section_ids(
    documents: &[IndexedDocument],
    sections: &[IndexedSection],
    links: &mut [IndexedLink],
) -> Result<(), AppError> {
    for link in links {
        if !matches!(link.retrieval_status, RetrievalStatus::Complete) {
            continue;
        }
        let Some(document_id) = link.target_document_id.as_deref() else {
            continue;
        };
        if documents.iter().all(|document| document.id != document_id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Indexed normative target document is missing",
            ));
        }
        let mut resolved = Vec::new();
        for fragment in &link.target_section_ids {
            if sections
                .iter()
                .any(|section| section.document_id == document_id && section.id == *fragment)
            {
                resolved.push(fragment.clone());
                continue;
            }
            let section = sections
                .iter()
                .find(|section| section.document_id == document_id && section.fragment == *fragment)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Indexed fragment target is missing",
                    )
                })?;
            resolved.push(section.id.clone());
        }
        link.target_section_ids = resolved;
    }
    Ok(())
}

/// Marks only the target fragment subtrees as reachable in imported files.
fn mark_reachable_sections(sections: &mut [IndexedSection], links: &[IndexedLink]) {
    let selected = links
        .iter()
        .filter_map(|link| {
            matches!(link.retrieval_status, RetrievalStatus::Complete)
                .then_some(&link.target_section_ids)
        })
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    for section in sections {
        section.reachable = section.reachable || selected.contains(&section.id);
    }
}

/// Parses the leading YAML frontmatter range without modifying source text.
fn parse_frontmatter(text: &str) -> Option<ByteSpan> {
    let lines = line_offsets(text);
    let (start, first_end, _) = lines.first().copied()?;
    if text.get(start..first_end)?.trim_end_matches(['\r', '\n']) != "---" {
        return None;
    }
    for (closing_start, closing_end, _) in lines {
        if closing_start != start
            && text
                .get(closing_start..closing_end)?
                .trim_end_matches(['\r', '\n'])
                == "---"
        {
            return Some(ByteSpan {
                start: u64::try_from(start).ok()?,
                end: u64::try_from(closing_end).ok()?,
            });
        }
    }
    None
}

/// Extracts simple YAML `applyTo` string and list forms conservatively.
fn parse_apply_to(text: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut list = false;
    for line in text.lines() {
        let trimmed = strip_yaml_comment(line).trim();
        if let Some(value) = trimmed.strip_prefix("applyTo:") {
            let value = value.trim();
            list = value.is_empty();
            values.extend(parse_yaml_values(value));
        } else if list {
            if let Some(value) = trimmed.strip_prefix("- ") {
                values.extend(parse_yaml_values(value.trim()));
            } else if !trimmed.is_empty() {
                list = false;
            }
        }
    }
    values
}

/// Parses the scalar and inline-list YAML forms used for `applyTo`.
fn parse_yaml_values(value: &str) -> Vec<String> {
    let value = strip_yaml_comment(value).trim();
    let Some(inner) = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    else {
        return yaml_scalar(value).into_iter().collect();
    };
    split_yaml_list(inner)
        .into_iter()
        .filter_map(yaml_scalar)
        .collect()
}

/// Splits inline YAML list items without splitting commas inside quotes.
fn split_yaml_list(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    for (index, ch) in value.char_indices() {
        match (quote, ch) {
            (None, '"' | '\'') => quote = Some(ch),
            (Some(current), current_char) if current_char == current => quote = None,
            (None, ',') => {
                parts.push(value.get(start..index).unwrap_or(""));
                start = index.saturating_add(ch.len_utf8());
            }
            _ => {}
        }
    }
    parts.push(value.get(start..).unwrap_or(""));
    parts
}

/// Removes optional simple YAML quoting from a scalar.
fn yaml_scalar(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let value = if let Some(inner) = value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .or_else(|| {
            let inner = value.strip_prefix('\'')?;
            inner.strip_suffix('\'')
        }) {
        inner
    } else {
        value
    };
    Some(value.to_owned())
}

/// Removes a YAML comment while retaining `#` inside quoted scalars.
fn strip_yaml_comment(value: &str) -> &str {
    let mut quote = None;
    for (index, ch) in value.char_indices() {
        match (quote, ch) {
            (None, '"' | '\'') => quote = Some(ch),
            (Some(current), current_char) if current_char == current => quote = None,
            (None, '#') => return value.get(..index).unwrap_or(value),
            _ => {}
        }
    }
    value
}

/// Returns the Markdown heading level for an ATX heading.
fn heading_level(line: &str) -> Option<u8> {
    let count = line.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&count) && line.as_bytes().get(count) == Some(&b' ') {
        u8::try_from(count).ok()
    } else {
        None
    }
}

/// Converts a heading to the standard simple Markdown fragment form.
fn slug(title: &str) -> String {
    let mut result = String::new();
    let mut space = false;
    for ch in title.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
            if space && !result.is_empty() {
                result.push('-');
            }
            result.push(ch);
            space = false;
        } else {
            space = true;
        }
    }
    result.trim_matches('-').to_owned()
}

/// Produces exact one-based line start offsets without allocating line strings.
fn line_offsets(text: &str) -> Vec<(usize, usize, u64)> {
    let mut result = Vec::new();
    let mut start = 0_usize;
    let mut line = 1_u64;
    for (offset, ch) in text.char_indices() {
        if ch == '\n' {
            result.push((start, offset.saturating_add(1), line));
            start = offset.saturating_add(1);
            line = line.saturating_add(1);
        }
    }
    if start < text.len() || text.is_empty() {
        result.push((start, text.len(), line));
    }
    result
}

/// Counts logical lines in a decoded document.
fn line_count(text: &str) -> u64 {
    text.bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        .saturating_add(1) as u64
}

/// Returns the one-based line containing an offset.
fn line_number_at(text: &str, offset: usize) -> u64 {
    text.as_bytes()
        .get(..=offset.min(text.len()))
        .unwrap_or_default()
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        .saturating_add(1) as u64
}

/// Collects ordinary direct instruction files in stable relative spelling.
fn collect_direct_files(
    root: &Path,
    current: &Path,
    files: &mut Vec<PathBuf>,
    _clock: &dyn Clock,
) -> Result<(), AppError> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Instruction snapshot contains a link",
            ));
        }
        if metadata.is_dir() {
            collect_direct_files(root, &entry.path(), files, _clock)?;
        } else if metadata.is_file() {
            let relative = entry
                .path()
                .strip_prefix(root)
                .map_err(|_| invalid_offset())?
                .to_path_buf();
            if relative.starts_with("refs") {
                continue;
            }
            if relative == Path::new("focus-area-index.json") {
                continue;
            }
            files.push(relative);
        } else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Instruction snapshot contains a special file",
            ));
        }
    }
    Ok(())
}

/// Looks up the configured root represented by a persisted namespace.
fn configured_root<'a>(
    namespace: &str,
    snapshot: &'a InstructionSourceSnapshot,
) -> Option<&'a InstructionSourceRoot> {
    snapshot
        .roots
        .iter()
        .find(|root| root.prefix == namespace)
        .or_else(|| {
            snapshot
                .repository_root
                .as_ref()
                .filter(|root| root.prefix == namespace)
        })
}

/// Normalizes relative path components while rejecting root escapes.
fn normalize_relative(path: &Path) -> Result<PathBuf, AppError> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Reference escapes its configured source root",
                    ));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Reference must remain relative to its configured root",
                ));
            }
        }
    }
    Ok(normalized)
}

/// Produces stable forward-slash relative spelling.
fn portable_path(path: &Path) -> Result<String, AppError> {
    path.components()
        .map(|component| {
            let Component::Normal(component) = component else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Source path is not an ordinary relative path",
                ));
            };
            component.to_str().map(str::to_owned).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Source path is not Unicode",
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("/"))
}

/// Removes a quoted title after a Markdown link destination.
fn strip_link_title(target: &str) -> &str {
    target
        .split_once(char::is_whitespace)
        .map_or(target, |(target, _)| target)
}

/// Decodes the fragment spelling needed for heading lookup.
fn percent_decode_fragment(fragment: &str) -> String {
    let mut bytes = Vec::new();
    let mut chars = fragment.as_bytes().iter().copied();
    while let Some(byte) = chars.next() {
        if byte == b'%' {
            let high = chars.next();
            let low = chars.next();
            if let (Some(high), Some(low)) = (high, low)
                && let (Some(high), Some(low)) = (hex(high), hex(low))
            {
                bytes.push((high << 4) | low);
                continue;
            }
        }
        bytes.push(byte);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Converts one hexadecimal character into a nibble.
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Produces an identifier for cycle detection across queued origins.
fn target_key(origin: &Origin, snapshot_path: &str) -> String {
    format!("{}:{snapshot_path}", canonical_origin_key(origin))
}

/// Identifies a canonical source independent of immutable storage spelling.
fn canonical_origin_key(origin: &Origin) -> String {
    format!("{}:{}", origin.namespace, origin.path)
}

/// Reports an offset conversion failure as invalid source input.
fn invalid_offset() -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Invalid source offset",
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use ss_ai_runtime::Clock;

    use super::{
        DisabledRemoteFetcher, IndexLimits, RemoteDocumentFetcher, RetrievalStatus, decode_text,
        index_sources,
    };
    use crate::instruction_sources::{
        InstructionSourceMode, InstructionSourceRoot, InstructionSourceSnapshot,
    };

    #[derive(Debug)]
    struct FakeClock;

    impl Clock for FakeClock {
        fn now(&self) -> Timestamp {
            Timestamp::MIN
        }

        fn wait(&self, _duration: Duration) -> Result<(), AppError> {
            panic!("Index tests own their fixtures and never wait");
        }
    }

    #[derive(Debug, Default)]
    struct CountingFetcher(AtomicUsize);

    impl RemoteDocumentFetcher for CountingFetcher {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, AppError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(b"# Remote\nbody\n".to_vec())
        }
    }

    fn snapshot(root: &std::path::Path, prefix: &str) -> InstructionSourceSnapshot {
        InstructionSourceSnapshot {
            schema_version: 2,
            snapshot_identity: "epoch".to_owned(),
            revision_id: "10203040".to_owned(),
            source_relative_dir: "is/10203040".to_owned(),
            source_directory: root.display().to_string(),
            mode: InstructionSourceMode::AllInstructions,
            roots: vec![InstructionSourceRoot {
                path: root.display().to_string(),
                prefix: prefix.to_owned(),
                file_count: 1,
            }],
            repository_root: None,
            external_file_count: 1,
            repository_file_count: 0,
        }
    }

    #[test]
    fn ancestor_scopes_and_fragment_subtrees_remain_distinct() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root")).unwrap();
        fs::write(
            source.join("external/root/main.instructions.md"),
            "---\napplyTo: \"**/*.md\"\n---\n# Parent\napplyTo: \"src/**\"\nSee [child](child.md#target).\n",
        )
        .unwrap();
        fs::write(
            temp.path().join("child.md"),
            "# Other\nignore\n# Target\nrequired\n## Child\nbody\n# Sibling\nignore\n",
        )
        .unwrap();
        let index = index_sources(
            &source,
            &snapshot(temp.path(), "external/root"),
            IndexLimits::default(),
            &DisabledRemoteFetcher,
            &FakeClock,
        )
        .unwrap();
        assert_eq!(index.links.len(), 1);
        assert!(
            matches!(index.links[0].retrieval_status, RetrievalStatus::Complete),
            "{:?}",
            index.links[0].retrieval_status
        );
        let selected = index.links[0]
            .target_section_ids
            .iter()
            .filter_map(|id| index.section(id))
            .map(|section| section.fragment.as_str())
            .collect::<Vec<_>>();
        assert_eq!(selected, ["target", "child"]);
        let imported = index.sections.iter().filter(|section| {
            index
                .document(&section.document_id)
                .is_some_and(|document| !document.direct)
        });
        assert_eq!(imported.filter(|section| section.reachable).count(), 2);
    }

    #[test]
    fn links_resolve_from_the_referring_document_directory() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root/a")).unwrap();
        fs::write(
            source.join("external/root/a/main.instructions.md"),
            "[policy](../rules/policy.md)\n",
        )
        .unwrap();
        fs::create_dir_all(temp.path().join("rules")).unwrap();
        fs::write(temp.path().join("rules/policy.md"), "# Policy\n").unwrap();
        let index = index_sources(
            &source,
            &snapshot(temp.path(), "external/root"),
            IndexLimits::default(),
            &DisabledRemoteFetcher,
            &FakeClock,
        )
        .unwrap();
        assert!(
            matches!(index.links[0].retrieval_status, RetrievalStatus::Complete),
            "{:?}",
            index.links[0].retrieval_status
        );
        assert_eq!(index.documents[1].origin_path, "rules/policy.md");
    }

    #[test]
    fn target_cap_marks_index_truncated() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root")).unwrap();
        fs::write(
            source.join("external/root/main.instructions.md"),
            "[a](a.md)\n[b](b.md)\n",
        )
        .unwrap();
        fs::write(temp.path().join("a.md"), "# A\n").unwrap();
        fs::write(temp.path().join("b.md"), "# B\n").unwrap();
        let index = index_sources(
            &source,
            &snapshot(temp.path(), "external/root"),
            IndexLimits {
                max_documents: 1,
                max_depth: 2,
            },
            &DisabledRemoteFetcher,
            &FakeClock,
        )
        .unwrap();
        assert!(index.truncated);
    }

    #[test]
    fn decoder_preserves_bom_encodings() {
        assert_eq!(decode_text(&[0xef, 0xbb, 0xbf, b'a']).unwrap(), "a");
        assert_eq!(decode_text(&[0xff, 0xfe, b'a', 0]).unwrap(), "a");
        _ = decode_text(&[0xff, 0xfe, b'a']).unwrap_err();
    }

    #[test]
    fn frontmatter_and_apply_to_parse_newlines_comments_and_inline_lists() {
        for newline in ["\n", "\r\n"] {
            let temp = tempfile::tempdir().unwrap();
            let source = temp.path().join("snapshot");
            fs::create_dir_all(source.join("external/root")).unwrap();
            let document = format!(
                "---{newline}applyTo: [\"**/*.rs\", 'src/**', \"docs/**\"] # trailing{newline}---{newline}Preamble{newline}# Rule{newline}"
            );
            fs::write(source.join("external/root/main.instructions.md"), document).unwrap();
            let index = index_sources(
                &source,
                &snapshot(temp.path(), "external/root"),
                IndexLimits::default(),
                &DisabledRemoteFetcher,
                &FakeClock,
            )
            .unwrap();
            assert!(index.documents[0].frontmatter.is_some());
            assert_eq!(
                index.documents[0].apply_to,
                ["**/*.rs", "src/**", "docs/**"]
            );
        }
        assert_eq!(
            super::parse_apply_to("applyTo: \"src/**\" # trailing\nother: value\n"),
            ["src/**"]
        );
        assert_eq!(
            super::parse_apply_to(
                "applyTo:\n  - \"**/*.rs\" # Rust\n  - 'docs/**' # Documentation\n"
            ),
            ["**/*.rs", "docs/**"]
        );
    }

    #[test]
    fn preamble_links_are_indexed_and_stale_fragments_are_recorded() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root")).unwrap();
        fs::write(
            source.join("external/root/main.instructions.md"),
            "---\napplyTo: \"**/*.md\"\n---\nPreamble [policy](child.md#missing).\n# Rule\nbody\n",
        )
        .unwrap();
        fs::write(temp.path().join("child.md"), "# Existing\nbody\n").unwrap();
        let index = index_sources(
            &source,
            &snapshot(temp.path(), "external/root"),
            IndexLimits::default(),
            &DisabledRemoteFetcher,
            &FakeClock,
        )
        .unwrap();
        assert_eq!(index.links.len(), 1);
        assert!(matches!(
            index.links[0].retrieval_status,
            RetrievalStatus::Failed(_)
        ));
    }

    #[test]
    fn canonical_remote_targets_are_fetched_once() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root")).unwrap();
        fs::write(
            source.join("external/root/main.instructions.md"),
            "[one](https://example.invalid/policy)\n[two](https://example.invalid/policy#remote)\n",
        )
        .unwrap();
        let fetcher = CountingFetcher::default();
        let index = index_sources(
            &source,
            &snapshot(temp.path(), "external/root"),
            IndexLimits::default(),
            &fetcher,
            &FakeClock,
        )
        .unwrap();
        assert_eq!(fetcher.0.load(Ordering::Relaxed), 1);
        assert_eq!(index.links.len(), 2);
    }

    #[test]
    fn links_reuse_an_already_direct_document() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root/a")).unwrap();
        fs::create_dir_all(source.join("external/root/b")).unwrap();
        fs::write(
            source.join("external/root/a/main.instructions.md"),
            "[direct](../b/target.instructions.md)\n",
        )
        .unwrap();
        fs::write(
            source.join("external/root/b/target.instructions.md"),
            "# Target\nbody\n",
        )
        .unwrap();
        let index = index_sources(
            &source,
            &snapshot(temp.path(), "external/root"),
            IndexLimits::default(),
            &DisabledRemoteFetcher,
            &FakeClock,
        )
        .unwrap();
        assert_eq!(
            index
                .documents
                .iter()
                .filter(|document| document.origin_path == "b/target.instructions.md")
                .count(),
            1
        );
        assert!(matches!(
            index.links[0].retrieval_status,
            RetrievalStatus::Complete
        ));
        assert!(index.links[0].target_document_id.is_some());
    }
}

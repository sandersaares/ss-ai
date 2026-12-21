//! Verbatim focus-area rendering and content-bound publication.
#![allow(
    clippy::cast_possible_truncation,
    reason = "Persisted ranges are generated from the current source allocation"
)]
#![allow(
    clippy::format_push_string,
    reason = "Markdown assembly is infrequent and direct string construction is clearer"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ohno::AppError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, fail, read_bytes};

use crate::focus_area_groups::{
    FocusAreaGroups, NecessaryPathScope, applicability_chains, normatively_reachable_sections,
};
use crate::focus_area_index::{FocusAreaIndex, IndexedDocument, IndexedSection, decode_text};

/// Publication catalog schema version.
pub const FOCUS_AREA_CATALOG_SCHEMA_VERSION: u32 = 1;

/// One published focus area's structured applicability contract.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The catalog is an application-internal fixed schema"
)]
pub struct CatalogFocusArea {
    /// Stable focus-area identifier.
    pub id: String,
    /// User-visible title.
    pub title: String,
    /// Relative rendered document path.
    pub path: String,
    /// SHA-256 of the rendered document.
    pub sha256: String,
    /// Included source section identifiers.
    pub section_ids: Vec<String>,
    /// Every effective applicability alternative across included sections.
    pub applicability: Vec<ApplicabilityAlternative>,
}

/// One complete inherited scope alternative for path filtering.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The catalog is an application-internal fixed schema"
)]
pub struct ApplicabilityAlternative {
    /// Section carrying this applicability context.
    pub section_id: String,
    /// Normative link chain; the direct context uses an empty chain.
    pub alternative_chain: Vec<String>,
    /// Effective path scope when determinable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub necessary_path_scope: Option<NecessaryPathScope>,
    /// Ambiguities that make this alternative conservatively applicable.
    #[serde(default)]
    pub uncertainties: Vec<String>,
}

/// Complete machine-readable publication catalog.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The catalog is one closed versioned record"
)]
pub struct FocusAreaCatalog {
    /// Version of the catalog record.
    #[schemars(extend("const" = FOCUS_AREA_CATALOG_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// SHA-256 identity of the complete immutable publication.
    pub publication_sha256: String,
    /// Whether every normative import was resolved.
    pub expansion_complete: bool,
    /// Whether downstream consumers must treat the cache as degraded.
    pub degraded: bool,
    /// Published focus-area records.
    pub focus_areas: Vec<CatalogFocusArea>,
}

impl FocusAreaCatalog {
    /// Parses the strict catalog schema.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed or incompatible data.
    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let catalog: Self = serde_json::from_slice(bytes)?;
        if catalog.schema_version != FOCUS_AREA_CATALOG_SCHEMA_VERSION {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unsupported focus-area catalog schema version",
            ));
        }
        Ok(catalog)
    }
}

/// Immutable publication result returned by one native publish command.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RenderedPublication {
    /// Strictly parsed catalog.
    pub catalog: FocusAreaCatalog,
    /// Relative document paths and exact rendered bytes.
    pub documents: BTreeMap<String, Vec<u8>>,
    /// Exact grouping bytes used to produce the publication.
    pub groups_bytes: Vec<u8>,
}

/// Validates grouping, renders verbatim focus-area documents, and returns a digest-bound result.
///
/// This operation performs no worker dispatch and exposes one deterministic
/// validation boundary for `focus-area-groups.json`.
///
/// # Errors
///
/// Returns an error for invalid grouping, missing immutable bytes, or fragment
/// resolution that disagrees with the index.
pub fn render(
    source_directory: &Path,
    index: &FocusAreaIndex,
    index_bytes: &[u8],
    groups: &FocusAreaGroups,
    groups_bytes: &[u8],
    clock: &dyn Clock,
) -> Result<RenderedPublication, AppError> {
    groups.validate(index)?;
    let mut source_text = BTreeMap::new();
    for document in &index.documents {
        let bytes = required_bytes(&source_directory.join(&document.snapshot_path), clock)?;
        if bytes_hash(&bytes).to_ascii_lowercase() != document.sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Indexed document bytes changed after indexing",
            ));
        }
        source_text.insert(document.id.clone(), decode_text(&bytes)?);
    }
    let reachable = normatively_reachable_sections(index, groups)?;
    _ = reachable;
    let complete = groups.expansion_complete(index);
    let mut documents = BTreeMap::new();
    let mut rendered_areas = Vec::new();
    for area in &groups.focus_areas {
        let mut rendered = String::new();
        rendered.push_str(&format!("# {}\n\n", area.title));
        for section_id in &area.section_ids {
            let section = index.section(section_id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Focus-area group references an unknown section",
                )
            })?;
            let document = index.document(&section.document_id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Indexed section has no document",
                )
            })?;
            append_context(
                &mut rendered,
                index,
                document,
                section,
                &source_text,
                groups,
                area.id.as_str(),
            )?;
            let text = source_text.get(&document.id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Indexed document text is unavailable",
                )
            })?;
            let body = text
                .get(section.bytes.start as usize..section.bytes.end as usize)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Indexed section byte range is invalid",
                    )
                })?;
            rendered.push_str(body);
            if !rendered.ends_with('\n') {
                rendered.push('\n');
            }
            rendered.push('\n');
        }
        let path = format!("focus-{}.md", area.id);
        let bytes = rendered.into_bytes();
        rendered_areas.push(CatalogFocusArea {
            id: area.id.clone(),
            title: area.title.clone(),
            path: path.clone(),
            sha256: bytes_hash(&bytes).to_ascii_lowercase(),
            section_ids: area.section_ids.clone(),
            applicability: build_applicability(index, groups, area)?,
        });
        documents.insert(path, bytes);
    }

    let publication_sha256 = publication_digest(
        index_bytes,
        groups_bytes,
        &documents,
        &rendered_areas,
        source_directory,
        index,
        clock,
    )?;
    let catalog = FocusAreaCatalog {
        schema_version: FOCUS_AREA_CATALOG_SCHEMA_VERSION,
        publication_sha256,
        expansion_complete: complete,
        degraded: !complete,
        focus_areas: rendered_areas,
    };
    Ok(RenderedPublication {
        catalog,
        documents,
        groups_bytes: groups_bytes.to_vec(),
    })
}

/// Publishes validated bytes into a new immutable directory.
///
/// # Errors
///
/// Returns an error if the output directory exists or publication fails.
pub fn publish_directory(
    output_directory: &Path,
    publication: &RenderedPublication,
) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(output_directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area publication target is not an allocated directory",
        ));
    }
    fs::create_dir_all(output_directory.join("focus-areas"))?;
    for (name, bytes) in &publication.documents {
        fs::write(output_directory.join("focus-areas").join(name), bytes)?;
    }
    fs::write(
        output_directory.join("focus-area-groups.json"),
        &publication.groups_bytes,
    )?;
    fs::write(
        output_directory.join("catalog.json"),
        serde_json::to_vec(&publication.catalog)?,
    )?;
    Ok(())
}

/// Returns whether the catalog is safe for an autoreapproval cache consumer.
#[must_use]
pub fn complete_for_autoreapprove(catalog: &FocusAreaCatalog) -> bool {
    catalog.expansion_complete && !catalog.degraded
}

/// Reads complete publication applicability from `catalog.json`.
///
/// # Errors
///
/// Returns an error when the catalog is malformed or does not identify the area.
pub fn catalog_area<'a>(
    catalog: &'a FocusAreaCatalog,
    id: &str,
) -> Result<&'a CatalogFocusArea, AppError> {
    catalog
        .focus_areas
        .iter()
        .find(|area| area.id == id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area catalog does not contain the rendered document",
            )
        })
}

/// Appends verbatim file, ancestor, and normative-chain provenance.
fn append_context(
    rendered: &mut String,
    index: &FocusAreaIndex,
    document: &IndexedDocument,
    section: &IndexedSection,
    source_text: &BTreeMap<String, String>,
    groups: &FocusAreaGroups,
    area_id: &str,
) -> Result<(), AppError> {
    rendered.push_str(&format!(
        "<!-- ss-review focus-area {area_id}; source: {} -->\n",
        document.origin_path
    ));
    if let Some(frontmatter) = &document.frontmatter {
        let text = source_text.get(&document.id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Document text is unavailable",
            )
        })?;
        rendered.push_str(
            text.get(frontmatter.start as usize..frontmatter.end as usize)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Frontmatter offset is invalid",
                    )
                })?,
        );
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
    }
    let text = source_text.get(&document.id).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Document text is unavailable",
        )
    })?;
    rendered.push_str(
        text.get(document.preamble.start as usize..document.preamble.end as usize)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Preamble offset is invalid",
                )
            })?,
    );
    append_ancestors(rendered, index, document, section, text)?;
    for (position, chain) in applicability_chains(index, groups, &section.id)
        .into_iter()
        .enumerate()
    {
        if chain.is_empty() {
            continue;
        }
        rendered.push_str(&format!(
            "\n## Applicability context {}\n\n",
            position.saturating_add(1)
        ));
        for link_id in chain {
            let link = index.link(&link_id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Applicability chain contains an unknown link",
                )
            })?;
            let referring = index.section(&link.from_section_id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Normative link has no referring section",
                )
            })?;
            let referring_document = index.document(&referring.document_id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Normative link has no referring document",
                )
            })?;
            let referring_text = source_text.get(&referring_document.id).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Referring document text is unavailable",
                )
            })?;
            rendered.push_str(&format!("Source: {}\n\n", referring_document.origin_path));
            append_document_scope(
                rendered,
                index,
                referring_document,
                referring,
                referring_text,
            )?;
            rendered.push_str(scope_sentence(
                referring_text,
                link.link_byte_span.start as usize,
                link.link_byte_span.end as usize,
            )?);
            rendered.push_str("\n\n");
        }
    }
    Ok(())
}

/// Renders immutable file and ancestor scope for a referring link site.
fn append_document_scope(
    rendered: &mut String,
    index: &FocusAreaIndex,
    document: &IndexedDocument,
    section: &IndexedSection,
    text: &str,
) -> Result<(), AppError> {
    if let Some(frontmatter) = &document.frontmatter {
        rendered.push_str(
            text.get(frontmatter.start as usize..frontmatter.end as usize)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Referring frontmatter offset is invalid",
                    )
                })?,
        );
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
    }
    rendered.push_str(
        text.get(document.preamble.start as usize..document.preamble.end as usize)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Referring preamble offset is invalid",
                )
            })?,
    );
    append_ancestors(rendered, index, document, section, text)
}

/// Returns the paragraph surrounding a referring link from immutable source bytes.
fn scope_sentence(text: &str, start: usize, end: usize) -> Result<&str, AppError> {
    if start > end || end > text.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Normative link byte span is invalid",
        ));
    }
    let before = text.get(..start).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Normative link byte span is invalid",
        )
    })?;
    let after = text.get(end..).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Normative link byte span is invalid",
        )
    })?;
    let paragraph_start = paragraph_start(before);
    let paragraph_end = paragraph_end(after, end, text.len());
    text.get(paragraph_start..paragraph_end).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Normative link byte span is invalid",
        )
    })
}

/// Finds a paragraph start after either LF or CRLF blank lines.
fn paragraph_start(before: &str) -> usize {
    [("\n\n", 2), ("\r\n\r\n", 4)]
        .into_iter()
        .filter_map(|(delimiter, width)| {
            before
                .rfind(delimiter)
                .map(|offset| offset.saturating_add(width))
        })
        .max()
        .unwrap_or(0)
}

/// Finds a paragraph end at either LF or CRLF blank lines.
fn paragraph_end(after: &str, base: usize, fallback: usize) -> usize {
    ["\n\n", "\r\n\r\n"]
        .into_iter()
        .filter_map(|delimiter| {
            after
                .find(delimiter)
                .map(|offset| base.saturating_add(offset))
        })
        .min()
        .unwrap_or(fallback)
}

/// Adds exact ancestor section bodies before the selected descendant.
fn append_ancestors(
    rendered: &mut String,
    index: &FocusAreaIndex,
    document: &IndexedDocument,
    section: &IndexedSection,
    text: &str,
) -> Result<(), AppError> {
    let mut ancestors = Vec::new();
    let mut current = section.parent_section_id.as_deref();
    while let Some(id) = current {
        let ancestor = index.section(id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Section ancestor does not exist",
            )
        })?;
        if ancestor.document_id != document.id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Section ancestor crosses documents",
            ));
        }
        ancestors.push(ancestor);
        current = ancestor.parent_section_id.as_deref();
    }
    for ancestor in ancestors.into_iter().rev() {
        rendered.push_str(
            text.get(ancestor.bytes.start as usize..ancestor.bytes.end as usize)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Ancestor section byte range is invalid",
                    )
                })?,
        );
    }
    Ok(())
}

/// Builds one catalog alternative for every section and full inheritance chain.
fn build_applicability(
    index: &FocusAreaIndex,
    groups: &FocusAreaGroups,
    area: &crate::focus_area_groups::FocusAreaGroup,
) -> Result<Vec<ApplicabilityAlternative>, AppError> {
    let mut result = Vec::new();
    for section_id in &area.section_ids {
        let section = index.section(section_id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus area contains an unknown section",
            )
        })?;
        for chain in applicability_chains(index, groups, section_id) {
            let inherited = inherited_scope(index, section, &chain);
            let selected_override = area.section_overrides.iter().find(|section_override| {
                section_override.section_id == *section_id
                    && section_override.alternative_chain.as_ref() == Some(&chain)
            });
            let (necessary_path_scope, mut uncertainties) =
                if let Some(section_override) = selected_override {
                    (
                        section_override
                            .necessary_path_scope
                            .clone()
                            .or_else(|| inherited.0.clone()),
                        section_override.uncertainties.clone(),
                    )
                } else {
                    inherited.clone()
                };
            for section_override in area.section_overrides.iter().filter(|candidate| {
                candidate.section_id == *section_id && candidate.alternative_chain.is_none()
            }) {
                uncertainties.extend(section_override.uncertainties.iter().cloned());
            }
            result.push(ApplicabilityAlternative {
                section_id: section_id.clone(),
                alternative_chain: chain,
                necessary_path_scope,
                uncertainties,
            });
        }
    }
    Ok(result)
}

/// Derives the direct scope from frontmatter, preamble, and ancestor sections.
fn inherited_scope(
    index: &FocusAreaIndex,
    section: &IndexedSection,
    chain: &[String],
) -> (Option<NecessaryPathScope>, Vec<String>) {
    let mut globs = Vec::new();
    collect_section_scope(index, section, &mut globs);
    for link_id in chain {
        if let Some(referring) = index
            .link(link_id)
            .and_then(|link| index.section(&link.from_section_id))
        {
            collect_section_scope(index, referring, &mut globs);
        }
    }
    globs.sort();
    globs.dedup();
    let scope = (!globs.is_empty()).then_some(NecessaryPathScope {
        base: ".".to_owned(),
        include: globs,
    });
    (scope, Vec::new())
}

/// Adds file, ancestor, and section scope declared on one inheritance segment.
fn collect_section_scope(
    index: &FocusAreaIndex,
    section: &IndexedSection,
    globs: &mut Vec<String>,
) {
    if let Some(document) = index.document(&section.document_id) {
        globs.extend(document.apply_to.iter().cloned());
    }
    globs.extend(section.apply_to.iter().cloned());
    for id in ancestors(section, index) {
        if let Some(ancestor) = index.section(&id) {
            globs.extend(ancestor.apply_to.iter().cloned());
        }
    }
}

/// Returns all enclosing section IDs for one indexed section.
fn ancestors(section: &IndexedSection, index: &FocusAreaIndex) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut current = section.parent_section_id.as_deref();
    while let Some(id) = current {
        result.insert(id.to_owned());
        current = index
            .section(id)
            .and_then(|ancestor| ancestor.parent_section_id.as_deref());
    }
    result
}

/// Hashes index, references, groups, and rendered bytes as one publication identity.
fn publication_digest(
    index_bytes: &[u8],
    groups_bytes: &[u8],
    documents: &BTreeMap<String, Vec<u8>>,
    areas: &[CatalogFocusArea],
    source_directory: &Path,
    index: &FocusAreaIndex,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let mut identities = BTreeMap::new();
    identities.insert(
        "focus-area-index.json".to_owned(),
        bytes_hash(index_bytes).to_ascii_lowercase(),
    );
    identities.insert(
        "focus-area-groups.json".to_owned(),
        bytes_hash(groups_bytes).to_ascii_lowercase(),
    );
    for document in &index.documents {
        let bytes = required_bytes(&source_directory.join(&document.snapshot_path), clock)?;
        identities.insert(
            format!("source/{}", document.snapshot_path),
            bytes_hash(&bytes).to_ascii_lowercase(),
        );
    }
    for (path, bytes) in documents {
        identities.insert(path.clone(), bytes_hash(bytes).to_ascii_lowercase());
    }
    for area in areas {
        identities.insert(
            format!("catalog/{}", area.id),
            bytes_hash(&serde_json::to_vec(area)?).to_ascii_lowercase(),
        );
    }
    Ok(bytes_hash(&serde_json::to_vec(&identities)?).to_ascii_lowercase())
}

/// Reads one required immutable source with the shared-reader policy.
fn required_bytes(path: &Path, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Missing immutable source: {}", path.display()),
        )
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "The test inspects a fixed parent-child fixture"
    )]

    use std::collections::BTreeMap;
    use std::fs;
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use ss_ai_runtime::Clock;

    use super::{
        complete_for_autoreapprove, inherited_scope, publication_digest, render, scope_sentence,
    };
    use crate::focus_area_groups::{FocusAreaGroup, FocusAreaGroups, SectionOverride};
    use crate::focus_area_index::{
        ByteSpan, DisabledRemoteFetcher, FocusAreaIndex, IndexLimits, IndexedDocument,
        IndexedSection, LineSpan, index_sources,
    };
    use crate::focus_area_render::FocusAreaCatalog;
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
            panic!("Publication identity tests never wait");
        }
    }

    #[test]
    fn degraded_publications_cannot_authorize_autoreapproval() {
        let catalog = FocusAreaCatalog {
            schema_version: 1,
            publication_sha256: "a".repeat(64),
            expansion_complete: false,
            degraded: true,
            focus_areas: Vec::new(),
        };
        assert!(!complete_for_autoreapprove(&catalog));
    }

    #[test]
    fn crlf_scope_sentence_stops_at_blank_lines() {
        let text = "Previous chapter.\r\n\r\nCurrent scope [link](target.md).\r\n\r\nNext chapter.";
        let start = text.find("[link]").unwrap();
        let end = start + "[link](target.md)".len();
        assert_eq!(
            scope_sentence(text, start, end).unwrap(),
            "Current scope [link](target.md)."
        );
    }

    #[test]
    fn ancestor_body_scope_is_inherited_for_descendants() {
        let parent = IndexedSection {
            id: "s1".into(),
            document_id: "d1".into(),
            level: 1,
            title: "Rust".into(),
            fragment: "rust".into(),
            bytes: ByteSpan { start: 0, end: 1 },
            lines: LineSpan { start: 1, end: 1 },
            parent_section_id: None,
            apply_to: vec!["**/*.rs".into()],
            link_ids: Vec::new(),
            reachable: true,
        };
        let child = IndexedSection {
            id: "s2".into(),
            document_id: "d1".into(),
            level: 2,
            title: "Errors".into(),
            fragment: "errors".into(),
            bytes: ByteSpan { start: 2, end: 3 },
            lines: LineSpan { start: 2, end: 2 },
            parent_section_id: Some("s1".into()),
            apply_to: Vec::new(),
            link_ids: Vec::new(),
            reachable: true,
        };
        let index = FocusAreaIndex {
            schema_version: 1,
            mode: InstructionSourceMode::AllInstructions,
            truncated: false,
            documents: vec![IndexedDocument {
                id: "d1".into(),
                snapshot_path: "external/a.md".into(),
                origin_root: "external".into(),
                origin_path: "a.md".into(),
                sha256: "a".repeat(64),
                direct: true,
                frontmatter: None,
                preamble: ByteSpan { start: 0, end: 0 },
                apply_to: Vec::new(),
                section_ids: vec!["s1".into(), "s2".into()],
            }],
            sections: vec![parent, child],
            links: Vec::new(),
        };
        let scope = inherited_scope(&index, &index.sections[1], &[]).0.unwrap();
        assert_eq!(scope.include, ["**/*.rs"]);
    }

    #[test]
    fn publication_identity_changes_with_groups_and_reference_bytes() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("refs")).unwrap();
        fs::write(temp.path().join("refs/policy.md"), "policy one").unwrap();
        let index = FocusAreaIndex {
            schema_version: 1,
            mode: InstructionSourceMode::AllInstructions,
            truncated: false,
            documents: vec![IndexedDocument {
                id: "d1".into(),
                snapshot_path: "refs/policy.md".into(),
                origin_root: "remote".into(),
                origin_path: "policy.md".into(),
                sha256: ss_ai_review_context::bytes_hash(b"policy one").to_ascii_lowercase(),
                direct: false,
                frontmatter: None,
                preamble: ByteSpan { start: 0, end: 0 },
                apply_to: Vec::new(),
                section_ids: Vec::new(),
            }],
            sections: Vec::new(),
            links: Vec::new(),
        };
        let first = publication_digest(
            b"index",
            b"groups-one",
            &BTreeMap::default(),
            &[],
            temp.path(),
            &index,
            &FakeClock,
        )
        .unwrap();
        let changed_groups = publication_digest(
            b"index",
            b"groups-two",
            &BTreeMap::default(),
            &[],
            temp.path(),
            &index,
            &FakeClock,
        )
        .unwrap();
        fs::write(temp.path().join("refs/policy.md"), "policy two").unwrap();
        let changed_reference = publication_digest(
            b"index",
            b"groups-one",
            &BTreeMap::default(),
            &[],
            temp.path(),
            &index,
            &FakeClock,
        )
        .unwrap();
        assert_ne!(first, changed_groups);
        assert_ne!(first, changed_reference);
    }

    #[test]
    fn multipath_rendering_preserves_each_complete_referring_context() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("snapshot");
        fs::create_dir_all(source.join("external/root")).unwrap();
        fs::write(
            source.join("external/root/a.instructions.md"),
            "---\napplyTo: \"src/**\"\n---\nPreamble A.\n# Parent A\n\nParent scope A.\n## Child A\napplyTo: \"**/*.rs\"\nScope A requires [shared policy](shared.md#target).\n",
        )
        .unwrap();
        fs::write(
            source.join("external/root/b.instructions.md"),
            "---\napplyTo: \"docs/**\"\n---\nPreamble B.\n# Parent B\n\nParent scope B.\n## Child B\napplyTo: \"**/*.md\"\nScope B consults [shared policy](shared.md#target).\n",
        )
        .unwrap();
        fs::write(
            temp.path().join("shared.md"),
            "# Target\nShared normative body.\n## Child\nChild body.\n",
        )
        .unwrap();
        let snapshot = InstructionSourceSnapshot {
            schema_version: 2,
            snapshot_identity: "epoch".into(),
            revision_id: "10203040".into(),
            source_relative_dir: "is/10203040".into(),
            source_directory: source.display().to_string(),
            mode: InstructionSourceMode::AllInstructions,
            roots: vec![InstructionSourceRoot {
                path: temp.path().display().to_string(),
                prefix: "external/root".into(),
                file_count: 2,
            }],
            repository_root: None,
            external_file_count: 2,
            repository_file_count: 0,
        };
        let index = index_sources(
            &source,
            &snapshot,
            IndexLimits::default(),
            &DisabledRemoteFetcher,
            &FakeClock,
        )
        .unwrap();
        let target = index
            .sections
            .iter()
            .find(|section| section.fragment == "target")
            .unwrap();
        let link_ids = index
            .links
            .iter()
            .filter(|link| {
                link.target_section_ids
                    .iter()
                    .any(|section| section == &target.id)
            })
            .map(|link| link.id.clone())
            .collect::<Vec<_>>();
        let groups = FocusAreaGroups {
            schema_version: 1,
            normative_links: link_ids,
            unresolved_normative_imports: Vec::new(),
            focus_areas: vec![FocusAreaGroup {
                id: "shared".into(),
                title: "Shared".into(),
                section_ids: vec![target.id.clone()],
                section_overrides: vec![SectionOverride {
                    section_id: target.id.clone(),
                    alternative_chain: None,
                    necessary_path_scope: None,
                    uncertainties: vec!["classification remains ambiguous".into()],
                }],
            }],
            excluded_section_ids: index
                .sections
                .iter()
                .filter(|section| {
                    (index
                        .document(&section.document_id)
                        .is_some_and(|document| document.direct))
                        || (section.document_id == target.document_id && section.id != target.id)
                })
                .map(|section| section.id.clone())
                .collect(),
        };
        let index_bytes = serde_json::to_vec(&index).unwrap();
        let groups_bytes = serde_json::to_vec(&groups).unwrap();
        let publication = render(
            &source,
            &index,
            &index_bytes,
            &groups,
            &groups_bytes,
            &FakeClock,
        )
        .unwrap();
        let rendered = String::from_utf8(publication.documents["focus-shared.md"].clone()).unwrap();
        assert_eq!(rendered.matches("## Applicability context").count(), 2);
        for expected in [
            "applyTo: \"src/**\"",
            "applyTo: \"docs/**\"",
            "Preamble A.",
            "Preamble B.",
            "applyTo: \"**/*.rs\"",
            "applyTo: \"**/*.md\"",
            "Parent scope A.",
            "Parent scope B.",
            "Scope A requires [shared policy]",
            "Scope B consults [shared policy]",
        ] {
            assert!(rendered.contains(expected), "missing {expected}");
        }
        assert!(
            publication.catalog.focus_areas[0]
                .applicability
                .iter()
                .all(|alternative| alternative
                    .uncertainties
                    .iter()
                    .any(|value| value == "classification remains ambiguous"))
        );
    }
}

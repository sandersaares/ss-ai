//! Validation and rendering of agent-authored focus-area maps.
#![allow(
    clippy::indexing_slicing,
    reason = "Validated source spans, aligned map arrays, and matching tables bound these indexes"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Counters and fence widths are bounded by allocated inputs and retry limits"
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, powershell_json};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes, rename_directory,
};
use uuid::Uuid;

use crate::focus_area_expansion::{Expansion, ReferenceContextLink, same_reference_uri};
use crate::focus_area_leaf;
use crate::focus_area_source::{SourceSnapshot, Span, decode_text, source_path};
use crate::workflow_plan::parse_json;

/// A map whose source spans and structural constraints have been checked.
///
/// Completeness is checked only when requested at parsing; this type does not
/// retain that distinction. Final rendering requires a complete map.
#[derive(Debug)]
pub struct ValidatedMap {
    value: Value,
    map: Map,
}

/// Agent-assigned category and chapter data.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Map {
    schema_version: u32,
    categories: Vec<Category>,
    chapters: Vec<Chapter>,
}

/// A named group of chapters.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Category {
    pub(crate) id: String,
    pub(crate) title: String,
}

/// A disjoint chapter with its source and alternative contexts.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Chapter {
    pub(crate) id: String,
    pub(crate) category_id: String,
    pub(crate) content: Span,
    pub(crate) sources: Vec<Span>,
    pub(crate) applicability: Vec<Applicability>,
}

/// One agent-authored alternative rather than an inferred intersection.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Applicability {
    pub(crate) effective_scope: String,
    #[serde(default)]
    pub(crate) path_scope: Option<PathScope>,
    pub(crate) declarations: Vec<Span>,
    pub(crate) origins: Vec<String>,
    pub(crate) uncertainties: Vec<Uncertainty>,
}

/// A conservative path-only proof supplied by the agent.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PathScope {
    pub(crate) base: String,
    pub(crate) include: Vec<String>,
}

/// A limitation in a scope judgment and its supporting source spans.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Uncertainty {
    pub(crate) reason: String,
    pub(crate) evidence: Vec<Span>,
}

/// Stores selected lines by their source tree and exact normalized path.
type LineCoverage = HashMap<String, HashMap<String, HashSet<usize>>>;

/// Checks whether any prepared raw line still requires categorization.
fn raw_has_nonblank_lines(sources: &SourceSnapshot) -> bool {
    sources
        .files()
        .filter(|(root, _, _)| *root == "instruction-set-raw")
        .any(|(_, _, lines)| lines.iter().any(|line| !line.trim().is_empty()))
}

impl ValidatedMap {
    /// Validates a complete or partial worker map against one source snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error for schema drift, invalid spans, or incomplete coverage.
    pub fn parse(bytes: &[u8], sources: &SourceSnapshot, complete: bool) -> Result<Self, AppError> {
        let text = decode_text(bytes)?;
        let value = parse_json(text.as_bytes())?;
        Self::from_value(value, sources, complete)
    }

    /// Keeps the original JSON so optional metadata and authored ordering survive.
    fn from_value(
        value: Value,
        sources: &SourceSnapshot,
        complete: bool,
    ) -> Result<Self, AppError> {
        let map: Map = serde_json::from_value(value.clone()).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid focus-area map",
                error,
            )
        })?;
        if map.schema_version != 1
            || map.categories.is_empty() != map.chapters.is_empty()
            || map.categories.is_empty() && (!complete || raw_has_nonblank_lines(sources))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid focus-area map envelope",
            ));
        }
        let mut categories = HashMap::new();
        for category in &map.categories {
            if !valid_id(&category.id)
                || category.title.trim().is_empty()
                || category.title.contains(['\r', '\n'])
                || categories.insert(category.id.as_str(), 0_usize).is_some()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid or duplicate category",
                ));
            }
        }
        let mut ids = HashSet::new();
        let mut content = LineCoverage::new();
        let mut coverage = LineCoverage::new();
        for chapter in &map.chapters {
            if !valid_id(&chapter.id) || !ids.insert(&chapter.id) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid or duplicate chapter",
                ));
            }
            let count = categories
                .get_mut(chapter.category_id.as_str())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Unknown chapter category",
                    )
                })?;
            *count += 1;
            if chapter.content.root != "instruction-set-raw" {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Chapter content must use the raw source",
                ));
            }
            cover(&chapter.content, sources, &mut coverage, Some(&mut content))?;
            if chapter.sources.is_empty() || chapter.applicability.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Chapter requires sources and applicability",
                ));
            }
            for source in &chapter.sources {
                validate_span(source)?;
                sources.span(source)?;
            }
            for context in &chapter.applicability {
                if context.effective_scope.trim().is_empty()
                    || context
                        .origins
                        .iter()
                        .any(|origin| origin.trim().is_empty())
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid applicability prose",
                    ));
                }
                if let Some(scope) = &context.path_scope {
                    validate_path_scope(scope)?;
                    if context.declarations.is_empty() || !context.uncertainties.is_empty() {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Path-only scope requires declarations without uncertainty",
                        ));
                    }
                }
                for span in &context.declarations {
                    cover(span, sources, &mut coverage, None)?;
                }
                for uncertainty in &context.uncertainties {
                    if uncertainty.reason.trim().is_empty() || uncertainty.evidence.is_empty() {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Uncertainty requires a reason and evidence",
                        ));
                    }
                    for span in &uncertainty.evidence {
                        cover(span, sources, &mut coverage, None)?;
                    }
                }
            }
        }
        if categories.values().any(|count| *count == 0) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Category has no chapters",
            ));
        }
        // The workflow bounds reviewer dispatch rather than partial worker maps.
        if complete && categories.len() > 128 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Too many focus-area categories",
            ));
        }
        if complete {
            for (root, path, lines) in sources
                .files()
                .filter(|(root, _, _)| *root == "instruction-set-raw")
            {
                let covered = coverage.get(root).and_then(|files| files.get(path));
                for (index, line) in lines.iter().enumerate() {
                    if !line.trim().is_empty()
                        && !covered.is_some_and(|lines| lines.contains(&(index + 1)))
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            format!("Uncovered raw input line {path}:{}", index + 1),
                        ));
                    }
                }
            }
        }
        Ok(Self { value, map })
    }

    /// Returns the validated original map for downstream authoring.
    #[must_use]
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// Validates direct provenance and referred reference-chain evidence for every chapter.
    ///
    /// Establishes direct provenance from the snapshot, rejects raw-only chapters
    /// outside every claimed reference output, preserves an empty-origin direct
    /// applicability alternative for directly sourced chapters in claimed files, and
    /// requires distinct matching applicability alternatives for every covering
    /// reference chain. Callers must pass the same `SourceSnapshot` used to validate
    /// both this map and `expansion`.
    ///
    /// This checks the recorded origins and declarations, not the meaning of
    /// effective-scope prose or the correctness of an agent's path judgment.
    ///
    /// # Errors
    ///
    /// Returns an error when a raw-only chapter lacks a covering reference, when a
    /// directly sourced chapter in a claimed file lacks a direct applicability
    /// alternative, when a chapter partially overlaps a claimed output, or when
    /// distinct reference chains lack distinct matching applicability alternatives.
    pub fn validate_reference_alternatives(
        &self,
        expansion: &Expansion,
        sources: &SourceSnapshot,
    ) -> Result<(), AppError> {
        for chapter in &self.map.chapters {
            let content_lines = sources.span(&chapter.content)?;
            let direct_source = has_direct_provenance(chapter, content_lines, sources)?;
            let chains = expansion.output_chains_for_span(&chapter.content)?;
            if chains.is_empty() && !direct_source {
                // Direct-source files may have chapters outside fragment-scoped
                // reference claims, but raw-only files have no direct provenance
                // and must not publish unclaimed external guidance.
                let raw_path = sources.raw_chapter_path(&chapter.content.path)?;
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Raw chapter content '{}' for chapter '{}' is not covered by any reference output",
                        raw_path, chapter.id
                    ),
                ));
            }
            // Check once whether a directly sourced chapter in a claimed file retains
            // its direct (empty-origin) applicability alternative so direct guidance
            // is not narrowed. Test `chains` first so `has_output_for_path` runs only
            // when no chain covers the chapter span.
            let file_claimed =
                !chains.is_empty() || expansion.has_output_for_path(&chapter.content.path)?;
            if direct_source
                && file_claimed
                && !chapter
                    .applicability
                    .iter()
                    .any(|alt| alt.origins.is_empty())
            {
                let raw_path = sources.raw_chapter_path(&chapter.content.path)?;
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Raw chapter content '{}' for chapter '{}' lacks a direct applicability alternative",
                        raw_path, chapter.id
                    ),
                    MissingDirectApplicability::new(),
                )
                .into());
            }
            if file_claimed {
                for alternative in &chapter.applicability {
                    if alternative.origins.is_empty() {
                        continue;
                    }
                    let mut backed = false;
                    for chain in &chains {
                        if chain_matches_alternative(chain, alternative)? {
                            backed = true;
                            break;
                        }
                    }
                    if !backed {
                        let raw_path = sources.raw_chapter_path(&chapter.content.path)?;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            format!(
                                "Raw chapter content '{}' for chapter '{}' includes a referral applicability alternative not backed by any covering reference chain",
                                raw_path, chapter.id
                            ),
                        ));
                    }
                }
            }
            if !chains.is_empty()
                && !chains_have_distinct_alternatives(&chains, &chapter.applicability)?
            {
                let raw_path = sources.raw_chapter_path(&chapter.content.path)?;
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Raw chapter content '{}' for chapter '{}' lacks distinct applicability alternatives for its reference chains",
                        raw_path, chapter.id
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// Identifies a directly sourced chapter in a claimed file that dropped its
/// empty-origin direct applicability alternative.
#[ohno::error]
#[display("Direct applicability alternative is missing")]
struct MissingDirectApplicability;

/// Trims leading and trailing blank lines while preserving internal lines.
fn trim_blank_lines(lines: &[String]) -> &[String] {
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(start, |index| index.saturating_add(1));
    lines.get(start..end).unwrap_or(&[])
}

/// Determines whether `chapter` has direct provenance in `instruction-set-source`.
///
/// Uses the unchanged same-path fast path when `instruction-set-source` and
/// `instruction-set-raw` hold identical lines. When preparation moved, split, or
/// edited direct guidance in `instruction-set-raw` (`prepare-focus-areas.md`,
/// `focus-area-format.md`), recovers direct provenance only when ordered,
/// disjoint `instruction-set-source` spans from one original file concatenate
/// verbatim to `content_lines` (allowing boundary blank lines while preserving
/// exact nonblank content and internal whitespace), preventing a referring link
/// citation from claiming an external chapter.
fn has_direct_provenance(
    chapter: &Chapter,
    content_lines: &[String],
    sources: &SourceSnapshot,
) -> Result<bool, AppError> {
    if sources.direct_source_matches_raw(&chapter.content.path)? {
        return Ok(true);
    }
    let direct_spans: Vec<&Span> = chapter
        .sources
        .iter()
        .filter(|source| source.root == "instruction-set-source")
        .collect();
    if direct_spans.is_empty() {
        return Ok(false);
    }
    let expected_path = source_path(&direct_spans[0].path)?;
    let mut previous_end = 0_u64;
    let mut concatenated = Vec::new();
    for span in direct_spans {
        if source_path(&span.path)? != expected_path || span.start_line <= previous_end {
            return Ok(false);
        }
        concatenated.extend_from_slice(sources.span(span)?);
        previous_end = span.end_line;
    }
    Ok(trim_blank_lines(&concatenated) == trim_blank_lines(content_lines))
}

/// A map checked for complete raw input coverage and validated reference
/// provenance before publication rendering.
///
/// A populated map may publish degraded expansion results for ordinary review.
/// Autoreapproval performs a stricter complete-expansion check when consuming
/// the published guidance.
pub(crate) struct CompleteMap(ValidatedMap);

impl CompleteMap {
    /// Performs complete coverage and reference-provenance validation before
    /// allowing publication rendering.
    pub(crate) fn parse(
        bytes: &[u8],
        sources: &SourceSnapshot,
        expansion: &Expansion,
    ) -> Result<Self, AppError> {
        let map = ValidatedMap::parse(bytes, sources, true)?;
        if map.map.categories.is_empty() && !expansion.is_complete() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "An empty focus-area map requires complete expansion",
            ));
        }
        map.validate_reference_alternatives(expansion, sources)?;
        Ok(Self(map))
    }

    /// Parses a complete map without an expansion manifest for isolated
    /// rendering unit tests.
    #[cfg(test)]
    fn parse_without_expansion(bytes: &[u8], sources: &SourceSnapshot) -> Result<Self, AppError> {
        ValidatedMap::parse(bytes, sources, true).map(Self)
    }

    /// Renders the catalog and digest-bound reviewer documents for publication.
    pub(crate) fn render(
        &self,
        sources: &SourceSnapshot,
    ) -> Result<BTreeMap<String, String>, AppError> {
        let mut documents = BTreeMap::new();
        let mut catalog = if self.0.map.categories.is_empty() {
            vec![
                "# Guideline categories".to_owned(),
                "<!-- ss-review empty-focus-areas v1 -->".to_owned(),
            ]
        } else {
            vec!["# Guideline categories".to_owned()]
        };
        for (index, category) in self.0.map.categories.iter().enumerate() {
            let heading = format!("# {}", category.title);
            catalog.push(format!("{heading}\n\nCategory: {}", category.id));
            let mut sections = vec![heading];
            let mut chapter_values = Vec::new();
            for (chapter_index, chapter) in self.0.map.chapters.iter().enumerate() {
                if chapter.category_id != category.id {
                    continue;
                }
                let lines = sources.span(&chapter.content)?;
                let metadata = format_metadata(chapter, sources)?;
                catalog.push(format!(
                    "## {}\n\nContent: {}\n\n{metadata}",
                    chapter.id,
                    label(&chapter.content)?
                ));
                let heading_lines = if atx_heading(&lines[0]) {
                    1
                } else if lines.get(1).is_some_and(|line| setext_heading(line)) {
                    2
                } else {
                    0
                };
                if heading_lines == 0 {
                    sections.push(format!("{metadata}\n\n{}", lines.join("\n")));
                } else {
                    sections.push(format!(
                        "{}\n\n{metadata}\n\n{}",
                        lines[..heading_lines].join("\n"),
                        lines[heading_lines..].join("\n")
                    ));
                }
                chapter_values.push(self.0.value["chapters"][chapter_index].clone());
            }
            let content = normalize_newlines(&format!("{}\n", sections.join("\n\n")));
            let metadata = json!({"schemaVersion": 1, "contentSha256": bytes_hash(content.as_bytes()),
                "map": {"schemaVersion": 1, "categories": [self.0.value["categories"][index].clone()], "chapters": chapter_values}});
            let encoded = base64(powershell_json(&metadata)?.as_bytes());
            let path = format!("focus-areas/focus-{}.md", category.id);
            documents.insert(
                path,
                format!("<!-- ss-review applicability {encoded} -->\n{content}"),
            );
        }
        documents.insert(
            "instruction-set-categories.md".to_owned(),
            normalize_newlines(&format!("{}\n", catalog.join("\n\n"))),
        );
        Ok(documents)
    }

    /// Exposes the validated typed map to read-only sibling workflow diagnostics.
    pub(crate) fn inspection_value(&self) -> &Value {
        &self.0.value
    }

    /// Exposes validated chapters in authored map order to sibling diagnostics.
    pub(crate) fn inspection_chapters(&self) -> &[Chapter] {
        &self.0.map.chapters
    }

    /// Returns the validated category that owns `id`.
    pub(crate) fn inspection_category(&self, id: &str) -> Option<&Category> {
        self.0
            .map
            .categories
            .iter()
            .find(|category| category.id == id)
    }
}

/// Validates the lower-case identifiers used in generated filenames.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Matches chains to distinct alternatives without merging inherited contexts.
fn chains_have_distinct_alternatives(
    chains: &[Vec<ReferenceContextLink>],
    alternatives: &[Applicability],
) -> Result<bool, AppError> {
    let mut candidates = Vec::with_capacity(chains.len());
    let mut distinct = Vec::with_capacity(chains.len());
    for chain in chains {
        if distinct.contains(&chain.as_slice()) {
            continue;
        }
        distinct.push(chain.as_slice());
        let mut matching = Vec::new();
        for (index, alternative) in alternatives.iter().enumerate() {
            if chain_matches_alternative(chain, alternative)? {
                matching.push(index);
            }
        }
        candidates.push(matching);
    }

    // The bipartite graph connects chains to their compatible alternatives.
    // `assigned` maps alternatives to chains; `parents` maps a displaced chain
    // to the preceding chain and their contested alternative. Reversing a path
    // to a free alternative adds a pairing without losing earlier pairings.
    // See https://en.wikipedia.org/wiki/Maximum_bipartite_matching#Algorithms
    let mut assigned: Vec<Option<usize>> = vec![None; alternatives.len()];
    let mut parents = vec![None; candidates.len()];
    let mut visited = vec![false; candidates.len()];
    let mut queue = Vec::with_capacity(candidates.len());
    for first in 0..candidates.len() {
        parents.fill(None);
        visited.fill(false);
        queue.clear();
        queue.push(first);
        visited[first] = true;
        let mut free = None;
        // Each chain can enter the queue at most once.
        for next in 0..candidates.len() {
            let Some(&chain) = queue.get(next) else {
                break;
            };
            for &alternative in &candidates[chain] {
                if let Some(previous) = assigned[alternative] {
                    if !visited[previous] {
                        visited[previous] = true;
                        parents[previous] = Some((chain, alternative));
                        queue.push(previous);
                    }
                } else {
                    free = Some((chain, alternative));
                    break;
                }
            }
            if free.is_some() {
                break;
            }
        }
        let Some((mut chain, mut alternative)) = free else {
            return Ok(false);
        };
        // The predecessor path cannot contain more chains than the graph.
        for _ in 0..candidates.len() {
            assigned[alternative] = Some(chain);
            let Some((parent, previous_alternative)) = parents[chain] else {
                break;
            };
            chain = parent;
            alternative = previous_alternative;
        }
        debug_assert!(
            parents[chain].is_none(),
            "Matching predecessor path is cyclic"
        );
        #[cfg(debug_assertions)]
        {
            for processed in 0..=first {
                debug_assert_eq!(
                    assigned
                        .iter()
                        .filter(|&&value| value == Some(processed))
                        .count(),
                    1,
                    "Each processed chain must have one alternative"
                );
            }
            for (alternative, chain) in assigned.iter().enumerate() {
                if let Some(chain) = chain {
                    debug_assert!(candidates[*chain].contains(&alternative));
                }
            }
        }
    }
    Ok(true)
}

/// Checks ordered canonical origins and inherited declaration coverage.
fn chain_matches_alternative(
    chain: &[ReferenceContextLink],
    alternative: &Applicability,
) -> Result<bool, AppError> {
    let mut origins = alternative.origins.iter();
    for link in chain {
        if !origins.any(|origin| same_origin(origin, &link.uri)) {
            return Ok(false);
        }
        for declaration in &link.declarations {
            if !declarations_cover(declaration, &alternative.declarations)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Allows alternate separators for local locations while keeping URI spelling exact.
fn same_origin(origin: &str, canonical: &str) -> bool {
    same_reference_uri(origin, canonical)
}

/// Accepts exact, enclosing, or split spans covering the original declaration.
fn declarations_cover(required: &Span, declarations: &[Span]) -> Result<bool, AppError> {
    let required_path = source_path(&required.path)?;
    let mut covered = required.start_line.saturating_sub(1);
    // Each successful extension uses a declaration with a greater end line,
    // so the number of declarations bounds the number of extensions.
    for _ in declarations {
        if covered >= required.end_line {
            return Ok(true);
        }
        let mut next = covered;
        for declaration in declarations {
            if declaration.root == required.root
                && source_path(&declaration.path)? == required_path
                && declaration.start_line <= covered.saturating_add(1)
            {
                next = next.max(declaration.end_line);
            }
        }
        if next == covered {
            return Ok(false);
        }
        covered = next;
    }
    Ok(covered >= required.end_line)
}

/// Checks the supported glob language without making scope judgments.
fn validate_path_scope(scope: &PathScope) -> Result<(), AppError> {
    let valid_base = scope.base == "."
        || scope.base.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b' ' | b'-'))
        });
    let mut unique = HashSet::new();
    if !valid_base || scope.include.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid path scope",
        ));
    }

    for pattern in &scope.include {
        if !unique.insert(pattern)
            || pattern.split('/').any(|part| {
                matches!(part, "" | "." | "..")
                    || (part.contains("**") && part != "**")
                    || !part.bytes().all(|ch| {
                        ch.is_ascii_alphanumeric()
                            || matches!(ch, b'_' | b'.' | b'*' | b'?' | b' ' | b'-')
                    })
            })
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unsupported path-scope pattern",
            ));
        }
    }
    Ok(())
}

/// Reads validated applicability metadata from an assembled focus area.
///
/// Unmapped, hand-authored focus areas return `None`; malformed metadata fails
/// rather than silently losing a scope alternative.
pub fn read_applicability(text: &str) -> Result<Option<Value>, AppError> {
    const PREFIX: &str = "<!-- ss-review applicability ";

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if !normalized.starts_with("<!-- ss-review applicability") {
        return Ok(None);
    }
    let rest = normalized
        .strip_prefix(PREFIX)
        .ok_or_else(|| invalid("Malformed applicability metadata"))?;
    let (encoded, content) = rest
        .split_once(" -->\n")
        .ok_or_else(|| invalid("Malformed applicability metadata"))?;
    let metadata = BASE64_STANDARD
        .decode(encoded)
        .map_err(|error| invalid(format!("Invalid applicability metadata encoding: {error}")))?;
    let metadata = parse_json(&metadata)?;
    let envelope = metadata
        .as_object()
        .ok_or_else(|| invalid("Invalid applicability metadata envelope"))?;
    if envelope
        .keys()
        .any(|key| !["schemaVersion", "contentSha256", "map"].contains(&key.as_str()))
        || envelope.len() != 3
        || envelope.get("schemaVersion") != Some(&json!(1))
        || envelope.get("contentSha256").and_then(Value::as_str)
            != Some(bytes_hash(content.as_bytes()).as_str())
    {
        return Err(invalid("Stale applicability metadata"));
    }
    let value = envelope
        .get("map")
        .ok_or_else(|| invalid("Missing applicability map"))?;
    validate_applicability_map(value)?;
    Ok(Some(value.clone()))
}

/// Checks embedded applicability metadata before consumers trust its scope.
pub(crate) fn validate_applicability_map(value: &Value) -> Result<(), AppError> {
    let map: Map = serde_json::from_value(value.clone()).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid embedded applicability map",
            error,
        )
    })?;
    if map.schema_version != 1 || map.categories.len() != 1 || map.chapters.is_empty() {
        return Err(invalid("Invalid embedded applicability map"));
    }
    let category = &map.categories[0];
    if !valid_id(&category.id)
        || category.title.trim().is_empty()
        || category.title.contains(['\r', '\n'])
    {
        return Err(invalid("Invalid embedded applicability category"));
    }
    let mut chapter_ids = HashSet::new();
    for chapter in &map.chapters {
        if !valid_id(&chapter.id)
            || chapter.category_id != category.id
            || !chapter_ids.insert(chapter.id.as_str())
            || chapter.sources.is_empty()
            || chapter.applicability.is_empty()
        {
            return Err(invalid("Invalid embedded applicability chapter"));
        }
        if chapter.content.root != "instruction-set-raw" {
            return Err(invalid("Chapter content must use the raw source"));
        }
        validate_span(&chapter.content)?;
        for source in &chapter.sources {
            validate_span(source)?;
        }
        for context in &chapter.applicability {
            if context.effective_scope.trim().is_empty()
                || context
                    .origins
                    .iter()
                    .any(|origin| origin.trim().is_empty())
                || context.uncertainties.iter().any(|uncertainty| {
                    uncertainty.reason.trim().is_empty() || uncertainty.evidence.is_empty()
                })
            {
                return Err(invalid("Invalid embedded applicability alternative"));
            }
            for declaration in &context.declarations {
                validate_span(declaration)?;
            }
            for uncertainty in &context.uncertainties {
                for span in &uncertainty.evidence {
                    validate_span(span)?;
                }
            }
        }
    }
    for chapter in &map.chapters {
        for context in &chapter.applicability {
            if let Some(scope) = &context.path_scope {
                validate_path_scope(scope)?;
            }
        }
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}

/// Checks provenance independently of a source snapshot before metadata becomes trusted.
fn validate_span(span: &Span) -> Result<(), AppError> {
    if !matches!(
        span.root.as_str(),
        "instruction-set-source" | "instruction-set-raw"
    ) || span.start_line == 0
        || span.end_line < span.start_line
    {
        return Err(invalid("Invalid applicability span"));
    }
    source_path(&span.path)?;
    Ok(())
}

/// Accumulates context coverage separately from non-overlapping chapter content.
fn cover(
    span: &Span,
    sources: &SourceSnapshot,
    coverage: &mut LineCoverage,
    content: Option<&mut LineCoverage>,
) -> Result<(), AppError> {
    validate_span(span)?;
    sources.span(span)?;
    let path = source_path(&span.path)?;
    let first = usize::try_from(span.start_line).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid line",
            error,
        )
    })?;
    let last = usize::try_from(span.end_line).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid line",
            error,
        )
    })?;
    let covered = coverage
        .entry(span.root.clone())
        .or_default()
        .entry(path.clone())
        .or_default();
    let mut content = content.map(|content| {
        content
            .entry(span.root.clone())
            .or_default()
            .entry(path)
            .or_default()
    });
    for line in first..=last {
        if let Some(content) = content.as_deref_mut()
            && !content.insert(line)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Overlapping chapter content",
            ));
        }
        covered.insert(line);
    }
    Ok(())
}

/// Identifies an exact source selection in the generated metadata.
fn label(span: &Span) -> Result<String, AppError> {
    Ok(format!(
        "{}\\{}:{}-{}",
        span.root,
        source_path(&span.path)?,
        span.start_line,
        span.end_line
    ))
}

/// Quotes verbatim source text without letting its backticks close the fence.
fn quote(text: &str) -> String {
    let mut run = 0;
    let mut longest = 0;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}\n{text}\n{fence}")
}

/// Renders all source and applicability context adjacent to its chapter.
fn format_metadata(chapter: &Chapter, sources: &SourceSnapshot) -> Result<String, AppError> {
    let mut parts = vec!["<!-- ss-review scope metadata -->".to_owned()];
    for source in &chapter.sources {
        let lines = sources.span(source)?;
        let heading = lines
            .iter()
            .find(|line| !line.trim().is_empty())
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Source span is blank",
                )
            })?;
        parts.push(format!("Source: {}", label(source)?));
        parts.push(quote(heading));
    }
    for (index, context) in chapter.applicability.iter().enumerate() {
        parts.push(format!("Applicability alternative {}:", index + 1));
        parts.push(format!("Effective scope: {}", context.effective_scope));
        if context.declarations.is_empty() {
            parts.push("Scope declarations: None declared.".to_owned());
        } else {
            parts.push("Scope declarations:".to_owned());
            for span in &context.declarations {
                parts.push(label(span)?);
                parts.push(quote(&sources.span(span)?.join("\n")));
            }
        }
        if context.origins.is_empty() {
            parts.push("Reference origins: None (direct guidance).".to_owned());
        } else {
            parts.push(format!(
                "Reference origins:\n{}",
                context.origins.join("\n")
            ));
        }
        if context.uncertainties.is_empty() {
            parts.push("Scope uncertainty: None recorded.".to_owned());
        } else {
            for uncertainty in &context.uncertainties {
                parts.push(format!("Scope uncertainty: {}", uncertainty.reason));
                for span in &uncertainty.evidence {
                    parts.push(label(span)?);
                    parts.push(quote(&sources.span(span)?.join("\n")));
                }
            }
        }
    }
    parts.push("<!-- end ss-review scope metadata -->".to_owned());
    Ok(parts.join("\n\n"))
}

/// Recognizes an ATX heading only at the beginning of the selected span.
fn atx_heading(line: &str) -> bool {
    let count = line.bytes().take_while(|byte| *byte == b'#').count();
    (1..=6).contains(&count)
        && line
            .as_bytes()
            .get(count)
            .is_some_and(|ch| matches!(ch, b' ' | b'\t'))
}

/// Recognizes the underline of a setext heading.
fn setext_heading(line: &str) -> bool {
    let line = line.trim_matches([' ', '\t']);
    !line.is_empty() && (line.bytes().all(|ch| ch == b'=') || line.bytes().all(|ch| ch == b'-'))
}

/// Normalizes all generated document line endings.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Encodes applicability metadata in the standard padded base64 alphabet.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();
    // RFC 4648 section 4 groups three bytes into four six-bit alphabet indexes.
    // Missing bytes contribute zero bits to the final index; indexes without
    // input bits become padding instead: https://www.rfc-editor.org/rfc/rfc4648.html#section-4
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or(0);
        let c = chunk.get(2).copied().unwrap_or(0);
        result.push(char::from(DIGITS[usize::from(a >> 2)]));
        result.push(char::from(DIGITS[usize::from(((a & 3) << 4) | (b >> 4))]));
        result.push(if chunk.len() > 1 {
            char::from(DIGITS[usize::from(((b & 15) << 2) | (c >> 6))])
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            char::from(DIGITS[usize::from(c & 63)])
        } else {
            '='
        });
    }
    result
}

/// A typed map authoring operation.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants define the supported operations"
)]
pub enum MapOperation {
    /// Record that complete preparation intentionally produced no chapters.
    Empty,
    /// Merge a complete worker map without replacing conflicting chapters.
    Append(Vec<u8>),
    /// Replace named chapters from a validated worker map.
    Replace {
        /// Complete replacement contribution.
        bytes: Vec<u8>,
        /// Chapters to remove before applying replacement chapters.
        remove_chapter_ids: Vec<String>,
    },
    /// Remove named chapters without adding a replacement contribution.
    Remove {
        /// Existing chapters to remove atomically.
        chapter_ids: Vec<String>,
    },
    /// Move all chapters of a category into a named destination category.
    Regroup {
        /// Existing category.
        category_id: String,
        /// Destination category.
        new_category_id: String,
        /// Destination category title.
        title: String,
    },
}

/// Validates a worker map while retaining the coordinated source generation.
///
/// # Errors
///
/// Returns an error for invalid sources, missing maps, or invalid map contents.
pub fn validate(
    session: &Path,
    map_path: &Path,
    clock: &dyn Clock,
    complete: bool,
) -> Result<Value, AppError> {
    let _source_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    let sources = SourceSnapshot::read(session, clock)?;
    let bytes = read_bytes(map_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area map is missing",
        )
    })?;
    let map = ValidatedMap::parse(&bytes, &sources, complete)?;
    Ok(
        json!({"status": "Valid", "categoryCount": map.map.categories.len(), "chapterCount": map.map.chapters.len()}),
    )
}

/// Authors a map under its record lock without overwriting conflicting work.
///
/// # Errors
///
/// Returns an error for invalid input, conflicting contributions, or I/O errors.
pub fn update(
    session: &Path,
    path: &Path,
    operation: MapOperation,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reject_reserved_map_path(session, path)?;
    let _source_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    let transaction = if matches!(
        &operation,
        MapOperation::Regroup { .. } | MapOperation::Remove { .. }
    ) {
        FileTransaction::open_existing_parent(path, clock)?
    } else {
        FileTransaction::open(path, clock)?
    };
    let sources = SourceSnapshot::read(session, clock)?;
    let empty = matches!(&operation, MapOperation::Empty);
    let mut document = if let Some(bytes) = transaction.read_bytes()? {
        ValidatedMap::parse(&bytes, &sources, empty)?.value
    } else {
        json!({"schemaVersion": 1, "categories": [], "chapters": []})
    };
    match operation {
        MapOperation::Empty => {
            if !document["categories"].as_array().is_some_and(Vec::is_empty)
                || !document["chapters"].as_array().is_some_and(Vec::is_empty)
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot replace a non-empty focus-area map with an empty map",
                ));
            }
            let expansion = read_bytes(&session.join("focus-area-expansion-status.json"), clock)?
                .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Expansion manifest is missing",
                )
            })?;
            let expansion = Expansion::parse(&expansion, &sources, true)?;
            if !expansion.is_complete() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area expansion is degraded; incomplete guidance cannot authorize reapproval",
                ));
            }
            if raw_has_nonblank_lines(&sources) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot record an empty focus-area map while raw guidance remains",
                ));
            }
            document = json!({"schemaVersion": 1, "categories": [], "chapters": []});
        }
        MapOperation::Append(bytes) => {
            let incoming = ValidatedMap::parse(&bytes, &sources, false)?.value;
            merge_map(&mut document, &incoming, false)?;
        }
        MapOperation::Replace {
            bytes,
            remove_chapter_ids,
        } => {
            let incoming = ValidatedMap::parse(&bytes, &sources, false)?.value;
            validate_removable_chapter_ids(
                &incoming,
                &remove_chapter_ids,
                "Cannot replace and remove the same chapter",
            )?;
            if !remove_chapter_ids.is_empty() {
                remove_chapters(&mut document, &remove_chapter_ids)?;
            }
            merge_map(&mut document, &incoming, true)?;
        }
        MapOperation::Remove { chapter_ids } => {
            remove_chapters(&mut document, &chapter_ids)?;
            prune_unused_categories(&mut document)?;
        }
        MapOperation::Regroup {
            category_id,
            new_category_id,
            title,
        } => regroup(&mut document, &category_id, &new_category_id, &title)?,
    }
    let validated = ValidatedMap::from_value(document, &sources, empty)?;
    let result = json!({"status": "Recorded", "categoryCount": validated.map.categories.len(),
            "chapterCount": validated.map.chapters.len()});
    // Verification publication takes the same map sibling lock. Retaining this
    // transaction through inspection and commit prevents repair from invalidating
    // a newly published pending verification batch.
    focus_area_leaf::ensure_no_outstanding_verification_batches(
        path.parent().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Map path has no parent",
            )
        })?,
        clock,
    )?;
    transaction.write_bytes(powershell_json(&validated.value)?.as_bytes())?;
    Ok(result)
}

/// Removes named chapters while preserving authored ordering and unrelated JSON.
fn remove_chapters(document: &mut Value, chapter_ids: &[String]) -> Result<(), AppError> {
    validate_chapter_ids(chapter_ids)?;
    let chapters = document["chapters"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?;
    let known: HashSet<_> = chapters
        .iter()
        .filter_map(|chapter| chapter["id"].as_str())
        .collect();
    if chapter_ids
        .iter()
        .any(|chapter_id| !known.contains(chapter_id.as_str()))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unknown chapter removal",
        ));
    }
    let removed: HashSet<_> = chapter_ids.iter().map(String::as_str).collect();
    document["chapters"]
        .as_array_mut()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?
        .retain(|chapter| {
            chapter["id"]
                .as_str()
                .is_none_or(|chapter_id| !removed.contains(chapter_id))
        });
    Ok(())
}

/// Removes categories that no retained chapter references.
fn prune_unused_categories(document: &mut Value) -> Result<(), AppError> {
    let used: HashSet<_> = document["chapters"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?
        .iter()
        .filter_map(|chapter| chapter["categoryId"].as_str().map(str::to_owned))
        .collect();
    document["categories"]
        .as_array_mut()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing categories"))?
        .retain(|category| category["id"].as_str().is_some_and(|id| used.contains(id)));
    Ok(())
}

/// Rejects malformed or repeated chapter identities before any map mutation.
fn validate_chapter_ids(chapter_ids: &[String]) -> Result<(), AppError> {
    if chapter_ids.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Chapter removal requires at least one chapter ID",
        ));
    }
    let mut unique = HashSet::new();
    if chapter_ids
        .iter()
        .any(|chapter_id| !valid_id(chapter_id) || !unique.insert(chapter_id.as_str()))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid or duplicate chapter removal",
        ));
    }
    Ok(())
}

/// Rejects replacement contributions that also name one chapter for removal.
fn validate_removable_chapter_ids(
    incoming: &Value,
    chapter_ids: &[String],
    conflict_message: &str,
) -> Result<(), AppError> {
    if chapter_ids.is_empty() {
        return Ok(());
    }
    validate_chapter_ids(chapter_ids)?;
    let incoming_ids: HashSet<_> = incoming["chapters"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?
        .iter()
        .filter_map(|chapter| chapter["id"].as_str())
        .collect();
    if chapter_ids
        .iter()
        .any(|chapter_id| incoming_ids.contains(chapter_id.as_str()))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            conflict_message,
        ));
    }
    Ok(())
}

/// Prevents recursive locks and map writes into another protected resource.
fn reject_reserved_map_path(session: &Path, path: &Path) -> Result<(), AppError> {
    if !session.is_absolute() || !path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Session and map paths must be absolute",
        ));
    }
    let session = fs::canonicalize(session).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve session directory",
            error,
        )
    })?;
    let parent = path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Map path has no parent",
        )
    })?;
    let mut existing = parent;
    while !existing.exists() {
        existing = existing.parent().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Map path has no existing ancestor",
            )
        })?;
    }
    let existing = fs::canonicalize(existing).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve map directory",
            error,
        )
    })?;
    for protected in [
        "instruction-set-source",
        "instruction-set-raw",
        "focus-areas",
    ] {
        let directory = session.join(protected);
        if fs::canonicalize(directory).is_ok_and(|directory| existing.starts_with(directory)) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Map path is inside a protected resource",
            ));
        }
    }
    if existing == session && parent.exists() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if matches!(
            name,
            "focus-area-cache-operation"
                | "focus-area-cache-operation.lock"
                | "focus-areas"
                | "focus-areas.lock"
                | "focus-area-expansion-status.json"
                | "focus-area-expansion-status.json.lock"
        ) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Map path aliases a protected resource",
            ));
        }
    }
    Ok(())
}

/// Merges only exact chapter retries and requires explicit replacements.
fn merge_map(document: &mut Value, incoming: &Value, replace: bool) -> Result<(), AppError> {
    let categories = incoming["categories"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing categories"))?;
    for category in categories {
        let current = document["categories"]
            .as_array_mut()
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing categories"))?;
        if let Some(existing) = current
            .iter()
            .find(|existing| existing["id"] == category["id"])
        {
            if existing["title"] != category["title"] {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Conflicting category title",
                ));
            }
        } else {
            current.push(category.clone());
        }
    }
    let chapters = incoming["chapters"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?;
    for chapter in chapters {
        let current = document["chapters"]
            .as_array_mut()
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?;
        if let Some(existing) = current
            .iter_mut()
            .find(|existing| existing["id"] == chapter["id"])
        {
            if replace {
                *existing = chapter.clone();
            } else if existing != chapter {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Conflicting chapter",
                ));
            }
        } else if replace {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot replace an unknown chapter",
            ));
        } else {
            current.push(chapter.clone());
        }
    }
    prune_unused_categories(document)
}

/// Changes only category assignments and preserves all authored provenance.
fn regroup(document: &mut Value, old: &str, new: &str, title: &str) -> Result<(), AppError> {
    if !valid_id(old) || !valid_id(new) || title.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid category regrouping",
        ));
    }
    let categories = document["categories"]
        .as_array_mut()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing categories"))?;
    if !categories.iter().any(|category| category["id"] == old) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unknown source category",
        ));
    }
    categories.retain(|category| category["id"] != old && category["id"] != new);
    categories.push(json!({"id": new, "title": title}));
    for chapter in document["chapters"]
        .as_array_mut()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?
    {
        if chapter["categoryId"] == old {
            chapter["categoryId"] = json!(new);
        }
    }
    Ok(())
}

/// Assembles a complete map and publishes its paired artifacts under their lock.
///
/// # Errors
///
/// Returns an error for invalid or unfinished inputs and for publication failures.
pub fn assemble(session: &Path, map_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    // The generation hierarchy is operation -> artifact tree -> canonical map.
    // Keeping these locks through parsing and publication prevents readers from
    // combining a coherent artifact tree with bytes from another map transaction.
    let _source_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    let _artifact_lock = ResourceLock::open_existing_parent(
        &session.join("focus-areas"),
        LockMode::Exclusive,
        clock,
    )?;
    // Assembly follows the generation lock order: operation, artifact tree,
    // then the canonical map. Map writers hold the same map resource lock
    // through publication, so readers never mix an old parse with new bytes.
    let canonical_map = fs::canonicalize(map_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve focus-area map",
            error,
        )
    })?;
    let _map_lock = ResourceLock::open(&canonical_map, LockMode::Shared, clock)?;
    let sources = SourceSnapshot::read(session, clock)?;
    let expansion = read_bytes(&session.join("focus-area-expansion-status.json"), clock)?
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion manifest is missing",
            )
        })?;
    let expansion = Expansion::parse(&expansion, &sources, true)?;
    let map = read_bytes(&canonical_map, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area map is missing",
        )
    })?;
    let map_sha256 = bytes_hash(&map).to_ascii_lowercase();
    let map = CompleteMap::parse(&map, &sources, &expansion)?;
    let documents = map.render(&sources)?;
    publish_documents(session, &documents, clock)?;
    let outputs_sha256 = crate::focus_area_generation::assembled_outputs_digest_from_map_sha256(
        session,
        &map_sha256,
        clock,
    )?;
    Ok(
        json!({"status": "Assembled", "categoryCount": map.0.map.categories.len(), "chapterCount": map.0.map.chapters.len(), "mapSha256": map_sha256, "outputsSha256": outputs_sha256}),
    )
}

/// Ensures an existing artifact tree cannot redirect installation through links.
fn reject_links(path: &Path) -> Result<(), AppError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect artifacts",
                error,
            )
            .into());
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Artifacts must not contain links",
        ));
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect artifacts",
                error,
            )
        })? {
            let entry = entry.map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect artifact entry",
                    error,
                )
            })?;
            reject_links(&entry.path())?;
        }
    }
    Ok(())
}

/// Allocates a collision-safe sibling directory without deleting another writer's work.
#[expect(
    clippy::create_dir,
    reason = "An existing staging directory must not be reused"
)]
fn staging_directory(session: &Path) -> Result<PathBuf, AppError> {
    loop {
        let path = session.join(format!(".focus-area-assembly-{}", Uuid::new_v4()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot create assembly staging",
                    error,
                )
                .into());
            }
        }
    }
}

/// Supplies file operations to the artifact transaction.
trait AssemblyStorage {
    fn validate(&self, path: &Path) -> Result<(), AppError>;
    fn create_staging(&self, session: &Path) -> Result<PathBuf, AppError>;
    fn create_focus_directory(&self, path: &Path) -> Result<(), AppError>;
    fn write(&self, path: &Path, text: &str) -> Result<(), AppError>;
    fn exists(&self, path: &Path) -> bool;
    fn rename(&self, from: &Path, to: &Path) -> Result<(), AppError>;
}

/// Performs assembly effects on the filesystem with the runtime's wait policy.
struct FileAssemblyStorage<'a> {
    clock: &'a dyn Clock,
}

impl AssemblyStorage for FileAssemblyStorage<'_> {
    fn validate(&self, path: &Path) -> Result<(), AppError> {
        reject_links(path)
    }

    fn create_staging(&self, session: &Path) -> Result<PathBuf, AppError> {
        staging_directory(session)
    }

    #[expect(
        clippy::create_dir,
        reason = "The staging subdirectory must be newly created"
    )]
    fn create_focus_directory(&self, path: &Path) -> Result<(), AppError> {
        fs::create_dir(path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot stage focus areas",
                error,
            )
            .into()
        })
    }

    fn write(&self, path: &Path, text: &str) -> Result<(), AppError> {
        fs::write(path, text.as_bytes()).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot stage focus document",
                error,
            )
            .into()
        })
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), AppError> {
        // Access-denied retries are specific to directory handles; file moves
        // retain the existing narrow filesystem transaction behavior.
        if fs::symlink_metadata(from)?.is_dir() {
            rename_directory(from, to, self.clock)
        } else {
            retry_contention(self.clock, || fs::rename(from, to))
        }
    }
}

/// Publishes through the same transaction used by simulated filesystem tests.
fn publish_documents(
    session: &Path,
    documents: &BTreeMap<String, String>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    publish_with_storage(session, documents, &FileAssemblyStorage { clock })
}

/// Installs both staged outputs and preserves backups when rollback fails.
fn publish_with_storage(
    session: &Path,
    documents: &BTreeMap<String, String>,
    storage: &impl AssemblyStorage,
) -> Result<(), AppError> {
    let artifacts = ["focus-areas", "instruction-set-categories.md"];
    for artifact in artifacts {
        storage.validate(&session.join(artifact))?;
    }
    let staging = storage.create_staging(session)?;
    (|| {
        storage.create_focus_directory(&staging.join("focus-areas"))?;
        for (path, text) in documents {
            storage.write(&staging.join(path), text)?;
        }
        let mut backed_up = Vec::new();
        let mut installed = Vec::new();
        for artifact in artifacts {
            let destination = session.join(artifact);
            let backup = staging.join(format!("backup-{artifact}"));
            let install = (|| {
                if storage.exists(&destination) {
                    storage.rename(&destination, &backup)?;
                    backed_up.push(artifact);
                }
                storage.rename(&staging.join(artifact), &destination)?;
                installed.push(artifact);
                Ok::<(), AppError>(())
            })();
            if let Err(error) = install {
                if let Err(rollback) =
                    rollback_assembly(session, &staging, &installed, &backed_up, storage)
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Io,
                        format!(
                            "Assembly failed: {error}; rollback failed: {rollback}; backups remain at {}",
                            staging.display()
                        ),
                    ));
                }
                return Err(error);
            }
        }
        Ok(())
    })()
}

/// Moves newly installed artifacts to staging before restoring backups.
fn rollback_assembly(
    session: &Path,
    staging: &Path,
    installed: &[&str],
    backed_up: &[&str],
    storage: &impl AssemblyStorage,
) -> Result<(), AppError> {
    for artifact in installed.iter().rev() {
        storage.rename(&session.join(artifact), &staging.join(artifact))?;
    }
    for artifact in backed_up.iter().rev() {
        storage.rename(
            &staging.join(format!("backup-{artifact}")),
            &session.join(artifact),
        )?;
    }
    Ok(())
}

/// Retries regular-file sharing conflicts while retaining the transaction lock.
pub(crate) fn retry_contention(
    clock: &dyn Clock,
    mut operation: impl FnMut() -> io::Result<()>,
) -> Result<(), AppError> {
    // Match the runtime's bounded contention budget for coordinated filesystem work.
    const ATTEMPTS: u32 = 6_000;
    const INTERVAL: Duration = Duration::from_millis(50);
    for attempt in 0..ATTEMPTS {
        match operation() {
            Ok(()) => return Ok(()),
            Err(error) => {
                let contention = error.kind() == ErrorKind::WouldBlock
                    || cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33));
                if !contention || attempt + 1 == ATTEMPTS {
                    return Err(caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Cannot publish focus artifacts",
                        error,
                    )
                    .into());
                }
                clock.wait(INTERVAL)?;
            }
        }
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Io,
        "Focus artifact contention retry limit reached",
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(
    clippy::assertions_on_result_states,
    reason = "Boolean result checks make scenario matrices concise"
)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::{Value, json, to_vec};
    use ss_ai_runtime::Clock;

    use super::{
        AssemblyStorage, CompleteMap, ValidatedMap, base64, merge_map, publish_with_storage, quote,
        regroup, retry_contention, same_origin, staging_directory,
    };
    use crate::focus_area_expansion::Expansion;
    use crate::focus_area_source::SourceSnapshot;

    #[test]
    fn regular_file_renames_retry_only_contention() {
        struct TestClock(Cell<usize>);

        impl Clock for TestClock {
            fn now(&self) -> Timestamp {
                Timestamp::UNIX_EPOCH
            }

            fn wait(&self, _: Duration) -> Result<(), AppError> {
                self.0.set(self.0.get() + 1);
                Ok(())
            }
        }

        let clock = TestClock(Cell::new(0));
        let attempts = Cell::new(0);
        retry_contention(&clock, || {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                #[cfg(windows)]
                {
                    Err(io::Error::from_raw_os_error(32))
                }
                #[cfg(not(windows))]
                {
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                }
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(clock.0.get(), 1);

        let error = retry_contention(&clock, || {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::Io
        );
        assert_eq!(clock.0.get(), 1);
    }

    #[test]
    fn reference_fragments_compare_without_normalizing_fragment_separators() {
        assert!(same_origin(r"policy\guide.md", "policy/guide.md"));
        assert!(!same_origin(r"policy.md#a\b", "policy.md#a/b"));
        assert!(!same_origin(
            r"https://example.invalid/a\b",
            "https://example.invalid/a/b"
        ));
    }

    /// Simulates files and directories while injecting failures at named effects.
    #[derive(Default)]
    struct SimulatedStorage {
        entries: RefCell<BTreeMap<PathBuf, String>>,
        failures: RefCell<Vec<(&'static str, PathBuf, usize)>>,
    }

    impl SimulatedStorage {
        fn initial() -> Self {
            let storage = Self::default();
            let mut entries = storage.entries.borrow_mut();
            entries.insert(PathBuf::from("/session/focus-areas"), "directory".into());
            entries.insert(
                PathBuf::from("/session/focus-areas/old.md"),
                "old focus".into(),
            );
            entries.insert(
                PathBuf::from("/session/instruction-set-categories.md"),
                "old catalog".into(),
            );
            drop(entries);
            storage
        }

        fn fail_once(&self, operation: &'static str, path: &str) {
            self.failures
                .borrow_mut()
                .push((operation, PathBuf::from(path), 0));
        }

        fn fail_once_after(&self, operation: &'static str, path: &str, successful_calls: usize) {
            self.failures
                .borrow_mut()
                .push((operation, PathBuf::from(path), successful_calls));
        }

        fn perform(&self, operation: &str, path: &Path) -> Result<(), AppError> {
            let mut failures = self.failures.borrow_mut();
            if let Some(index) = failures.iter().position(|(name, candidate, remaining)| {
                *name == operation && candidate == path && *remaining == 0
            }) {
                failures.remove(index);
                return Err(ss_ai_runtime::fail(
                    ss_ai_runtime::ErrorKind::Io,
                    format!("Injected {operation} failure"),
                ));
            }
            for (name, candidate, remaining) in failures.iter_mut() {
                if *name == operation && candidate == path && *remaining > 0 {
                    *remaining -= 1;
                }
            }
            Ok(())
        }
    }

    impl AssemblyStorage for SimulatedStorage {
        fn validate(&self, path: &Path) -> Result<(), AppError> {
            self.perform("validate", path)
        }

        fn create_staging(&self, session: &Path) -> Result<PathBuf, AppError> {
            let path = session.join(".focus-area-assembly-test");
            self.perform("create-staging", &path)?;
            self.entries
                .borrow_mut()
                .insert(path.clone(), "directory".into());
            Ok(path)
        }

        fn create_focus_directory(&self, path: &Path) -> Result<(), AppError> {
            self.perform("create-directory", path)?;
            self.entries
                .borrow_mut()
                .insert(path.to_owned(), "directory".into());
            Ok(())
        }

        fn write(&self, path: &Path, text: &str) -> Result<(), AppError> {
            self.perform("write", path)?;
            self.entries
                .borrow_mut()
                .insert(path.to_owned(), text.to_owned());
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            self.entries.borrow().contains_key(path)
        }

        fn rename(&self, from: &Path, to: &Path) -> Result<(), AppError> {
            self.perform("rename", from)?;
            let mut entries = self.entries.borrow_mut();
            let paths = entries
                .keys()
                .filter(|path| path.starts_with(from))
                .cloned()
                .collect::<Vec<_>>();
            if paths.is_empty() || entries.contains_key(to) {
                return Err(ss_ai_runtime::fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Invalid simulated rename",
                ));
            }
            for path in paths {
                let relative = path.strip_prefix(from).unwrap();
                let value = entries.remove(&path).unwrap();
                entries.insert(to.join(relative), value);
            }
            Ok(())
        }
    }

    /// Supplies a complete, staged output pair for installation tests.
    fn documents() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("focus-areas/new.md".into(), "new focus".into()),
            ("instruction-set-categories.md".into(), "new catalog".into()),
        ])
    }

    /// Checks that neither previous artifact was lost or modified.
    fn assert_previous(storage: &SimulatedStorage) {
        let entries = storage.entries.borrow();
        assert_eq!(
            entries
                .get(Path::new("/session/focus-areas/old.md"))
                .unwrap(),
            "old focus"
        );
        assert_eq!(
            entries
                .get(Path::new("/session/instruction-set-categories.md"))
                .unwrap(),
            "old catalog"
        );
    }

    #[test]
    fn staging_failures_leave_previous_artifacts_untouched() {
        let staging = "/session/.focus-area-assembly-test";
        for (operation, path) in [
            ("validate", "/session/focus-areas"),
            ("create-staging", staging),
            (
                "create-directory",
                "/session/.focus-area-assembly-test/focus-areas",
            ),
            (
                "write",
                "/session/.focus-area-assembly-test/focus-areas/new.md",
            ),
            (
                "write",
                "/session/.focus-area-assembly-test/instruction-set-categories.md",
            ),
        ] {
            let storage = SimulatedStorage::initial();
            storage.fail_once(operation, path);
            publish_with_storage(Path::new("/session"), &documents(), &storage).unwrap_err();
            assert_previous(&storage);
        }
    }

    #[test]
    fn partial_swap_failures_restore_both_previous_artifacts() {
        for failed_source in [
            "/session/focus-areas",
            "/session/.focus-area-assembly-test/focus-areas",
            "/session/instruction-set-categories.md",
            "/session/.focus-area-assembly-test/instruction-set-categories.md",
        ] {
            let storage = SimulatedStorage::initial();
            storage.fail_once("rename", failed_source);
            publish_with_storage(Path::new("/session"), &documents(), &storage).unwrap_err();
            assert_previous(&storage);
            assert!(
                storage
                    .entries
                    .borrow()
                    .contains_key(Path::new("/session/.focus-area-assembly-test"))
            );
            assert_eq!(
                storage
                    .entries
                    .borrow()
                    .get(Path::new(
                        "/session/.focus-area-assembly-test/focus-areas/new.md"
                    ))
                    .map(String::as_str),
                Some("new focus")
            );
        }
    }

    #[test]
    fn rollback_failure_retains_backups() {
        let storage = SimulatedStorage::initial();
        storage.fail_once(
            "rename",
            "/session/.focus-area-assembly-test/instruction-set-categories.md",
        );
        storage.fail_once_after("rename", "/session/focus-areas", 1);
        publish_with_storage(Path::new("/session"), &documents(), &storage).unwrap_err();
        let entries = storage.entries.borrow();
        assert_eq!(
            entries
                .get(Path::new(
                    "/session/.focus-area-assembly-test/backup-focus-areas/old.md"
                ))
                .unwrap(),
            "old focus"
        );
        assert_eq!(
            entries
                .get(Path::new(
                    "/session/.focus-area-assembly-test/backup-instruction-set-categories.md"
                ))
                .unwrap(),
            "old catalog"
        );
    }

    #[test]
    fn failed_backup_restoration_keeps_unrestored_data_in_staging() {
        let storage = SimulatedStorage::initial();
        storage.fail_once(
            "rename",
            "/session/.focus-area-assembly-test/instruction-set-categories.md",
        );
        storage.fail_once(
            "rename",
            "/session/.focus-area-assembly-test/backup-focus-areas",
        );
        publish_with_storage(Path::new("/session"), &documents(), &storage).unwrap_err();
        let entries = storage.entries.borrow();
        assert_eq!(
            entries
                .get(Path::new("/session/instruction-set-categories.md"))
                .unwrap(),
            "old catalog"
        );
        assert_eq!(
            entries
                .get(Path::new(
                    "/session/.focus-area-assembly-test/backup-focus-areas/old.md"
                ))
                .unwrap(),
            "old focus"
        );
    }

    #[test]
    fn successful_swap_replaces_both_artifacts_and_preserves_staging() {
        let storage = SimulatedStorage::initial();
        publish_with_storage(Path::new("/session"), &documents(), &storage).unwrap();
        let entries = storage.entries.borrow();
        assert_eq!(
            entries
                .get(Path::new("/session/focus-areas/new.md"))
                .unwrap(),
            "new focus"
        );
        assert_eq!(
            entries
                .get(Path::new("/session/instruction-set-categories.md"))
                .unwrap(),
            "new catalog"
        );
        assert!(!entries.contains_key(Path::new("/session/focus-areas/old.md")));
        assert_eq!(
            entries
                .get(Path::new(
                    "/session/.focus-area-assembly-test/backup-focus-areas/old.md"
                ))
                .unwrap(),
            "old focus"
        );
    }

    #[test]
    fn staging_allocation_ignores_legacy_pid_slots() {
        let session = tempfile::tempdir().unwrap();
        let legacy = session
            .path()
            .join(format!(".focus-area-assembly-{}-0", std::process::id()));
        fs::create_dir_all(&legacy).unwrap();

        let staging = staging_directory(session.path()).unwrap();

        assert_ne!(staging, legacy);
        assert!(staging.is_dir());
    }

    fn fixture() -> (SourceSnapshot, Value) {
        let files = ["instruction-set-source", "instruction-set-raw"]
            .into_iter()
            .map(|root| {
                (
                    (root.to_owned(), "guide.md".to_owned()),
                    vec![
                        "Scope: scripts".to_owned(),
                        String::new(),
                        "# Rule".to_owned(),
                        "Keep it.".to_owned(),
                    ],
                )
            })
            .collect::<BTreeMap<_, _>>();
        let span = |start, end| json!({"root":"instruction-set-raw","path":"guide.md","startLine":start,"endLine":end});
        let map = json!({"schemaVersion":1,"categories":[{"id":"scripts","title":"Scripts"}],
                "chapters":[{"id":"rule","categoryId":"scripts","content":span(3,4),
                    "sources":[span(3,4)],"applicability":[{"effectiveScope":"Scripts",
                        "pathScope":{"base":".","include":["**/*.ps1"]},
                        "declarations":[span(1,1)],"origins":[],"uncertainties":[]}]}]});
        (SourceSnapshot::from_files(files), map)
    }

    #[test]
    fn complete_coverage_renders_bound_metadata_without_inventing_scope() {
        let (sources, value) = fixture();
        let map = CompleteMap::parse_without_expansion(&to_vec(&value).unwrap(), &sources).unwrap();
        let docs = map.render(&sources).unwrap();
        let rendered = &docs["focus-areas/focus-scripts.md"];
        assert!(rendered.starts_with("<!-- ss-review applicability "));
        assert!(rendered.contains("# Rule\n\n<!-- ss-review scope metadata -->"));
        assert!(rendered.contains("Scope: scripts"));
        assert!(rendered.contains("Keep it."));
        assert_eq!(map.0.value(), &value);
        assert!(docs["instruction-set-categories.md"].contains("Category: scripts"));
        assert_eq!(base64(b"abcde"), "YWJjZGU=");
        assert_eq!(quote("```"), "````\n```\n````");
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected);
        }
    }

    #[test]
    fn declaration_quotation_preserves_embedded_markdown_fences() {
        let text = "Scope example:\n```powershell\nWrite-Output '$u'\n```";
        let files = ["instruction-set-source", "instruction-set-raw"]
            .into_iter()
            .map(|root| {
                (
                    (root.to_owned(), "guide.md".to_owned()),
                    text.lines().map(str::to_owned).collect(),
                )
            })
            .collect();
        let sources = SourceSnapshot::from_files(files);
        let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":4});
        let map = json!({"schemaVersion":1,"categories":[{"id":"rules","title":"Rules"}],
            "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
                "sources":[span("instruction-set-source")],"applicability":[{
                    "effectiveScope":"Agent judgment","declarations":[span("instruction-set-raw")],
                    "origins":[],"uncertainties":[]}]}]});
        let map = CompleteMap::parse_without_expansion(&to_vec(&map).unwrap(), &sources).unwrap();
        let documents = map.render(&sources).unwrap();
        assert!(documents["focus-areas/focus-rules.md"].contains(&format!("````\n{text}\n````")));
    }

    #[test]
    fn rejects_missing_coverage_overlap_and_uncertain_path_exclusions() {
        let (sources, mut value) = fixture();
        value["chapters"][0]["applicability"][0]["declarations"] = json!([]);
        value["chapters"][0]["applicability"][0]["pathScope"] = Value::Null;
        assert!(ValidatedMap::from_value(value.clone(), &sources, false).is_ok());
        assert!(ValidatedMap::from_value(value.clone(), &sources, true).is_err());
        assert!(CompleteMap::parse_without_expansion(&to_vec(&value).unwrap(), &sources).is_err());
        value["chapters"][0]["applicability"][0]["pathScope"] =
            json!({"base":".","include":["**/*.ps1"]});
        assert!(ValidatedMap::from_value(value.clone(), &sources, false).is_err());
        let (_, mut value) = fixture();
        let mut second = value["chapters"][0].clone();
        second["id"] = json!("other");
        value["chapters"].as_array_mut().unwrap().push(second);
        assert!(ValidatedMap::from_value(value, &sources, false).is_err());
    }

    #[test]
    fn coverage_counts_raw_uncertainty_evidence_but_not_source_attribution() {
        let (sources, mut value) = fixture();
        let context = &mut value["chapters"][0]["applicability"][0];
        context["declarations"] = json!([]);
        context["pathScope"] = Value::Null;
        context["uncertainties"] = json!([{"reason":"Uncertain","evidence":[{
            "root":"instruction-set-raw","path":"guide.md","startLine":1,"endLine":1
        }]}]);
        assert!(ValidatedMap::from_value(value.clone(), &sources, true).is_ok());
        value["chapters"][0]["applicability"][0]["uncertainties"][0]["evidence"][0]["root"] =
            json!("instruction-set-source");
        value["chapters"][0]["sources"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "root":"instruction-set-raw","path":"guide.md","startLine":1,"endLine":1
            }));
        assert!(ValidatedMap::from_value(value, &sources, true).is_err());
    }

    #[test]
    fn rejects_the_legacy_schema_drift_cases() {
        let (sources, original) = fixture();
        let mut cases = Vec::new();
        let mut value = original.clone();
        value["chapters"][0]["applicability"][0]
            .as_object_mut()
            .unwrap()
            .remove("uncertainties");
        cases.push(value);
        let mut value = original.clone();
        value["chapters"][0]["applicability"][0]["uncertainties"] = Value::Null;
        cases.push(value);
        let mut value = original.clone();
        value["chapters"][0]["content"]["sourceLineRange"] = json!([3, 4]);
        cases.push(value);
        let mut value = original.clone();
        value["chapters"][0]["applicability"][0]["declarationContextVerbatim"] = json!("Scope");
        cases.push(value);
        let mut value = original.clone();
        value["schemaVersion"] = json!(2);
        cases.push(value);
        let mut value = original.clone();
        value["chapters"][0]["sources"] = value["chapters"][0]["sources"][0].clone();
        cases.push(value);
        let mut value = original.clone();
        value["chapters"][0]["applicability"][0]["pathScope"] = Value::Null;
        value["chapters"][0]["applicability"][0]["uncertainties"] =
            json!([{"reason":"Unknown","evidence":[]}]);
        cases.push(value);
        let mut value = original;
        value["chapters"][0]["content"]["startLine"] = json!(3.5);
        cases.push(value);
        for value in cases {
            assert!(ValidatedMap::from_value(value, &sources, false).is_err());
        }
    }

    #[test]
    fn rejects_the_legacy_source_and_assignment_errors() {
        let (sources, original) = fixture();
        let mut cases = Vec::new();
        let mut value = original.clone();
        let category = value["categories"][0].clone();
        value["categories"].as_array_mut().unwrap().push(category);
        cases.push(value);
        let mut value = original.clone();
        value["categories"][0]["title"] = json!(" ");
        cases.push(value);
        let mut value = original.clone();
        value["chapters"][0]["categoryId"] = json!("missing");
        cases.push(value);
        let mut value = original.clone();
        let duplicate = value["chapters"][0].clone();
        value["chapters"].as_array_mut().unwrap().push(duplicate);
        cases.push(value);
        let mut value = original.clone();
        let mut overlap = value["chapters"][0].clone();
        overlap["id"] = json!("other");
        value["chapters"].as_array_mut().unwrap().push(overlap);
        cases.push(value);
        for (field, invalid) in [
            ("endLine", json!(99)),
            ("endLine", json!(2)),
            ("root", json!("instruction-set-source")),
            ("path", json!("../guide.md")),
            ("path", json!("C:\\guide.md")),
            ("path", json!("missing.md")),
            ("path", json!("GUIDE.md")),
        ] {
            let mut value = original.clone();
            value["chapters"][0]["content"][field] = invalid;
            cases.push(value);
        }
        for value in cases {
            assert!(ValidatedMap::from_value(value, &sources, false).is_err());
        }
    }

    #[test]
    fn category_limit_applies_only_to_complete_maps() {
        for count in [128_usize, 129] {
            let lines = (1..=count)
                .map(|index| format!("# Rule {index}"))
                .collect::<Vec<_>>();
            let files = ["instruction-set-source", "instruction-set-raw"]
                .into_iter()
                .map(|root| ((root.to_owned(), "many.md".to_owned()), lines.clone()))
                .collect();
            let sources = SourceSnapshot::from_files(files);
            let mut categories = Vec::new();
            let mut chapters = Vec::new();
            for index in 1..=count {
                let id = format!("category-{index}");
                let span =
                    |root| json!({"root":root,"path":"many.md","startLine":index,"endLine":index});
                categories.push(json!({"id":id,"title":format!("Category {index}")}));
                chapters.push(json!({"id":format!("chapter-{index}"),"categoryId":id,
                    "content":span("instruction-set-raw"),"sources":[span("instruction-set-source")],
                    "applicability":[{"effectiveScope":"All","declarations":[],"origins":[],"uncertainties":[]}]}));
            }
            let value = json!({"schemaVersion":1,"categories":categories,"chapters":chapters});
            assert!(ValidatedMap::from_value(value.clone(), &sources, false).is_ok());
            assert_eq!(
                ValidatedMap::from_value(value, &sources, true).is_ok(),
                count == 128
            );
        }
    }

    #[test]
    fn authoring_keeps_chapters_and_scope_when_regrouping() {
        let (_, mut map) = fixture();
        let incoming = map.clone();
        merge_map(&mut map, &incoming, false).unwrap();
        assert_eq!(map["chapters"].as_array().unwrap().len(), 1);
        regroup(&mut map, "scripts", "review", "Review").unwrap();
        assert_eq!(map["chapters"][0]["categoryId"], "review");
        assert_eq!(
            map["chapters"][0]["applicability"],
            incoming["chapters"][0]["applicability"]
        );
    }

    #[test]
    fn late_referrers_require_distinct_complete_descendant_alternatives() {
        let files = [
            (
                "instruction-set-source",
                "source.md",
                vec!["First scope", "Second scope"],
            ),
            (
                "instruction-set-raw",
                "parent.md",
                vec!["# Parent", "Child link"],
            ),
            ("instruction-set-raw", "child.md", vec!["# Child"]),
        ]
        .into_iter()
        .map(|(root, path, lines)| {
            (
                (root.to_owned(), path.to_owned()),
                lines.into_iter().map(str::to_owned).collect(),
            )
        })
        .collect();
        let sources = SourceSnapshot::from_files(files);
        let span = |root, path, start, end| json!({"root":root,"path":path,"startLine":start,"endLine":end});
        let first = span("instruction-set-source", "source.md", 1, 1);
        let second = span("instruction-set-source", "source.md", 2, 2);
        let referrer = |line, declaration| {
            json!({
                "parentId":null,"source":span("instruction-set-source","source.md",line,line),
                "scope":format!("scope {line}"),"declarations":[declaration]
            })
        };
        let manifest = json!({"schemaVersion":2,"state":"Complete","references":[
            {"id":"parent","uri":"https://example.invalid/parent","state":"Complete",
                "outputs":["parent.md"],"error":null,
                "referrers":[referrer(1,first.clone()),referrer(2,second.clone())]},
            {"id":"child","uri":"https://example.invalid/child","state":"Complete",
                "outputs":["child.md"],"error":null,"referrers":[{
                    "parentId":"parent","source":span("instruction-set-raw","parent.md",2,2),
                    "scope":"Nested","declarations":[]}]}
        ]});
        let expansion = Expansion::parse(&to_vec(&manifest).unwrap(), &sources, true).unwrap();
        let alternative = |origins, declaration| {
            json!({
                "effectiveScope":"Agent-authored judgment","declarations":[declaration],
                "origins":origins,"uncertainties":[],"pathScope":null
            })
        };
        let parent_origins = json!(["https://example.invalid/parent"]);
        let child_origins = json!([
            "https://example.invalid/parent",
            "https://example.invalid/child"
        ]);
        let parent_contexts = vec![
            alternative(parent_origins.clone(), first.clone()),
            alternative(parent_origins, second.clone()),
        ];
        let mut map = json!({"schemaVersion":1,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[
            {"id":"parent","categoryId":"rules","content":span("instruction-set-raw","parent.md",1,2),
                "sources":[span("instruction-set-raw","parent.md",1,2)],"applicability":parent_contexts},
            {"id":"child","categoryId":"rules","content":span("instruction-set-raw","child.md",1,1),
                "sources":[span("instruction-set-raw","child.md",1,1)],
                "applicability":[alternative(child_origins.clone(),first)]}
        ]});
        let parsed = ValidatedMap::from_value(map.clone(), &sources, true).unwrap();
        assert!(
            parsed
                .validate_reference_alternatives(&expansion, &sources)
                .is_err()
        );
        map["chapters"][1]["applicability"]
            .as_array_mut()
            .unwrap()
            .push(alternative(child_origins, second));
        ValidatedMap::from_value(map.clone(), &sources, true)
            .unwrap()
            .validate_reference_alternatives(&expansion, &sources)
            .unwrap();
        map["chapters"][1]["applicability"][1]["origins"] = json!([
            "https://example.invalid/child",
            "https://example.invalid/parent"
        ]);
        assert!(
            ValidatedMap::from_value(map, &sources, true)
                .unwrap()
                .validate_reference_alternatives(&expansion, &sources)
                .is_err()
        );
    }

    #[test]
    fn matching_reassigns_overlapping_evidence_and_keeps_uncertainty() {
        let files = [
            (
                "instruction-set-source",
                "source.md",
                vec!["Scope A", "Scope B"],
            ),
            ("instruction-set-raw", "target.md", vec!["# Guidance"]),
        ]
        .into_iter()
        .map(|(root, path, lines)| {
            (
                (root.to_owned(), path.to_owned()),
                lines.into_iter().map(str::to_owned).collect(),
            )
        })
        .collect();
        let sources = SourceSnapshot::from_files(files);
        let span = |root, path, start, end| json!({"root":root,"path":path,"startLine":start,"endLine":end});
        let first = span("instruction-set-source", "source.md", 1, 1);
        let both = span("instruction-set-source", "source.md", 1, 2);
        let manifest = json!({"schemaVersion":2,"state":"Complete","references":[{
        "id":"ref","uri":"same\\target.md","state":"Complete","outputs":["target.md"],"error":null,
        "referrers":[
            {"parentId":null,"source":first,"scope":"A","declarations":[first]},
            {"parentId":null,"source":both,"scope":"B","declarations":[both]}
        ]}]});
        let expansion = Expansion::parse(&to_vec(&manifest).unwrap(), &sources, true).unwrap();
        let applicability = |declarations, uncertainty| {
            json!({
                "effectiveScope":"Agent judgment","origins":["same/target.md"],
                "declarations":declarations,"uncertainties":uncertainty,"pathScope":null
            })
        };
        let map = json!({"schemaVersion":1,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"target","categoryId":"rules",
            "content":span("instruction-set-raw","target.md",1,1),
            "sources":[span("instruction-set-raw","target.md",1,1)],
            "applicability":[
                applicability(json!([both]),json!([])),
                applicability(json!([first]),json!([{"reason":"Uncertain","evidence":[first]}]))
            ]}]});
        let validated = CompleteMap::parse(&to_vec(&map).unwrap(), &sources, &expansion).unwrap();
        let rendered = validated.render(&sources).unwrap();
        assert!(rendered["focus-areas/focus-rules.md"].contains("Scope uncertainty: Uncertain"));
    }

    #[test]
    fn indistinguishable_origins_still_require_separate_alternatives() {
        let files = [
            (
                "instruction-set-source",
                "source.md",
                vec!["First", "Second"],
            ),
            ("instruction-set-raw", "target.md", vec!["# Guidance"]),
        ]
        .into_iter()
        .map(|(root, path, lines)| {
            (
                (root.to_owned(), path.to_owned()),
                lines.into_iter().map(str::to_owned).collect(),
            )
        })
        .collect();
        let sources = SourceSnapshot::from_files(files);
        let span =
            |root, path, line| json!({"root":root,"path":path,"startLine":line,"endLine":line});
        let manifest = json!({"schemaVersion":2,"state":"Complete","references":[{
        "id":"ref","uri":"https://example.invalid/target","state":"Complete",
        "outputs":["target.md"],"error":null,"referrers":[
            {"parentId":null,"source":span("instruction-set-source","source.md",1),
                "scope":"First","declarations":[]},
            {"parentId":null,"source":span("instruction-set-source","source.md",2),
                "scope":"Second","declarations":[]}
        ]}]});
        let expansion = Expansion::parse(&to_vec(&manifest).unwrap(), &sources, true).unwrap();
        let alternative = json!({"effectiveScope":"Agent judgment","declarations":[],
            "origins":["https://example.invalid/target"],"uncertainties":[],"pathScope":null});
        let mut map = json!({"schemaVersion":1,"categories":[{"id":"rules","title":"Rules"}],
            "chapters":[{"id":"target","categoryId":"rules",
                "content":span("instruction-set-raw","target.md",1),
                "sources":[span("instruction-set-raw","target.md",1)],
                "applicability":[alternative]}]});
        assert!(
            ValidatedMap::from_value(map.clone(), &sources, true)
                .unwrap()
                .validate_reference_alternatives(&expansion, &sources)
                .is_err()
        );
        let mut repeated = manifest;
        repeated["references"][0]["referrers"][1] =
            repeated["references"][0]["referrers"][0].clone();
        let repeated = Expansion::parse(&to_vec(&repeated).unwrap(), &sources, true).unwrap();
        ValidatedMap::from_value(map.clone(), &sources, true)
            .unwrap()
            .validate_reference_alternatives(&repeated, &sources)
            .unwrap();
        map["chapters"][0]["applicability"]
            .as_array_mut()
            .unwrap()
            .push(alternative);
        ValidatedMap::from_value(map, &sources, true)
            .unwrap()
            .validate_reference_alternatives(&expansion, &sources)
            .unwrap();
    }

    #[test]
    fn fragment_scoped_output_binds_only_contained_chapters() {
        let ps_lines = vec![
            "# Stable target".to_owned(),
            "Use latest stable.".to_owned(),
            "# Supported edge cases".to_owned(),
            "Cover likely usage.".to_owned(),
            "# Strict mode".to_owned(),
            "Enable strict mode.".to_owned(),
        ];
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "agent.md".to_owned()),
            vec![
                "Applies to: agent workflows.".to_owned(),
                "Follow powershell.instructions.md#strict.".to_owned(),
            ],
        );
        // `ps.md` is a direct instruction file present in both source and raw trees.
        files.insert(
            ("instruction-set-source".to_owned(), "ps.md".to_owned()),
            ps_lines.clone(),
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "ps.md".to_owned()),
            ps_lines,
        );
        let sources = SourceSnapshot::from_files(files.clone());
        let span = |root, path, start, end| json!({"root":root,"path":path,"startLine":start,"endLine":end});
        let uri = "file:///ps.md#strict";
        let manifest = json!({"schemaVersion":2,"state":"Complete","references":[{
            "id":"ps-strict","uri":uri,"state":"Complete",
            "outputs":[{"path":"ps.md","startLine":5,"endLine":6}],
            "error":null,
            "referrers":[{
                "parentId":null,
                "source":span("instruction-set-source","agent.md",2,2),
                "scope":"Agent workflows.",
                "declarations":[span("instruction-set-source","agent.md",1,1)]
            }]
        }]});
        let expansion = Expansion::parse(&to_vec(&manifest).unwrap(), &sources, true).unwrap();
        let direct = json!({
            "effectiveScope":"Direct PowerShell scope.",
            "declarations":[],
            "origins":[],
            "uncertainties":[],
            "pathScope":null
        });
        let referred = json!({
            "effectiveScope":"Agent workflows.",
            "declarations":[span("instruction-set-source","agent.md",1,1)],
            "origins":[uri],
            "uncertainties":[],
            "pathScope":null
        });
        let mut map = json!({
            "schemaVersion":1,
            "categories":[{"id":"ps","title":"PowerShell"}],
            "chapters":[
                {
                    "id":"ps-stable-target","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",1,2),
                    "sources":[span("instruction-set-raw","ps.md",1,2)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-supported-edge-cases","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",3,4),
                    "sources":[span("instruction-set-raw","ps.md",3,4)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-strict-execution","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",5,6),
                    "sources":[span("instruction-set-raw","ps.md",5,6)],
                    "applicability":[direct, referred]
                }
            ]
        });

        // Non-targeted chapters in a direct-source file pass with direct applicability,
        // while the fully contained targeted chapter passes with both direct and referral
        // alternatives, and CompleteMap::parse renders after validating provenance.
        let complete = CompleteMap::parse(&to_vec(&map).unwrap(), &sources, &expansion).unwrap();
        assert!(complete.render(&sources).is_ok());

        // A chapter partially overlapping the fragment boundary is rejected.
        let partial_overlap_map = json!({
            "schemaVersion":1,
            "categories":[{"id":"ps","title":"PowerShell"}],
            "chapters":[
                {
                    "id":"ps-stable-target","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",1,2),
                    "sources":[span("instruction-set-raw","ps.md",1,2)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-straddling","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",3,6),
                    "sources":[span("instruction-set-raw","ps.md",3,6)],
                    "applicability":[direct, referred]
                }
            ]
        });
        assert!(
            ValidatedMap::from_value(partial_overlap_map, &sources, true)
                .unwrap()
                .validate_reference_alternatives(&expansion, &sources)
                .is_err()
        );

        // Isolate the spoofed-citation check: combine lines 1..=4 into one chapter,
        // verify it passes with its genuine direct citation, then replace only that
        // citation with the referring link span on a raw-only copy and assert rejection.
        let mut isolated_map = json!({
            "schemaVersion":1,
            "categories":[{"id":"ps","title":"PowerShell"}],
            "chapters":[
                {
                    "id":"ps-direct-prefix","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",1,4),
                    "sources":[span("instruction-set-source","original-ps.md",1,4)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-strict-execution","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",5,6),
                    "sources":[span("instruction-set-raw","ps.md",5,6)],
                    "applicability":[referred]
                }
            ]
        });
        let mut split_files = files.clone();
        let original_ps = split_files
            .remove(&("instruction-set-source".to_owned(), "ps.md".to_owned()))
            .unwrap();
        split_files.insert(
            (
                "instruction-set-source".to_owned(),
                "original-ps.md".to_owned(),
            ),
            original_ps,
        );
        let split_sources = SourceSnapshot::from_files(split_files);
        let split_expansion =
            Expansion::parse(&to_vec(&manifest).unwrap(), &split_sources, true).unwrap();
        CompleteMap::parse(
            &to_vec(&isolated_map).unwrap(),
            &split_sources,
            &split_expansion,
        )
        .unwrap();
        isolated_map["chapters"][0]["sources"] =
            json!([span("instruction-set-source", "agent.md", 2, 2)]);
        assert!(
            CompleteMap::parse(
                &to_vec(&isolated_map).unwrap(),
                &split_sources,
                &split_expansion,
            )
            .is_err()
        );

        // A direct chapter outside the fragment carrying an extra unbacked
        // referral alternative must be rejected.
        let mut unbacked_referral = map.clone();
        unbacked_referral["chapters"][0]["applicability"] = json!([direct, referred]);
        assert!(
            CompleteMap::parse(&to_vec(&unbacked_referral).unwrap(), &sources, &expansion).is_err()
        );

        // Removing the direct alternative from a direct-source chapter outside
        // the fragment output range fails with MissingDirectApplicability.
        let mut missing_outside_direct = map.clone();
        missing_outside_direct["chapters"][0]["applicability"] = json!([referred]);
        let outside_error = CompleteMap::parse(
            &to_vec(&missing_outside_direct).unwrap(),
            &sources,
            &expansion,
        )
        .err()
        .unwrap();
        assert_eq!(
            ss_ai_runtime::classification(&outside_error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        // Removing the direct alternative from a directly sourced chapter inside
        // the fragment output fails with MissingDirectApplicability.
        let mut missing_direct = map.clone();
        missing_direct["chapters"][2]["applicability"] = json!([referred]);
        let inside_error =
            CompleteMap::parse(&to_vec(&missing_direct).unwrap(), &sources, &expansion)
                .err()
                .unwrap();
        assert_eq!(
            ss_ai_runtime::classification(&inside_error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        // Removing the referral alternative from the targeted chapter still fails.
        map["chapters"][2]["applicability"] = json!([direct]);
        assert!(CompleteMap::parse(&to_vec(&map).unwrap(), &sources, &expansion).is_err());

        // Split/edited direct chapter covered by two ordered disjoint direct spans
        // separated by removed reviewer-only lines is accepted, while an inserted
        // chapter in an edited same-path raw file without matching direct spans is rejected.
        let mut edited_files = BTreeMap::new();
        edited_files.insert(
            ("instruction-set-source".to_owned(), "guide.md".to_owned()),
            vec![
                String::new(),
                "# Rule".to_owned(),
                "Keep this.".to_owned(),
                "Reviewer-only note.".to_owned(),
                "And keep this.".to_owned(),
            ],
        );
        edited_files.insert(
            ("instruction-set-raw".to_owned(), "section.md".to_owned()),
            vec![
                "# Rule".to_owned(),
                "Keep this.".to_owned(),
                "And keep this.".to_owned(),
            ],
        );
        let edited_sources = SourceSnapshot::from_files(edited_files);
        let empty_expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
            &edited_sources,
            true,
        )
        .unwrap();
        // Leading boundary blank line in the source citation is permitted.
        let multi_span_map = json!({
            "schemaVersion":1,
            "categories":[{"id":"rules","title":"Rules"}],
            "chapters":[{
                "id":"split-rule","categoryId":"rules",
                "content":span("instruction-set-raw","section.md",1,3),
                "sources":[
                    span("instruction-set-source","guide.md",1,3),
                    span("instruction-set-source","guide.md",5,5)
                ],
                "applicability":[direct]
            }]
        });
        CompleteMap::parse(
            &to_vec(&multi_span_map).unwrap(),
            &edited_sources,
            &empty_expansion,
        )
        .unwrap();

        let mut inserted_files = BTreeMap::new();
        inserted_files.insert(
            ("instruction-set-source".to_owned(), "guide.md".to_owned()),
            vec!["# Original".to_owned(), "Original text.".to_owned()],
        );
        inserted_files.insert(
            ("instruction-set-raw".to_owned(), "guide.md".to_owned()),
            vec![
                "# Inserted".to_owned(),
                "Unrelated external text.".to_owned(),
                "# Original".to_owned(),
                "Original text.".to_owned(),
            ],
        );
        let inserted_sources = SourceSnapshot::from_files(inserted_files);
        let inserted_expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
            &inserted_sources,
            true,
        )
        .unwrap();
        let inserted_map = json!({
            "schemaVersion":1,
            "categories":[{"id":"rules","title":"Rules"}],
            "chapters":[
                {
                    "id":"inserted","categoryId":"rules",
                    "content":span("instruction-set-raw","guide.md",1,2),
                    "sources":[span("instruction-set-raw","guide.md",1,2)],
                    "applicability":[direct]
                },
                {
                    "id":"original","categoryId":"rules",
                    "content":span("instruction-set-raw","guide.md",3,4),
                    "sources":[span("instruction-set-source","guide.md",1,2)],
                    "applicability":[direct]
                }
            ]
        });
        assert!(
            CompleteMap::parse(
                &to_vec(&inserted_map).unwrap(),
                &inserted_sources,
                &inserted_expansion,
            )
            .is_err()
        );
    }

    #[test]
    fn whole_file_and_fragment_outputs_combine_on_contained_chapter() {
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "source.md".to_owned()),
            vec!["See guide.md".to_owned(), "See guide.md#sec".to_owned()],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "guide.md".to_owned()),
            vec![
                "# Intro".to_owned(),
                "General.".to_owned(),
                "# Section".to_owned(),
                "Specific.".to_owned(),
            ],
        );
        let sources = SourceSnapshot::from_files(files);
        let span = |root, path, start, end| json!({"root":root,"path":path,"startLine":start,"endLine":end});
        let manifest = json!({"schemaVersion":2,"state":"Complete","references":[
            {
                "id":"whole","uri":"https://example.invalid/guide","state":"Complete",
                "outputs":["guide.md"],"error":null,
                "referrers":[{
                    "parentId":null,
                    "source":span("instruction-set-source","source.md",1,1),
                    "scope":"Whole","declarations":[]
                }]
            },
            {
                "id":"section","uri":"https://example.invalid/guide#sec","state":"Complete",
                "outputs":[{"path":"guide.md","startLine":3,"endLine":4}],"error":null,
                "referrers":[{
                    "parentId":null,
                    "source":span("instruction-set-source","source.md",2,2),
                    "scope":"Section","declarations":[]
                }]
            }
        ]});
        let expansion = Expansion::parse(&to_vec(&manifest).unwrap(), &sources, true).unwrap();
        let whole_alt = json!({
            "effectiveScope":"Whole","declarations":[],
            "origins":["https://example.invalid/guide"],"uncertainties":[],"pathScope":null
        });
        let section_alt = json!({
            "effectiveScope":"Section","declarations":[],
            "origins":["https://example.invalid/guide#sec"],"uncertainties":[],"pathScope":null
        });
        let mut map = json!({
            "schemaVersion":1,
            "categories":[{"id":"rules","title":"Rules"}],
            "chapters":[
                {
                    "id":"intro","categoryId":"rules",
                    "content":span("instruction-set-raw","guide.md",1,2),
                    "sources":[span("instruction-set-raw","guide.md",1,2)],
                    "applicability":[whole_alt]
                },
                {
                    "id":"sec","categoryId":"rules",
                    "content":span("instruction-set-raw","guide.md",3,4),
                    "sources":[span("instruction-set-raw","guide.md",3,4)],
                    "applicability":[whole_alt]
                }
            ]
        });

        // The overlapping section chapter lacks the fragment chain's alternative.
        assert!(
            ValidatedMap::from_value(map.clone(), &sources, true)
                .unwrap()
                .validate_reference_alternatives(&expansion, &sources)
                .is_err()
        );

        // Adding the fragment alternative satisfies both chapters without requiring
        // the fragment alternative on the non-overlapping intro chapter.
        map["chapters"][1]["applicability"]
            .as_array_mut()
            .unwrap()
            .push(section_alt);
        ValidatedMap::from_value(map, &sources, true)
            .unwrap()
            .validate_reference_alternatives(&expansion, &sources)
            .unwrap();
    }
}

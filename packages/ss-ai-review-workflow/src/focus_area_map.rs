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
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, powershell_json};
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes};
use uuid::Uuid;

use crate::focus_area_expansion::{Expansion, ReferenceContextLink, same_reference_uri};
use crate::focus_area_generation;
use crate::focus_area_leaf;
use crate::focus_area_skeleton::{FocusAreaSkeleton, SkeletonChapter, governing_spans};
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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Map {
    pub(crate) schema_version: u32,
    pub(crate) categories: Vec<Category>,
    pub(crate) chapters: Vec<Chapter>,
}

/// A named group of chapters.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Category {
    pub(crate) id: String,
    pub(crate) title: String,
}

/// A disjoint chapter with its source and alternative contexts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Chapter {
    pub(crate) id: String,
    pub(crate) category_id: String,
    pub(crate) content: Span,
    #[serde(default, deserialize_with = "deserialize_optional_sources")]
    pub(crate) sources: Vec<Span>,
    pub(crate) applicability: Vec<Applicability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) boundary_adjustment: Option<BoundaryAdjustment>,
}

/// Worker-authorized correction to a deterministic skeleton boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BoundaryAdjustment {
    /// Semantic reason the deterministic boundary is incorrect.
    pub(crate) reason: String,
    /// Skeleton chapter identities replaced by this adjusted content.
    pub(crate) assigned_chapter_ids: Vec<String>,
}

/// One agent-authored alternative rather than an inferred intersection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Applicability {
    pub(crate) effective_scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) necessary_path_scope: Option<PathScope>,
    pub(crate) declarations: Vec<Span>,
    pub(crate) origins: Vec<String>,
    pub(crate) uncertainties: Vec<Uncertainty>,
}

impl Applicability {
    /// Returns the conservative path restriction used before semantic assessment.
    pub(crate) fn effective_necessary_path_scope(&self) -> Option<&PathScope> {
        self.necessary_path_scope.as_ref()
    }
}

/// Agent-authored map input before deterministic schema stamping and derivation.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MapDraft {
    pub(crate) categories: Vec<Category>,
    pub(crate) chapters: Vec<ChapterDraft>,
}

/// Agent-authored chapter whose unchanged span can be omitted.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ChapterDraft {
    pub(crate) id: String,
    pub(crate) category_id: String,
    #[serde(default)]
    pub(crate) content: Option<Span>,
    #[serde(default, deserialize_with = "deserialize_optional_sources")]
    pub(crate) sources: Vec<Span>,
    pub(crate) applicability: Vec<Applicability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) boundary_adjustment: Option<BoundaryAdjustment>,
}

/// Deserializes one strict categorization draft.
pub(crate) fn parse_map_draft(bytes: &[u8]) -> Result<MapDraft, AppError> {
    serde_json::from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area map draft",
            error,
        )
        .into()
    })
}

/// Stamps persisted metadata and derives unchanged chapter spans.
fn map_from_draft(draft: MapDraft, skeleton: Option<&FocusAreaSkeleton>) -> Result<Map, AppError> {
    let chapters = draft
        .chapters
        .into_iter()
        .map(|chapter| {
                let content = match (chapter.content, &chapter.boundary_adjustment) {
                    (Some(content), Some(_) | None) => content,
                    (None, Some(_)) => {
                        return Err(invalid(format!(
                            "chapters[{}].content: adjusted chapters must provide content",
                            chapter.id
                        )));
                    }
                    (None, None) => skeleton
                        .ok_or_else(|| {
                            invalid(format!(
                                "chapters[{}].content: unchanged chapter content requires skeleton authority",
                                chapter.id
                            ))
                        })?
                        .chapters
                        .iter()
                        .find(|candidate| candidate.chapter_id == chapter.id)
                        .map(|candidate| candidate.content_span.clone())
                        .ok_or_else(|| {
                            invalid(format!(
                                "chapters[{}].content: chapter is not present in the authoritative skeleton",
                                chapter.id
                            ))
                        })?,
                };
                Ok(Chapter {
                    id: chapter.id,
                    category_id: chapter.category_id,
                    content,
                    sources: chapter.sources,
                    applicability: chapter.applicability,
                    boundary_adjustment: chapter.boundary_adjustment,
                })
            })
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok(Map {
        schema_version: 3,
        categories: draft.categories,
        chapters,
    })
}

impl Applicability {
    /// Reports whether uncertainty invalidates the path pre-filter itself.
    pub(crate) fn path_filter_is_uncertain(&self) -> bool {
        // Applicability uncertainty has no machine-readable category. Treating
        // any uncertainty as potentially path-relevant is the conservative
        // pre-filter; the semantic worker can still apply retained guidance.
        !self.uncertainties.is_empty()
    }
}

/// A conservative path-only proof supplied by the agent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted path-scope shape is fixed by the focus-area map schema"
)]
pub struct PathScope {
    /// Repository-relative directory from which `include` globs are interpreted.
    pub base: String,
    /// Conservative path globs relative to `base`.
    pub include: Vec<String>,
}

/// A limitation in a scope judgment and its supporting source spans.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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
        Self::parse_with_skeleton(bytes, sources, complete, None)
    }

    /// Binds authored chapter boundaries to the active deterministic skeleton.
    fn validate_skeleton_binding(
        map: &Map,
        skeleton: &FocusAreaSkeleton,
        complete: bool,
    ) -> Result<(), AppError> {
        let expected: HashMap<_, _> = skeleton
            .chapters
            .iter()
            .map(|chapter| (chapter.chapter_id.as_str(), chapter))
            .collect();
        let mut ownership = HashMap::<String, bool>::new();
        let mut adjustment_owners = HashMap::<String, Vec<String>>::new();
        let mut adjustment_groups: BTreeMap<Vec<String>, Vec<&Span>> = BTreeMap::new();
        for chapter in &map.chapters {
            if let Some(adjustment) = &chapter.boundary_adjustment {
                let mut assigned = adjustment.assigned_chapter_ids.clone();
                assigned.sort();
                assigned.dedup();
                if assigned.len() != adjustment.assigned_chapter_ids.len() {
                    return Err(invalid(
                        "Boundary adjustment repeats an assigned skeleton chapter",
                    ));
                }
                for id in &assigned {
                    let skeleton_chapter = expected.get(id.as_str()).ok_or_else(|| {
                        invalid(
                            "Boundary adjustment includes a chapter outside the active skeleton",
                        )
                    })?;
                    if source_path(&skeleton_chapter.content_span.path)?
                        != source_path(&chapter.content.path)?
                    {
                        return Err(invalid(
                            "Boundary adjustment combines different source files",
                        ));
                    }
                    if ownership
                        .insert(id.clone(), true)
                        .is_some_and(|direct| !direct)
                    {
                        return Err(invalid(
                            "Skeleton chapter is both direct and boundary-adjusted",
                        ));
                    }
                    if adjustment_owners
                        .insert(id.clone(), assigned.clone())
                        .is_some_and(|previous| previous != assigned)
                    {
                        return Err(invalid(
                            "Split chapters do not use one consistent assigned skeleton range",
                        ));
                    }
                }
                adjustment_groups
                    .entry(assigned)
                    .or_default()
                    .push(&chapter.content);
                continue;
            }
            let skeleton_chapter = expected
                .get(chapter.id.as_str())
                .ok_or_else(|| invalid("Map chapter is outside the active skeleton"))?;
            if chapter.content != skeleton_chapter.content_span {
                return Err(invalid(
                    "Map chapter does not preserve its skeleton boundary",
                ));
            }
            if ownership.insert(chapter.id.clone(), false).is_some() {
                return Err(invalid("Skeleton chapter has multiple map owners"));
            }
        }
        for (assigned, outputs) in adjustment_groups {
            let mut expected_ranges = Vec::new();
            for id in &assigned {
                let chapter = expected
                    .get(id.as_str())
                    .ok_or_else(|| invalid("Adjusted skeleton chapter is missing"))?;
                expected_ranges.push((
                    chapter.content_span.start_line,
                    chapter.content_span.end_line,
                ));
            }
            let mut actual_ranges = outputs
                .into_iter()
                .map(|span| (span.start_line, span.end_line))
                .collect::<Vec<_>>();
            if Self::merged_ranges(&mut expected_ranges, false)?
                != Self::merged_ranges(&mut actual_ranges, true)?
            {
                return Err(invalid(
                    "Adjusted chapters must partition their assigned skeleton range without gaps or overlap",
                ));
            }
        }
        if complete && ownership.len() != expected.len() {
            return Err(invalid(
                "Complete map does not cover every active skeleton chapter",
            ));
        }
        Ok(())
    }

    /// Sorts and merges line intervals, optionally rejecting output overlaps.
    fn merged_ranges(
        ranges: &mut [(u64, u64)],
        reject_overlap: bool,
    ) -> Result<Vec<(u64, u64)>, AppError> {
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for &(start, end) in ranges.iter() {
            if let Some((_, previous_end)) = merged.last_mut() {
                if start <= *previous_end {
                    if reject_overlap {
                        return Err(invalid("Adjusted chapter ranges overlap"));
                    }
                    *previous_end = (*previous_end).max(end);
                } else if start == previous_end.saturating_add(1) {
                    *previous_end = end;
                } else {
                    merged.push((start, end));
                }
            } else {
                merged.push((start, end));
            }
        }
        Ok(merged)
    }

    /// Validates a map against an optional immutable chapter skeleton.
    fn parse_with_skeleton(
        bytes: &[u8],
        sources: &SourceSnapshot,
        complete: bool,
        skeleton: Option<&FocusAreaSkeleton>,
    ) -> Result<Self, AppError> {
        let text = decode_text(bytes)?;
        let value = parse_json(text.as_bytes())?;
        Self::from_value_with_skeleton(value, sources, complete, skeleton)
    }

    /// Keeps the original JSON so optional metadata and authored ordering survive.
    #[cfg(test)]
    fn from_value(
        value: Value,
        sources: &SourceSnapshot,
        complete: bool,
    ) -> Result<Self, AppError> {
        Self::from_value_with_skeleton(value, sources, complete, None)
    }

    /// Validates and canonicalizes a map while retaining skeleton authority.
    fn from_value_with_skeleton(
        value: Value,
        sources: &SourceSnapshot,
        complete: bool,
        skeleton: Option<&FocusAreaSkeleton>,
    ) -> Result<Self, AppError> {
        let mut map = if value.get("schemaVersion").is_none() {
            let draft: MapDraft = serde_json::from_value(value).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid focus-area map draft",
                    error,
                )
            })?;
            map_from_draft(draft, skeleton)?
        } else {
            serde_json::from_value::<Map>(value).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid focus-area map",
                    error,
                )
            })?
        };
        if map.schema_version != 3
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
        for chapter in &mut map.chapters {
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
            if let Some(adjustment) = &chapter.boundary_adjustment
                && (adjustment.reason.trim().is_empty()
                    || adjustment.assigned_chapter_ids.is_empty()
                    || adjustment
                        .assigned_chapter_ids
                        .iter()
                        .any(|id| !valid_id(id)))
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid chapter boundary adjustment",
                ));
            }
            cover(&chapter.content, sources, &mut coverage, Some(&mut content))?;
            if chapter.applicability.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Chapter requires sources and applicability",
                ));
            }
            let raw_lines = sources.raw_output(&chapter.content.path)?;
            let automatic_spans = {
                let (frontmatter, structural_preamble) =
                    governing_spans(&chapter.content.path, raw_lines);
                frontmatter
                    .into_iter()
                    .chain(structural_preamble)
                    .collect::<Vec<_>>()
            };
            for source in &chapter.sources {
                validate_span(source)?;
                sources.span(source)?;
            }
            for context in &mut chapter.applicability {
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
                if let Some(scope) = &context.necessary_path_scope {
                    validate_path_scope(scope)?;
                }
                for span in &context.declarations {
                    if spans_overlap(span, &chapter.content)?
                        || automatic_spans
                            .iter()
                            .map(|automatic| spans_overlap(span, automatic))
                            .collect::<Result<Vec<_>, _>>()?
                            .into_iter()
                            .any(|overlaps| overlaps)
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Applicability declarations must not duplicate chapter content",
                        ));
                    }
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
            for (_, path, lines) in sources
                .files()
                .filter(|(root, _, _)| *root == "instruction-set-raw")
            {
                let (frontmatter, structural_preamble) = governing_spans(path, lines);
                if let Some(span) = frontmatter {
                    cover(&span, sources, &mut coverage, None)?;
                }
                if let Some(span) = structural_preamble {
                    cover(&span, sources, &mut coverage, None)?;
                }
            }
            let mut uncovered = BTreeMap::<String, Vec<(usize, usize)>>::new();
            for (root, path, lines) in sources
                .files()
                .filter(|(root, _, _)| *root == "instruction-set-raw")
            {
                let covered = coverage.get(root).and_then(|files| files.get(path));
                for (index, line) in lines.iter().enumerate() {
                    if !line.trim().is_empty()
                        && !covered.is_some_and(|lines| lines.contains(&(index + 1)))
                    {
                        let intervals = uncovered.entry(path.to_owned()).or_default();
                        if let Some((_, end)) = intervals.last_mut()
                            && *end + 1 == index + 1
                        {
                            *end = index + 1;
                        } else {
                            intervals.push((index + 1, index + 1));
                        }
                    }
                }
            }
            if !uncovered.is_empty() {
                let response = uncovered
                    .into_iter()
                    .map(|(path, intervals)| {
                        json!({
                            "path": path,
                            "intervals": intervals.into_iter().map(|(start, end)| {
                                json!({"startLine": start, "endLine": end})
                            }).collect::<Vec<_>>()
                        })
                    })
                    .collect::<Vec<_>>();
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!("Uncovered raw input intervals: {}", json!(response)),
                ));
            }
        }
        if let Some(skeleton) = skeleton {
            Self::validate_skeleton_binding(&map, skeleton, complete)?;
        }
        canonicalize_direct_sources(&mut map, sources)?;
        let value = serde_json::to_value(&map)?;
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
            if chapter
                .sources
                .iter()
                .any(|source| source.root == "instruction-set-raw")
                && (sources.has_direct_source(&chapter.content.path)? || chains.is_empty())
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Chapter '{}' uses raw-only provenance without a genuinely expanded output",
                        chapter.id
                    ),
                ));
            }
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

/// Accepts omitted, null, or explicit source mappings in worker drafts.
fn deserialize_optional_sources<'de, D>(deserializer: D) -> Result<Vec<Span>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<Span>>::deserialize(deserializer)?.unwrap_or_default())
}

/// Replaces an omitted unchanged-direct source mapping with canonical provenance.
fn canonicalize_direct_sources(map: &mut Map, sources: &SourceSnapshot) -> Result<(), AppError> {
    for chapter in &mut map.chapters {
        if !sources.direct_source_matches_raw(&chapter.content.path)? {
            if chapter.sources.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Chapter '{}' requires explicit provenance for edited or expanded content",
                        chapter.id
                    ),
                ));
            }
            continue;
        }
        let canonical = Span {
            root: "instruction-set-source".to_owned(),
            path: chapter.content.path.clone(),
            start_line: chapter.content.start_line,
            end_line: chapter.content.end_line,
        };
        if !chapter.sources.is_empty() && chapter.sources != [canonical.clone()] {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Chapter '{}' has non-canonical provenance for unchanged direct content",
                    chapter.id
                ),
            ));
        }
        chapter.sources = vec![canonical];
    }
    Ok(())
}

/// Reports whether two validated spans select overlapping lines from the same source file.
fn spans_overlap(left: &Span, right: &Span) -> Result<bool, AppError> {
    if left.root != right.root || source_path(&left.path)? != source_path(&right.path)? {
        return Ok(false);
    }
    Ok(left.start_line <= right.end_line && right.start_line <= left.end_line)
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
        Self::parse_with_skeleton(bytes, sources, expansion, None)
    }

    /// Parses a complete map and enforces its active skeleton when present.
    fn parse_with_skeleton(
        bytes: &[u8],
        sources: &SourceSnapshot,
        expansion: &Expansion,
        skeleton: Option<&FocusAreaSkeleton>,
    ) -> Result<Self, AppError> {
        let map = ValidatedMap::parse_with_skeleton(bytes, sources, true, skeleton)?;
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
            let metadata = json!({"schemaVersion": 2, "contentSha256": bytes_hash(content.as_bytes()),
                "map": {"schemaVersion": 3, "categories": [self.0.value["categories"][index].clone()], "chapters": chapter_values}});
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
    read_applicability_typed(text)?
        .map(|map| serde_json::to_value(map).map_err(AppError::from))
        .transpose()
}

/// A typed representation of the complete embedded applicability envelope.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EmbeddedApplicabilityEnvelope {
    schema_version: u32,
    content_sha256: String,
    map: Map,
}

/// Reads embedded applicability directly into the focus-area domain model.
pub(crate) fn read_applicability_typed(text: &str) -> Result<Option<Map>, AppError> {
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
    let envelope: EmbeddedApplicabilityEnvelope =
        serde_json::from_slice(&metadata).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid applicability metadata envelope",
                error,
            )
        })?;
    if envelope.schema_version != 2 {
        return Err(invalid("Stale applicability metadata schema version"));
    }
    if envelope.content_sha256 != bytes_hash(content.as_bytes()) {
        return Err(invalid(format!(
            "Stale applicability metadata content digest (recorded {}, observed {})",
            envelope.content_sha256,
            bytes_hash(content.as_bytes())
        )));
    }
    let value = serde_json::to_value(&envelope.map)?;
    validate_applicability_map(&value)?;
    Ok(Some(envelope.map))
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
    if map.schema_version != 3 || map.categories.len() != 1 || map.chapters.is_empty() {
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
            if let Some(scope) = &context.necessary_path_scope {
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
    let raw_lines = sources.raw_output(&chapter.content.path)?;
    let (frontmatter, structural_preamble) = governing_spans(&chapter.content.path, raw_lines);
    if let Some(span) = frontmatter {
        parts.push("Inherited frontmatter:".to_owned());
        parts.push(label(&span)?);
        parts.push(quote(&sources.span(&span)?.join("\n")));
    }
    if let Some(span) = structural_preamble {
        parts.push("Inherited structural preamble:".to_owned());
        parts.push(label(&span)?);
        parts.push(quote(&sources.span(&span)?.join("\n")));
    }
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
    let (active_operation, skeleton) = active_skeleton(session, clock)?;
    let result = validate_inner(session, map_path, clock, complete, skeleton.as_ref());
    drop(active_operation);
    result
}

/// Validates a categorization draft against one exact assignment's chapter spans.
pub(crate) fn validate_categorization_draft(
    session: &Path,
    map_path: &Path,
    chapters: &[(String, Span)],
    clock: &dyn Clock,
    complete: bool,
) -> Result<Value, AppError> {
    let skeleton = FocusAreaSkeleton {
        schema_version: 1,
        generation_id: String::new(),
        preparation_state: session.to_string_lossy().into_owned(),
        chapters: chapters
            .iter()
            .map(|(chapter_id, content_span)| SkeletonChapter {
                chapter_id: chapter_id.clone(),
                content_span: content_span.clone(),
                canonical_sources: None,
                requires_explicit_source_mapping: false,
                frontmatter_span: None,
                structural_preamble_span: None,
                extracted_apply_to_globs: Vec::new(),
                necessary_path_scope_candidate: None,
                known_reference_alternatives: Vec::new(),
                expanded_only: false,
            })
            .collect(),
    };
    validate_inner(session, map_path, clock, complete, Some(&skeleton))
}

fn validate_inner(
    session: &Path,
    map_path: &Path,
    clock: &dyn Clock,
    complete: bool,
    skeleton: Option<&FocusAreaSkeleton>,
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
    let map = ValidatedMap::parse_with_skeleton(&bytes, &sources, complete, skeleton)?;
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
    let (active_operation, skeleton) = active_skeleton(session, clock)?;
    let _operation_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    focus_area_generation::ensure_generation_unsealed(session, clock)?;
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
    // Replace may repair ranges made stale by a regenerated skeleton. Parse the
    // existing contribution without that new constraint; the combined result is
    // still bound to the active skeleton after the repair below.
    let existing_skeleton = if matches!(&operation, MapOperation::Replace { .. }) {
        None
    } else {
        skeleton.as_ref()
    };
    let mut document = if let Some(bytes) = transaction.read_bytes()? {
        ValidatedMap::parse_with_skeleton(&bytes, &sources, empty, existing_skeleton)?.value
    } else {
        json!({"schemaVersion": 3, "categories": [], "chapters": []})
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
            document = json!({"schemaVersion": 3, "categories": [], "chapters": []});
        }
        MapOperation::Append(bytes) => {
            let incoming =
                ValidatedMap::parse_with_skeleton(&bytes, &sources, false, skeleton.as_ref())?
                    .value;
            merge_map(&mut document, &incoming, false)?;
        }
        MapOperation::Replace {
            bytes,
            remove_chapter_ids,
        } => {
            // A replacement contribution may contain only one member of an
            // existing split range. Validate the combined repair atomically
            // below, where every assigned skeleton range is available.
            let mut incoming: Value = parse_json(decode_text(&bytes)?.as_bytes())?;
            resolve_repair_content(&mut incoming, &document, skeleton.as_ref())?;
            let incoming =
                ValidatedMap::from_value_with_skeleton(incoming, &sources, false, None)?.value;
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
    let validated =
        ValidatedMap::from_value_with_skeleton(document, &sources, empty, skeleton.as_ref())?;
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
    drop(active_operation);
    Ok(result)
}

/// Supplies authoritative spans for unchanged chapters in a repair draft.
fn resolve_repair_content(
    incoming: &mut Value,
    existing: &Value,
    skeleton: Option<&FocusAreaSkeleton>,
) -> Result<(), AppError> {
    let Some(chapters) = incoming
        .as_object_mut()
        .and_then(|object| object.get_mut("chapters"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    for chapter in chapters {
        let Some(object) = chapter.as_object_mut() else {
            continue;
        };
        if object.contains_key("content")
            || object
                .get("boundaryAdjustment")
                .is_some_and(|value| !value.is_null())
        {
            continue;
        }
        let Some(chapter_id) = object.get("id").and_then(Value::as_str) else {
            continue;
        };
        let authoritative = skeleton
            .and_then(|value| {
                value
                    .chapters
                    .iter()
                    .find(|chapter| chapter.chapter_id == chapter_id)
            })
            .map(|chapter| serde_json::to_value(&chapter.content_span))
            .transpose()
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Cannot resolve unchanged repair chapter",
                    error,
                )
            })?
            .or_else(|| {
                existing
                    .get("chapters")
                    .and_then(Value::as_array)
                    .and_then(|chapters| {
                        chapters.iter().find(|existing| {
                            existing.get("id").and_then(Value::as_str) == Some(chapter_id)
                        })
                    })
                    .and_then(|chapter| chapter.get("content"))
                    .cloned()
            });
        if let Some(content) = authoritative {
            object.insert("content".to_owned(), content);
        }
    }
    Ok(())
}

/// Retains the active generation lock and optional skeleton for map authoring.
fn active_skeleton(
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<
    (
        Option<focus_area_generation::OperationLock>,
        Option<FocusAreaSkeleton>,
    ),
    AppError,
> {
    let preparation_state = fs::canonicalize(preparation_state).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve preparation state",
            error,
        )
    })?;
    let Some(generations) = preparation_state.parent() else {
        return Ok((None, None));
    };
    if generations.file_name().and_then(|name| name.to_str()) != Some("fa") {
        return Ok((None, None));
    }
    let Some(session) = generations.parent() else {
        return Ok((None, None));
    };
    let operation = focus_area_generation::OperationLock::shared(session, clock)?;
    let skeleton = active_skeleton_for_operation(&operation, &preparation_state, clock)?;
    Ok((Some(operation), skeleton))
}

fn active_skeleton_for_operation(
    operation: &focus_area_generation::OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<Option<FocusAreaSkeleton>, AppError> {
    let Some((path, digest)) = focus_area_generation::active_skeleton_if_present_locked(
        operation,
        preparation_state,
        clock,
    )?
    else {
        return Ok(None);
    };
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Active focus-area skeleton is missing",
        )
    })?;
    let skeleton: FocusAreaSkeleton = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid active focus-area skeleton",
            error,
        )
    })?;
    let generation_id = preparation_state
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Invalid preparation generation path"))?;
    if skeleton.schema_version != 1
        || skeleton.generation_id != generation_id
        || skeleton.preparation_state != preparation_state.display().to_string()
        || bytes_hash(&bytes).to_ascii_lowercase() != digest
    {
        return Err(invalid(
            "Active focus-area skeleton binding is inconsistent",
        ));
    }
    Ok(Some(skeleton))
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

/// Recognizes paths that enter an immutable assembly revision directory.
fn is_assembly_revision_path(relative: &Path) -> bool {
    // The first component can become the immutable revision directory itself.
    // Assembly IDs use eight hexadecimal characters to match the assembly allocator.
    let is_revision = |component: std::path::Component<'_>| {
        component.as_os_str().to_str().is_some_and(|name| {
            let Some(revision) = name.strip_prefix("a-") else {
                return false;
            };
            revision.len() == 8 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    };
    let mut components = relative.components().peekable();
    if components.next().is_some_and(&is_revision) {
        return true;
    }
    while let Some(component) = components.next() {
        // Later revision names protect only directory components; a final worker
        // map may legitimately use a regular filename such as a-deadbeef.
        if components.peek().is_some() && is_revision(component) {
            return true;
        }
    }
    false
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
    let existing_parent = existing;
    let canonical_parent = fs::canonicalize(existing_parent).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve map directory",
            error,
        )
    })?;
    let relative = parent.strip_prefix(existing_parent).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve map directory ancestry",
        )
    })?;
    let mut candidate_parent = canonical_parent;
    for component in relative.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Map path cannot contain unresolved parent components",
                ));
            }
            std::path::Component::Normal(value) => candidate_parent.push(value),
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Map path has invalid components",
                ));
            }
        }
    }
    let candidate = fs::canonicalize(path)
        .unwrap_or_else(|_| candidate_parent.join(path.file_name().unwrap_or_default()));
    let protected_names = [
        "focus-area-cache-operation",
        "focus-area-cache-operation.lock",
        "focus-areas",
        "focus-areas.lock",
        "assembly-current.json",
        "assembly-current.json.lock",
        "generation-seal.json",
        "generation-seal.json.lock",
        "focus-area-generation.json",
        "focus-area-generation.json.lock",
        "focus-area-source-identity.json",
        "focus-area-source-identity.json.lock",
        "focus-area-expansion-status.json",
        "focus-area-expansion-status.json.lock",
    ];
    let parent_session = session
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "fa"))
        .and_then(Path::parent);
    if [Some(session.as_path()), parent_session]
        .into_iter()
        .flatten()
        .any(|root| {
            protected_names
                .iter()
                .any(|name| candidate.starts_with(root.join(name)))
        })
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Map path aliases a protected resource",
        ));
    }
    if let Some(parent_session) = parent_session {
        for protected in ["is", "fa"] {
            let protected = parent_session.join(protected);
            if candidate.starts_with(&protected)
                && !(protected.file_name().is_some_and(|name| name == "fa")
                    && candidate.starts_with(&session))
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Map path is inside a parent-session protected resource",
                ));
            }
        }
    }
    if let Ok(relative) = candidate.strip_prefix(&session)
        && is_assembly_revision_path(relative)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Map path is inside a protected assembly revision",
        ));
    }
    for protected in [
        "instruction-set-source",
        "instruction-set-raw",
        "focus-areas",
        "is",
        "fa",
        "scope-verification.json",
    ] {
        let resource = session.join(protected);
        if candidate.starts_with(&resource) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Map path is inside a protected resource",
            ));
        }
    }
    Ok(())
}

/// Merges only exact chapter retries and requires explicit replacements.
fn merge_map(document: &mut Value, incoming: &Value, replace: bool) -> Result<(), AppError> {
    let mut document_map: Map = serde_json::from_value(document.clone()).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid existing focus-area map",
            error,
        )
    })?;
    let incoming: Map = serde_json::from_value(incoming.clone()).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid incoming focus-area map",
            error,
        )
    })?;
    for category in &incoming.categories {
        let current = &mut document_map.categories;
        if let Some(existing) = current.iter().find(|existing| existing.id == category.id) {
            if existing.title != category.title {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Conflicting category title",
                ));
            }
        } else {
            current.push(category.clone());
        }
    }
    for chapter in &incoming.chapters {
        let current = &mut document_map.chapters;
        if let Some(existing) = current
            .iter_mut()
            .find(|existing| existing.id == chapter.id)
        {
            if replace {
                *existing = chapter.clone();
            } else if existing != chapter {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Conflicting chapter",
                ));
            }
        } else if replace && chapter.boundary_adjustment.is_none() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot replace an unknown chapter",
            ));
        } else {
            current.push(chapter.clone());
        }
    }
    document_map.categories.retain(|category| {
        document_map
            .chapters
            .iter()
            .any(|chapter| chapter.category_id == category.id)
    });
    *document = serde_json::to_value(document_map)?;
    Ok(())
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
#[expect(
    clippy::create_dir,
    reason = "Assembly must reject collisions with an abandoned immutable revision"
)]
pub fn assemble(session: &Path, map_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let session = fs::canonicalize(session).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve preparation directory",
            error,
        )
    })?;
    let session = session.as_path();
    for name in ["focus-areas", "instruction-set-categories.md"] {
        if fs::symlink_metadata(session.join(name))
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Legacy assembly output must not be a link",
            ));
        }
    }
    // Reject sealed work before taking the parent session operation lock. This
    // keeps late mutation errors classified as stale even when publication or
    // another reader owns the parent operation lock.
    {
        let _source_lock = ResourceLock::open_existing_parent(
            &session.join("focus-area-cache-operation"),
            LockMode::Shared,
            clock,
        )?;
        focus_area_generation::ensure_generation_unsealed(session, clock)?;
    }
    let (active_operation, skeleton) = active_skeleton(session, clock)?;
    // The generation hierarchy is operation -> artifact tree -> canonical map.
    // Keeping these locks through parsing and publication prevents readers from
    // combining a coherent artifact tree with bytes from another map transaction.
    let _source_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    focus_area_generation::ensure_generation_unsealed(session, clock)?;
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
    let map = CompleteMap::parse_with_skeleton(&map, &sources, &expansion, skeleton.as_ref())?;
    let documents = map.render(&sources)?;
    if session.join("assembly-current.json").try_exists()? {
        focus_area_generation::read_assembly_current(session, clock)?;
    }
    let assembly = allocate_assembly(session)?;
    fs::create_dir(assembly.join("focus-areas"))?;
    for (path, text) in documents {
        fs::write(assembly.join(path), text.as_bytes())?;
    }
    let outputs_sha256 = focus_area_generation::assembled_outputs_digest_from_map_sha256(
        &assembly,
        &map_sha256,
        clock,
    )?;
    let assembly_id = assembly
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Assembly directory name is not valid UTF-8",
            )
        })?
        .to_owned();
    FileTransaction::open(&session.join("assembly-current.json"), clock)?.write_bytes(
        &serde_json::to_vec(&AssemblyCurrent {
            schema_version: 1,
            revision_id: assembly_id.clone(),
            focus_area_directory: assembly
                .join("focus-areas")
                .to_str()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Assembly path is not valid Unicode",
                    )
                })?
                .to_owned(),
            categories_path: assembly
                .join("instruction-set-categories.md")
                .to_str()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Assembly catalog path is not valid Unicode",
                    )
                })?
                .to_owned(),
            assembled_at_utc: clock.now().to_string(),
            assembly_id: assembly_id.clone(),
            assembly_relative_dir: assembly_id,
            map_sha256: map_sha256.clone(),
            assembled_outputs_digest: outputs_sha256.clone(),
        })?,
    )?;
    drop(active_operation);
    Ok(
        json!({"status": "Assembled", "categoryCount": map.0.map.categories.len(), "chapterCount": map.0.map.chapters.len(), "mapSha256": map_sha256, "outputsSha256": outputs_sha256}),
    )
}

/// The generation-local readiness record committed after all rendered bytes exist.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AssemblyCurrent {
    schema_version: u32,
    revision_id: String,
    focus_area_directory: String,
    categories_path: String,
    assembled_at_utc: String,
    assembly_id: String,
    assembly_relative_dir: String,
    map_sha256: String,
    assembled_outputs_digest: String,
}

/// Allocates a fresh generation-local revision without reusing abandoned output.
#[expect(
    clippy::create_dir,
    reason = "Assembly revisions are immutable and collisions must allocate another identity"
)]
fn allocate_assembly(session: &Path) -> Result<PathBuf, AppError> {
    loop {
        let short = Uuid::new_v4().simple().to_string();
        let short = short.get(..8).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Generated assembly ID is incomplete",
            )
        })?;
        let id = format!("a-{short}");
        let path = session.join(id);
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(
    clippy::assertions_on_result_states,
    reason = "Boolean result checks make scenario matrices concise"
)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{Value, json, to_vec};

    use super::{
        CompleteMap, ValidatedMap, base64, merge_map, quote, regroup, remove_chapters, same_origin,
    };
    use crate::focus_area_expansion::Expansion;
    use crate::focus_area_skeleton::{FocusAreaSkeleton, SkeletonChapter};
    use crate::focus_area_source::SourceSnapshot;

    #[test]
    fn reference_fragments_compare_without_normalizing_fragment_separators() {
        assert!(same_origin(r"policy\guide.md", "policy/guide.md"));
        assert!(!same_origin(r"policy.md#a\b", "policy.md#a/b"));
        assert!(!same_origin(
            r"https://example.invalid/a\b",
            "https://example.invalid/a/b"
        ));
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
        let raw_span = |start, end| json!({"root":"instruction-set-raw","path":"guide.md","startLine":start,"endLine":end});
        let source_span = |start, end| json!({"root":"instruction-set-source","path":"guide.md","startLine":start,"endLine":end});
        let map = json!({"schemaVersion":3,"categories":[{"id":"scripts","title":"Scripts"}],
                "chapters":[{"id":"rule","categoryId":"scripts","content":raw_span(3,4),
                    "sources":[source_span(3,4)],"applicability":[{"effectiveScope":"Scripts",
                        "necessaryPathScope":{"base":".","include":["**/*.ps1"]},
                        "declarations":[],"origins":[],"uncertainties":[]}]}]});
        (SourceSnapshot::from_files(files), map)
    }

    #[test]
    fn skeleton_repairs_accept_complete_splits_and_partial_split_replacements() {
        let lines = vec![
            "# Rule".to_owned(),
            "First.".to_owned(),
            "Second.".to_owned(),
            "Third.".to_owned(),
        ];
        let sources = SourceSnapshot::from_files(BTreeMap::from([
            (
                ("instruction-set-source".to_owned(), "guide.md".to_owned()),
                lines.clone(),
            ),
            (
                ("instruction-set-raw".to_owned(), "guide.md".to_owned()),
                lines,
            ),
        ]));
        let raw_span = |start, end| crate::focus_area_source::Span {
            root: "instruction-set-raw".to_owned(),
            path: "guide.md".to_owned(),
            start_line: start,
            end_line: end,
        };
        let skeleton = FocusAreaSkeleton {
            schema_version: 1,
            generation_id: "g-test".to_owned(),
            preparation_state: "state".to_owned(),
            chapters: vec![SkeletonChapter {
                chapter_id: "guide-rule".to_owned(),
                content_span: raw_span(1, 4),
                canonical_sources: None,
                requires_explicit_source_mapping: false,
                frontmatter_span: None,
                structural_preamble_span: None,
                extracted_apply_to_globs: Vec::new(),
                necessary_path_scope_candidate: None,
                known_reference_alternatives: Vec::new(),
                expanded_only: false,
            }],
        };
        let chapter = |id: &str, start, end, scope: &str| {
            json!({
                "id": id,
                "categoryId": "rules",
                "content": raw_span(start, end),
                "sources": [{
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": start,
                    "endLine": end
                }],
                "applicability": [{
                    "effectiveScope": scope,
                    "declarations": [],
                    "origins": [],
                    "uncertainties": []
                }],
                "boundaryAdjustment": {
                    "reason": "Split the semantic scopes.",
                    "assignedChapterIds": ["guide-rule"]
                }
            })
        };
        let original = json!({
            "schemaVersion": 3,
            "categories": [{"id":"rules","title":"Rules"}],
            "chapters": [{
                "id":"guide-rule",
                "categoryId":"rules",
                "content":raw_span(1, 3),
                "sources":[{
                    "root":"instruction-set-source",
                    "path":"guide.md",
                    "startLine":1,
                    "endLine":3
                }],
                "applicability":[{
                    "effectiveScope":"Original",
                    "declarations":[],
                    "origins":[],
                    "uncertainties":[]
                }]
            }]
        });
        assert!(
            ValidatedMap::from_value_with_skeleton(
                original.clone(),
                &sources,
                false,
                Some(&skeleton)
            )
            .is_err()
        );
        let original = ValidatedMap::from_value_with_skeleton(original, &sources, false, None)
            .unwrap()
            .value;
        let mut repaired = original;
        remove_chapters(&mut repaired, &["guide-rule".to_owned()]).unwrap();
        let incoming = json!({
            "schemaVersion": 3,
            "categories": [{"id":"rules","title":"Rules"}],
            "chapters": [
                chapter("guide-rule-heading", 1, 1, "Heading"),
                chapter("guide-rule-body", 2, 4, "Body")
            ]
        });
        let incoming =
            ValidatedMap::from_value_with_skeleton(incoming, &sources, false, None).unwrap();
        merge_map(&mut repaired, incoming.value(), true).unwrap();
        ValidatedMap::from_value_with_skeleton(repaired.clone(), &sources, false, Some(&skeleton))
            .unwrap();

        let partial = json!({
            "schemaVersion": 3,
            "categories": [{"id":"rules","title":"Rules"}],
            "chapters": [chapter("guide-rule-body", 2, 4, "Repaired body")]
        });
        let partial =
            ValidatedMap::from_value_with_skeleton(partial, &sources, false, None).unwrap();
        merge_map(&mut repaired, partial.value(), true).unwrap();
        let validated =
            ValidatedMap::from_value_with_skeleton(repaired, &sources, true, Some(&skeleton))
                .unwrap();
        assert_eq!(validated.map.chapters.len(), 2);

        let invalid = json!({
            "schemaVersion": 3,
            "categories": [{"id":"rules","title":"Rules"}],
            "chapters": [chapter("guide-rule-body", 2, 3, "Still incomplete")]
        });
        assert!(
            ValidatedMap::from_value_with_skeleton(invalid, &sources, true, Some(&skeleton))
                .is_err()
        );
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
    fn omitted_necessary_path_scope_is_allowed_but_legacy_path_scope_is_rejected() {
        let (sources, mut value) = fixture();
        value["chapters"][0]["applicability"][0]
            .as_object_mut()
            .unwrap()
            .remove("necessaryPathScope");
        let validated = ValidatedMap::from_value(value.clone(), &sources, true).unwrap();
        assert!(validated.value["chapters"][0]["applicability"][0]["necessaryPathScope"].is_null());
        value["chapters"][0]["applicability"][0]["pathScope"] = json!({
            "base": ".",
            "include": ["**/*.rs"]
        });
        assert!(ValidatedMap::from_value(value, &sources, true).is_err());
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
        let mut files = BTreeMap::new();
        for root in ["instruction-set-source", "instruction-set-raw"] {
            files.insert(
                (root.to_owned(), "guide.md".to_owned()),
                vec!["# Rule".to_owned(), "Keep it.".to_owned()],
            );
            files.insert(
                (root.to_owned(), "scope.md".to_owned()),
                text.lines().map(str::to_owned).collect(),
            );
        }
        let sources = SourceSnapshot::from_files(files);
        let span = |root, path, end| json!({"root":root,"path":path,"startLine":1,"endLine":end});
        let map = json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],
            "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw","guide.md",2),
                "sources":[span("instruction-set-source","guide.md",2)],"applicability":[{
                    "effectiveScope":"Agent judgment","declarations":[span("instruction-set-raw","scope.md",4)],
                    "origins":[],"uncertainties":[]}]}]});
        let map = CompleteMap::parse_without_expansion(&to_vec(&map).unwrap(), &sources).unwrap();
        let documents = map.render(&sources).unwrap();
        assert!(documents["focus-areas/focus-rules.md"].contains(&format!("````\n{text}\n````")));
    }

    #[test]
    fn rejects_missing_coverage_overlap_and_uncertain_path_exclusions() {
        let (sources, mut value) = fixture();
        value["chapters"][0]["applicability"][0]["declarations"] = json!([]);
        value["chapters"][0]["applicability"][0]["necessaryPathScope"] = Value::Null;
        assert!(ValidatedMap::from_value(value.clone(), &sources, false).is_ok());
        assert!(ValidatedMap::from_value(value.clone(), &sources, true).is_ok());
        assert!(CompleteMap::parse_without_expansion(&to_vec(&value).unwrap(), &sources).is_ok());
        value["chapters"][0]["applicability"][0]["necessaryPathScope"] =
            json!({"base":".","include":["**/*.ps1"]});
        value["chapters"][0]["applicability"][0]["uncertainties"] = json!([{"reason":"Uncertain","evidence":[{
            "root":"instruction-set-raw","path":"guide.md","startLine":2,"endLine":2
        }]}]);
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
        context["necessaryPathScope"] = Value::Null;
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
    fn unchanged_direct_sources_are_canonicalized_and_raw_sources_are_rejected() {
        let (sources, mut value) = fixture();
        value["chapters"][0]
            .as_object_mut()
            .unwrap()
            .remove("sources");
        let canonical = ValidatedMap::from_value(value.clone(), &sources, false).unwrap();
        assert_eq!(
            canonical.value()["chapters"][0]["sources"][0]["root"],
            "instruction-set-source"
        );
        value["chapters"][0]["sources"] = json!([{
            "root":"instruction-set-raw","path":"guide.md","startLine":3,"endLine":4
        }]);
        assert!(ValidatedMap::from_value(value, &sources, false).is_err());
    }

    #[test]
    fn complete_coverage_reports_every_uncovered_interval() {
        let files = BTreeMap::from([
            (
                ("instruction-set-raw".to_owned(), "a.md".to_owned()),
                vec![
                    "Covered".to_owned(),
                    "Gap one".to_owned(),
                    "Gap two".to_owned(),
                    "Tail".to_owned(),
                ],
            ),
            (
                ("instruction-set-raw".to_owned(), "b.md".to_owned()),
                vec!["Other file".to_owned()],
            ),
        ]);
        let sources = SourceSnapshot::from_files(files);
        let map = json!({
            "schemaVersion":3,
            "categories":[{"id":"rules","title":"Rules"}],
            "chapters":[{
                "id":"rule","categoryId":"rules",
                "content":{"root":"instruction-set-raw","path":"a.md","startLine":1,"endLine":1},
                "sources":[{"root":"instruction-set-raw","path":"a.md","startLine":1,"endLine":1}],
                "applicability":[{
                    "effectiveScope":"All files",
                    "declarations":[],
                    "origins":[],
                    "uncertainties":[]
                }]
            }]
        });
        let error = ValidatedMap::from_value(map, &sources, true).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("a.md"));
        assert!(message.contains("\"startLine\":2"));
        assert!(message.contains("\"endLine\":4"));
        assert!(message.contains("b.md"));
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
        value["schemaVersion"] = json!(1);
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
            let value = json!({"schemaVersion":3,"categories":categories,"chapters":chapters});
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
                "origins":origins,"uncertainties":[],"necessaryPathScope":null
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
        let mut map = json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],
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
                "declarations":declarations,"uncertainties":uncertainty,"necessaryPathScope":null
            })
        };
        let map = json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],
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
            "origins":["https://example.invalid/target"],"uncertainties":[],"necessaryPathScope":null});
        let mut map = json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],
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
            "necessaryPathScope":null
        });
        let referred = json!({
            "effectiveScope":"Agent workflows.",
            "declarations":[span("instruction-set-source","agent.md",1,1)],
            "origins":[uri],
            "uncertainties":[],
            "necessaryPathScope":null
        });
        let mut map = json!({
            "schemaVersion":3,
            "categories":[{"id":"ps","title":"PowerShell"}],
            "chapters":[
                {
                    "id":"ps-stable-target","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",1,2),
                    "sources":[span("instruction-set-source","ps.md",1,2)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-supported-edge-cases","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",3,4),
                    "sources":[span("instruction-set-source","ps.md",3,4)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-strict-execution","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",5,6),
                    "sources":[span("instruction-set-source","ps.md",5,6)],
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
            "schemaVersion":3,
            "categories":[{"id":"ps","title":"PowerShell"}],
            "chapters":[
                {
                    "id":"ps-stable-target","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",1,2),
                    "sources":[span("instruction-set-source","ps.md",1,2)],
                    "applicability":[direct]
                },
                {
                    "id":"ps-straddling","categoryId":"ps",
                    "content":span("instruction-set-raw","ps.md",3,6),
                    "sources":[span("instruction-set-source","ps.md",3,6)],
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
            "schemaVersion":3,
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
                    "sources":[span("instruction-set-source","original-ps.md",5,6)],
                    "applicability":[direct, referred]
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
            "schemaVersion":3,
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
            "schemaVersion":3,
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
            "origins":["https://example.invalid/guide"],"uncertainties":[],"necessaryPathScope":null
        });
        let section_alt = json!({
            "effectiveScope":"Section","declarations":[],
            "origins":["https://example.invalid/guide#sec"],"uncertainties":[],"necessaryPathScope":null
        });
        let mut map = json!({
            "schemaVersion":3,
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

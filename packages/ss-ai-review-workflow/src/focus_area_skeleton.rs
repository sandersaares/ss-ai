//! Deterministic mechanical preparation of focus-area chapters.
#![allow(
    clippy::indexing_slicing,
    reason = "Source coordinates and bounded line tables are derived from the same validated line array"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "One-based line counters remain bounded by the loaded source length"
)]
#![allow(
    clippy::cast_possible_truncation,
    reason = "Validated source lines fit the current process address space"
)]
#![allow(
    clippy::string_slice,
    reason = "Digest prefixes contain only ASCII hexadecimal bytes"
)]

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ss_ai_review_context::{bytes_hash, powershell_json};
use ss_ai_runtime::{Clock, LockMode, ResourceLock, caused_by, fail, read_bytes};

use crate::focus_area_expansion::Expansion;
use crate::focus_area_generation::{self, OperationLock};
use crate::focus_area_map::PathScope;
use crate::focus_area_source::{SourceSnapshot, Span, source_path};

/// Identifies the deterministic chapter-skeleton schema.
const SCHEMA_VERSION: u32 = 1;

/// Mechanical chapter inventory supplied to semantic categorization workers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted skeleton has one exact versioned shape"
)]
pub struct FocusAreaSkeleton {
    /// Schema version of the immutable skeleton.
    pub schema_version: u32,
    /// Active generation owning this skeleton.
    pub generation_id: String,
    /// Canonical generation-local preparation directory.
    pub preparation_state: String,
    /// Stable deterministic chapter inventory in source order.
    pub chapters: Vec<SkeletonChapter>,
}

/// One deterministic source chapter and its mechanical context.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted skeleton chapter has one exact versioned shape"
)]
pub struct SkeletonChapter {
    /// Stable chapter identity generated from source path and heading.
    pub chapter_id: String,
    /// Raw-source lines owned by this chapter.
    pub content_span: Span,
    /// Canonical direct provenance, when the source and raw trees are identical.
    pub canonical_sources: Option<Vec<Span>>,
    /// Whether a categorization worker must provide ordered direct provenance.
    pub requires_explicit_source_mapping: bool,
    /// True frontmatter lines inherited by every chapter in the file.
    pub frontmatter_span: Option<Span>,
    /// Non-substantive lines between frontmatter and the first heading.
    pub structural_preamble_span: Option<Span>,
    /// Globs parsed from true YAML frontmatter.
    pub extracted_apply_to_globs: Vec<String>,
    /// Conservative file-level path filter candidate.
    pub necessary_path_scope_candidate: Option<PathScope>,
    /// Pre-resolved reference chains covering this content range.
    pub known_reference_alternatives: Vec<KnownReferenceAlternative>,
    /// Whether the content exists only in finalized expanded output.
    pub expanded_only: bool,
}

/// Mechanical reference context that a categorization worker may confirm or refine.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted reference alternative has one exact versioned shape"
)]
pub struct KnownReferenceAlternative {
    /// Canonical reference URIs in chain order.
    pub origins: Vec<String>,
    /// External declaration spans supplied by the chain.
    pub declarations: Vec<Span>,
    /// Referrer scopes in chain order.
    pub scope: String,
}

/// Publishes an immutable skeleton and binds it to the active generation.
///
/// The skeleton file is written before the authority pointer, so an interrupted
/// command can leave only an unreferenced content-addressed orphan.
pub fn generate(preparation_state: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let preparation_state = fs::canonicalize(preparation_state).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve preparation state",
            error,
        )
    })?;
    let generation_id = preparation_state
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid generation path",
            )
        })?
        .to_owned();
    let session = preparation_state
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation state is not in a managed generation",
            )
        })?;
    let operation = OperationLock::exclusive(session, clock)?;
    let active = focus_area_generation::validate_active_generation_locked(
        &operation,
        &preparation_state,
        clock,
    )?;
    if active.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Preparation state does not match the active generation",
        ));
    }
    let _generation_lock = ResourceLock::open_existing_parent(
        &preparation_state.join(focus_area_generation::OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    focus_area_generation::ensure_generation_unsealed(&preparation_state, clock)?;
    let sources = SourceSnapshot::read(&preparation_state, clock)?;
    let expansion_bytes = read_bytes(
        &preparation_state.join("focus-area-expansion-status.json"),
        clock,
    )?
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Expansion status is missing",
        )
    })?;
    let expansion = Expansion::parse(&expansion_bytes, &sources, true)?;
    let skeleton = build_skeleton(&generation_id, &preparation_state, &sources, &expansion)?;
    let bytes = powershell_json(&serde_json::to_value(&skeleton)?)?;
    let digest = bytes_hash(bytes.as_bytes()).to_ascii_lowercase();
    let directory = preparation_state.join("skeletons");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("sk-{}.json", &digest[..8]));
    if let Ok(existing) = fs::read(&path) {
        if existing != bytes.as_bytes() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Skeleton content-address collision",
            ));
        }
    } else {
        let temporary =
            directory.join(format!(".sk-{}-{}.tmp", &digest[..8], uuid::Uuid::new_v4()));
        fs::write(&temporary, bytes.as_bytes())?;
        if let Err(error) = fs::rename(&temporary, &path) {
            if path.exists() && fs::read(&path)? == bytes.as_bytes() {
                // Another identical writer published the immutable object first.
            } else {
                return Err(error.into());
            }
        }
    }
    focus_area_generation::record_active_skeleton_locked(
        &operation,
        &preparation_state,
        path.to_str().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Skeleton path is not UTF-8",
            )
        })?,
        &digest,
        clock,
    )?;
    Ok(serde_json::json!({
        "skeletonPath": path,
        "skeletonSha256": digest,
        "chapterCount": skeleton.chapters.len()
    }))
}

/// Builds a deterministic inventory without mutating preparation state.
fn build_skeleton(
    generation_id: &str,
    preparation_state: &Path,
    sources: &SourceSnapshot,
    expansion: &Expansion,
) -> Result<FocusAreaSkeleton, AppError> {
    let mut chapters = Vec::new();
    let mut used_ids = HashSet::new();
    for (root, path, lines) in sources
        .files()
        .filter(|(root, _, lines)| *root == "instruction-set-raw" && !lines.is_empty())
    {
        let (frontmatter, structural) = governing_spans(path, lines);
        let frontmatter_end = frontmatter
            .as_ref()
            .map_or(0, |span| span.end_line as usize);
        let apply_to = frontmatter
            .as_ref()
            .map(|_| extract_apply_to_globs(&lines[..frontmatter_end]))
            .unwrap_or_default();
        let scope_base = instruction_scope_base(path);
        let necessary = (!apply_to.is_empty()).then(|| PathScope {
            base: scope_base,
            include: apply_to.clone(),
        });
        let headings = heading_positions(lines);
        let first_heading = lines
            .iter()
            .enumerate()
            .skip(frontmatter_end)
            .find_map(|(index, _)| headings[index].then_some(index + 1));
        let content_start = if let (Some(first_heading), Some(_)) = (first_heading, &structural) {
            first_heading
        } else {
            frontmatter_end + 1
        };
        let headings: Vec<_> = lines
            .iter()
            .enumerate()
            .skip(content_start.saturating_sub(1))
            .filter_map(|(index, _)| headings[index].then_some(index + 1))
            .collect();
        let mut starts: Vec<usize> = if headings.is_empty() {
            vec![content_start]
        } else {
            let mut starts = headings;
            if content_start < starts[0] {
                starts.insert(0, content_start);
            }
            starts
        };
        for boundary in expansion.output_boundaries_for_path(path, sources)? {
            if boundary as usize > content_start && boundary as usize <= lines.len() {
                starts.push(boundary as usize);
            }
        }
        starts.sort_unstable();
        starts.dedup();
        let mut ends = starts
            .iter()
            .skip(1)
            .map(|start| start.saturating_sub(1))
            .collect::<Vec<_>>();
        ends.push(lines.len());
        for (start, end) in starts.into_iter().zip(ends) {
            if start > end
                || lines
                    .get(start - 1..end)
                    .is_some_and(|selected| selected.iter().all(|line| line.trim().is_empty()))
            {
                continue;
            }
            let heading = heading_title(lines, start - 1).unwrap_or_else(|| "body".to_owned());
            let chapter_id = allocate_chapter_id(path, &heading, chapters.len() + 1, &mut used_ids);
            let content_span = span(root, path, start as u64, end as u64);
            let canonical = sources.direct_source_matches_raw(path)?.then(|| {
                vec![Span {
                    root: "instruction-set-source".to_owned(),
                    path: path.to_owned(),
                    start_line: content_span.start_line,
                    end_line: content_span.end_line,
                }]
            });
            let known_reference_alternatives = known_alternatives(expansion, &content_span)?;
            let expanded_only =
                !sources.has_direct_source(path)? && !known_reference_alternatives.is_empty();
            chapters.push(SkeletonChapter {
                chapter_id,
                canonical_sources: canonical.clone(),
                requires_explicit_source_mapping: canonical.is_none() && !expanded_only,
                frontmatter_span: frontmatter.clone(),
                structural_preamble_span: structural.clone(),
                extracted_apply_to_globs: apply_to.clone(),
                necessary_path_scope_candidate: necessary.clone(),
                known_reference_alternatives,
                content_span,
                expanded_only,
            });
        }
    }
    chapters.sort_by(|left, right| {
        left.content_span.path.cmp(&right.content_span.path).then(
            left.content_span
                .start_line
                .cmp(&right.content_span.start_line),
        )
    });
    Ok(FocusAreaSkeleton {
        schema_version: SCHEMA_VERSION,
        generation_id: generation_id.to_owned(),
        preparation_state: preparation_state.display().to_string(),
        chapters,
    })
}

/// Resolves an instruction snapshot path to its logical repository scope.
fn instruction_scope_base(path: &str) -> String {
    let path = path.replace('\\', "/");
    if path.starts_with("external/") {
        return ".".to_owned();
    }
    if path.starts_with(".github/instructions/") || path == ".github/copilot-instructions.md" {
        return ".".to_owned();
    }
    if let Some((base, _)) = path.split_once("/.github/instructions/") {
        return base.to_owned();
    }
    if let Some((base, _)) = path.split_once("/.github/copilot-instructions.md") {
        return base.to_owned();
    }
    path.rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(base, _)| base.to_owned())
}

/// Returns true when the line begins an ATX or setext Markdown heading.
fn heading_at(lines: &[String], index: usize) -> bool {
    let line = &lines[index];
    if markdown_indentation(line) >= 4 {
        return false;
    }
    let trimmed = line.trim_start();
    let marker_count = trimmed
        .chars()
        .take_while(|character| *character == '#')
        .count();
    let atx = (1..=6).contains(&marker_count)
        && trimmed
            .get(marker_count..)
            .is_some_and(|rest| rest.starts_with(char::is_whitespace));
    atx || lines
        .get(index + 1)
        .is_some_and(|underline| is_setext_underline(underline))
}

/// Marks Markdown headings while excluding headings inside fenced code blocks.
fn heading_positions(lines: &[String]) -> Vec<bool> {
    let mut positions = Vec::with_capacity(lines.len());
    let mut fence: Option<(char, usize)> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let indentation = markdown_indentation(line);
        let marker = trimmed.chars().next();
        let marker_count = marker.map_or(0, |marker| {
            trimmed
                .chars()
                .take_while(|character| *character == marker)
                .count()
        });
        let candidate = if indentation < 4 && marker_count >= 3 && matches!(marker, Some('`' | '~'))
        {
            marker.map(|marker| (marker, marker_count))
        } else {
            None
        };
        if let Some((active_marker, active_count)) = fence {
            positions.push(false);
            if candidate.is_some_and(|candidate| {
                candidate.0 == active_marker
                    && candidate.1 >= active_count
                    && trimmed
                        .get(candidate.1..)
                        .is_some_and(|remaining| remaining.trim().is_empty())
            }) {
                fence = None;
            }
            continue;
        }
        if let Some(candidate) = candidate {
            fence = Some(candidate);
            positions.push(false);
            continue;
        }
        positions.push(indentation < 4 && heading_at(lines, index));
    }
    positions
}

/// Counts leading Markdown indentation, with a tab advancing to the next
/// four-column boundary.
fn markdown_indentation(line: &str) -> usize {
    line.chars()
        .take_while(|character| character.is_whitespace() && *character != '\n')
        .fold(0_usize, |width, character| match character {
            '\t' => width.saturating_add(4).div_euclid(4).saturating_mul(4),
            _ => width.saturating_add(1),
        })
}

/// Extracts a heading title for deterministic identity allocation.
fn heading_title(lines: &[String], index: usize) -> Option<String> {
    let line = lines[index].trim();
    if line.starts_with('#') {
        return Some(
            line.trim_start_matches('#')
                .trim()
                .trim_end_matches('#')
                .trim()
                .to_owned(),
        );
    }
    lines
        .get(index + 1)
        .filter(|line| is_setext_underline(line))
        .map(|_| line.to_owned())
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 2
        && (trimmed.chars().all(|character| character == '=')
            || trimmed.chars().all(|character| character == '-'))
}

/// Recognizes only blank, HTML-comment, or standalone file-scope metadata lines.
fn structural_only(lines: &[String]) -> bool {
    let mut in_comment = false;
    for line in lines {
        let mut remaining = line.trim();
        if in_comment {
            let Some((_, after)) = remaining.split_once("-->") else {
                continue;
            };
            in_comment = false;
            remaining = after.trim_start();
        }
        let mut substantive = String::new();
        loop {
            let Some(start) = remaining.find("<!--") else {
                substantive.push_str(remaining);
                break;
            };
            substantive.push_str(&remaining[..start]);
            let after_start = &remaining[start + 4..];
            if let Some((_, after)) = after_start.split_once("-->") {
                remaining = after.trim_start();
            } else {
                in_comment = true;
                break;
            }
        }
        let trimmed = substantive.trim();
        if trimmed.is_empty()
            || trimmed
                .strip_prefix("Applies to:")
                .is_some_and(|value| !value.trim().is_empty())
            || trimmed
                .strip_prefix("Scope:")
                .is_some_and(|value| !value.trim().is_empty())
        {
            continue;
        }
        return false;
    }
    true
}

fn frontmatter_span(path: &str, lines: &[String]) -> Option<Span> {
    if lines.first()?.trim() != "---" {
        return None;
    }
    let end = lines
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, line)| (line.trim() == "---").then_some(index + 1))?;
    if !valid_yaml_mapping(&lines[1..end.saturating_sub(1)]) {
        return None;
    }
    Some(span("instruction-set-raw", path, 1, end as u64))
}

/// Requires a syntactic mapping entry so prose delimiter lines are not frontmatter.
fn valid_yaml_mapping(lines: &[String]) -> bool {
    let mut found_mapping = false;
    let mut block_scalar_indent = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indentation = line
            .chars()
            .take_while(|character| character.is_whitespace())
            .count();
        if block_scalar_indent.is_some_and(|block_indent| indentation > block_indent) {
            continue;
        }
        block_scalar_indent = None;
        let is_mapping = trimmed.split_once(':').is_some_and(|(key, _)| {
            !key.trim().is_empty()
                && key.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                })
        });
        let is_list_item = trimmed == "-" || trimmed.starts_with("- ");
        if indentation == 0 {
            if !is_mapping {
                return false;
            }
            found_mapping = true;
        } else if !found_mapping || !(is_mapping || is_list_item) {
            return false;
        }
        if let Some((_, value)) = trimmed.split_once(':')
            && matches!(value.trim(), "|" | "|-" | "|+" | ">" | ">-" | ">+")
        {
            block_scalar_indent = Some(indentation);
        }
    }
    found_mapping
}

/// Returns deterministic inherited mechanical spans for one raw source file.
pub(crate) fn governing_spans(path: &str, lines: &[String]) -> (Option<Span>, Option<Span>) {
    let frontmatter = frontmatter_span(path, lines);
    let frontmatter_end = frontmatter
        .as_ref()
        .map_or(0, |span| span.end_line as usize);
    let headings = heading_positions(lines);
    let first_heading = lines
        .iter()
        .enumerate()
        .skip(frontmatter_end)
        .find_map(|(index, _)| headings[index].then_some(index + 1));
    let preamble = first_heading.and_then(|heading| {
        let start = frontmatter_end + 1;
        let end = heading.saturating_sub(1);
        let selected = lines.get(frontmatter_end..end).unwrap_or(&[]);
        (start <= end
            && selected.iter().any(|line| !line.trim().is_empty())
            && structural_only(selected))
        .then(|| span("instruction-set-raw", path, start as u64, end as u64))
    });
    (frontmatter, preamble)
}

fn extract_apply_to_globs(lines: &[String]) -> Vec<String> {
    let mut globs = BTreeSet::new();
    let mut apply_to_list = false;
    for line in lines.iter().skip(1).take_while(|line| line.trim() != "---") {
        let trimmed = line.trim();
        let indentation = line
            .chars()
            .take_while(|character| character.is_whitespace())
            .count();
        if indentation == 0 {
            apply_to_list = false;
            if let Some(value) = trimmed.strip_prefix("applyTo:") {
                apply_to_list = value.trim().is_empty();
                collect_apply_to_globs(value, &mut globs);
            }
        } else if apply_to_list && let Some(value) = trimmed.strip_prefix("- ") {
            collect_apply_to_globs(value, &mut globs);
        }
    }
    globs.into_iter().collect()
}

/// Adds the scalar or inline-list values from one `applyTo` YAML expression.
fn collect_apply_to_globs(value: &str, globs: &mut BTreeSet<String>) {
    let value = value.trim().trim_matches(['[', ']']);
    globs.extend(
        value
            .split(',')
            .map(str::trim)
            .map(|value| value.trim_matches(['"', '\'']))
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    );
}

fn known_alternatives(
    expansion: &Expansion,
    content: &Span,
) -> Result<Vec<KnownReferenceAlternative>, AppError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ReferenceChain {
        chain: Vec<ReferenceLink>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct ReferenceLink {
        #[serde(rename = "referenceId")]
        _reference_id: String,
        uri: String,
        #[serde(rename = "source")]
        _source: Span,
        declarations: Vec<Span>,
        scope: String,
    }

    expansion
        .covering_chain_values(content)?
        .into_iter()
        .map(|chain| {
            let chain: ReferenceChain = serde_json::from_value(chain).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid reference chain",
                    error,
                )
            })?;
            let mut origins = Vec::new();
            let mut declarations = Vec::new();
            let mut scopes = Vec::new();
            for link in chain.chain {
                origins.push(link.uri);
                scopes.push(link.scope);
                declarations.extend(link.declarations);
            }
            Ok(KnownReferenceAlternative {
                origins,
                declarations,
                scope: scopes.join(" > "),
            })
        })
        .collect()
}

fn span(root: &str, path: &str, start_line: u64, end_line: u64) -> Span {
    Span {
        root: root.to_owned(),
        path: path.to_owned(),
        start_line,
        end_line,
    }
}

fn file_slug(path: &str) -> String {
    let normalized = source_path(path).unwrap_or_else(|_| path.to_owned());
    let stem = normalized
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&normalized)
        .rsplit_once('.')
        .map_or_else(|| normalized.as_str(), |(stem, _)| stem);
    slug(stem)
}

/// Bounds chapter identities and resolves collisions across all generated headings.
fn allocate_chapter_id(
    path: &str,
    heading: &str,
    index: usize,
    used_ids: &mut HashSet<String>,
) -> String {
    const MAX_BASE_BYTES: usize = 80;

    let file = file_slug(path);
    let heading = slug(heading);
    let base = match (file.is_empty(), heading.is_empty()) {
        (false, false) => format!("{file}-{heading}"),
        (false, true) => format!("{file}-chapter-{index}"),
        (true, _) => format!("chapter-{index}"),
    };
    let mut base = base;
    if base.len() > MAX_BASE_BYTES {
        base.truncate(base.floor_char_boundary(MAX_BASE_BYTES));
        let trimmed_length = base.trim_end_matches('-').len();
        base.truncate(trimmed_length);
    }
    if used_ids.insert(base.clone()) {
        return base;
    }
    for suffix in 2_u64.. {
        let suffix = format!("-{suffix}");
        let maximum = MAX_BASE_BYTES.saturating_sub(suffix.len());
        let prefix = &base[..base.floor_char_boundary(maximum)];
        let candidate = format!("{}{suffix}", prefix.trim_end_matches('-'));
        if used_ids.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("bounded chapter identifiers always have an available suffix")
}

fn slug(value: &str) -> String {
    let mut result = String::new();
    let mut dash = false;
    for character in value.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            result.push(character);
            dash = false;
        } else if !result.is_empty() {
            dash = true;
        }
        if dash && !result.ends_with('-') {
            result.push('-');
            dash = false;
        }
    }
    result.trim_end_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::Path;

    use serde_json::to_vec;

    use super::build_skeleton;
    use crate::focus_area_consumer::focus_area_applies_to_paths;
    use crate::focus_area_expansion::Expansion;
    use crate::focus_area_source::SourceSnapshot;

    fn sources(files: &[(&str, &[&str])]) -> SourceSnapshot {
        let mut snapshot = BTreeMap::new();
        for (path, lines) in files {
            let lines = lines
                .iter()
                .map(|line| (*line).to_owned())
                .collect::<Vec<_>>();
            for root in ["instruction-set-source", "instruction-set-raw"] {
                snapshot.insert((root.to_owned(), (*path).to_owned()), lines.clone());
            }
        }
        SourceSnapshot::from_files(snapshot)
    }

    #[test]
    fn headingless_guidance_becomes_an_explicit_chapter() {
        let sources = sources(&[(
            "guide.md",
            &[
                "---",
                "applyTo: \"**/*.rs\"",
                "---",
                "Never ignore explicit ownership requirements.",
                "Always document the transfer.",
            ],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        assert_eq!(skeleton.chapters.len(), 1);
        let chapter = &skeleton.chapters[0];
        assert_eq!(chapter.chapter_id, "guide-body");
        assert_eq!(chapter.content_span.start_line, 4);
        assert_eq!(chapter.content_span.end_line, 5);
        assert!(chapter.structural_preamble_span.is_none());
        assert_eq!(
            chapter
                .necessary_path_scope_candidate
                .as_ref()
                .unwrap()
                .include,
            ["**/*.rs"]
        );
    }

    #[test]
    fn structural_preamble_is_inherited_without_swallowing_guidance() {
        let sources = sources(&[(
            "guide.md",
            &[
                "Applies to: agent workflows.",
                "",
                "# Rule",
                "Preserve the caller scope.",
            ],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        let chapter = &skeleton.chapters[0];
        assert_eq!(chapter.content_span.start_line, 3);
        let preamble = chapter.structural_preamble_span.as_ref().unwrap();
        assert_eq!((preamble.start_line, preamble.end_line), (1, 2));
    }

    #[test]
    fn skeleton_uses_reference_uris_and_portable_nested_paths() {
        let sources = sources(&[(
            "nested/guide.md",
            &["# Guide", "Keep this.", "See the policy."],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[{
                    "id":"policy",
                    "uri":"https://example.invalid/policy",
                    "referrers":[{
                        "parentId":null,
                        "source":{
                            "root":"instruction-set-source",
                            "path":"nested/guide.md",
                            "startLine":1,
                            "endLine":1
                        },
                        "scope":"Whole guide",
                        "declarations":[]
                    }],
                    "state":"Complete",
                    "outputs":["nested/guide.md"],
                    "error":null
                }]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        assert_eq!(skeleton.chapters[0].content_span.path, "nested/guide.md");
        assert_eq!(
            skeleton.chapters[0].known_reference_alternatives[0].origins,
            ["https://example.invalid/policy"]
        );
    }

    #[test]
    fn markdown_parser_preserves_guidance_and_ignores_fenced_headings() {
        let sources = sources(&[(
            "guide.md",
            &[
                "# Real",
                "```markdown",
                "# Not a chapter",
                "```",
                "<!-- retained comment --> trailing substantive guidance",
                "~~~",
                "# Also not a chapter",
                "~~~",
                "# Next",
                "Ordinary prose.",
            ],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        assert_eq!(skeleton.chapters.len(), 2);
        assert_eq!(
            skeleton
                .chapters
                .iter()
                .map(|chapter| (chapter.chapter_id.as_str(), chapter.content_span.start_line))
                .collect::<Vec<_>>(),
            [("guide-real", 1), ("guide-next", 9)]
        );
        assert!(skeleton.chapters[0].frontmatter_span.is_none());
    }

    #[test]
    fn markdown_parser_ignores_headings_in_indented_code() {
        let sources = sources(&[(
            "guide.md",
            &[
                "# Real",
                "    # Code example",
                "    still code",
                "",
                "# Next",
                "Ordinary prose.",
            ],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        assert_eq!(
            skeleton
                .chapters
                .iter()
                .map(|chapter| (chapter.chapter_id.as_str(), chapter.content_span.start_line))
                .collect::<Vec<_>>(),
            [("guide-real", 1), ("guide-next", 5)]
        );
    }

    #[test]
    fn delimiter_only_prose_is_not_frontmatter() {
        let lines = ["---", "Prose that is not YAML.", "---"].map(str::to_owned);
        let (frontmatter, preamble) = super::governing_spans("guide.md", &lines);
        assert!(frontmatter.is_none());
        assert!(preamble.is_none());
    }

    #[test]
    fn nested_yaml_frontmatter_and_block_scalars_are_recognized() {
        let lines = [
            "---",
            "applyTo:",
            "  include:",
            "    - \"**/*.rs\"",
            "metadata:",
            "  description: |",
            "    Keep this value",
            "    across lines.",
            "  owner: team",
            "---",
            "# Rule",
        ]
        .map(str::to_owned);
        let (frontmatter, _) = super::governing_spans("guide.md", &lines);
        assert_eq!(
            frontmatter.map(|span| (span.start_line, span.end_line)),
            Some((1, 10))
        );
        assert_eq!(super::extract_apply_to_globs(&lines), ["**/*.rs"]);
    }

    #[test]
    fn chapter_ids_are_unique_bounded_and_non_ascii_safe() {
        let long_heading = "A".repeat(200);
        let sources = sources(&[(
            "guide.md",
            &[
                "# Foo",
                "# Foo",
                "# Foo 2",
                "# Привет",
                &format!("# {long_heading}"),
            ],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        let ids = skeleton
            .chapters
            .iter()
            .map(|chapter| chapter.chapter_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &ids[..4],
            [
                "guide-foo",
                "guide-foo-2",
                "guide-foo-2-2",
                "guide-chapter-4"
            ]
        );
        assert!(ids[4].len() <= 80);
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    }

    #[test]
    fn apply_to_scope_uses_the_instruction_file_directory() {
        let sources = sources(&[(
            "nested/guide.md",
            &["---", "applyTo: \"**/*.rs\"", "---", "# Rule"],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        assert_eq!(
            skeleton.chapters[0]
                .necessary_path_scope_candidate
                .as_ref()
                .unwrap()
                .base,
            "nested"
        );
    }

    #[test]
    fn external_instruction_scope_matches_repository_paths() {
        let sources = sources(&[(
            "external/example/.github/instructions/rust.md",
            &["---", "applyTo: \"**/*.rs\"", "---", "# Rule"],
        )]);
        let expansion = Expansion::parse(
            &to_vec(&serde_json::json!({
                "schemaVersion":2,
                "state":"Complete",
                "references":[]
            }))
            .unwrap(),
            &sources,
            true,
        )
        .unwrap();
        let skeleton =
            build_skeleton("g-aabbccdd", Path::new("C:/state"), &sources, &expansion).unwrap();
        let scope = skeleton.chapters[0]
            .necessary_path_scope_candidate
            .as_ref()
            .unwrap();
        assert_eq!(scope.base, ".");

        let applicability = serde_json::json!({
            "schemaVersion": 2,
            "categories": [{"id": "rust", "title": "Rust"}],
            "chapters": [{
                "id": "rust-rule",
                "categoryId": "rust",
                "content": {
                    "root": "instruction-set-raw",
                    "path": "external/example/.github/instructions/rust.md",
                    "startLine": 4,
                    "endLine": 4
                },
                "sources": [{
                    "root": "instruction-set-source",
                    "path": "external/example/.github/instructions/rust.md",
                    "startLine": 4,
                    "endLine": 4
                }],
                "applicability": [{
                    "effectiveScope": "Rust files",
                    "declarations": [{
                        "root": "instruction-set-source",
                        "path": "external/example/.github/instructions/rust.md",
                        "startLine": 4,
                        "endLine": 4
                    }],
                    "origins": ["local"],
                    "uncertainties": [],
                    "pathScope": scope,
                    "necessaryPathScope": scope
                }]
            }]
        });
        assert!(focus_area_applies_to_paths(Some(&applicability), &["src/lib.rs"]).unwrap());
    }
}

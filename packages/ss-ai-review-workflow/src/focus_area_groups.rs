//! Validation and provenance for LLM-authored focus-area grouping.

use std::collections::{BTreeMap, BTreeSet};

use ohno::AppError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ss_ai_runtime::fail;

use crate::focus_area_index::FocusAreaIndex;

/// Current `focus-area-groups.json` schema.
pub const FOCUS_AREA_GROUPS_SCHEMA_VERSION: u32 = 1;

/// A complete path-scope selector for conservative applicability filtering.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The grouping schema fixes the path-scope fields"
)]
pub struct NecessaryPathScope {
    /// Repository-relative base of the included patterns.
    pub base: String,
    /// Supported repository-relative glob patterns.
    pub include: Vec<String>,
}

/// One section-scoped applicability refinement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(extend("dependentRequired" = {
    "necessaryPathScope": ["alternativeChain"]
}))]
#[expect(
    clippy::exhaustive_structs,
    reason = "The grouping schema fixes the override fields"
)]
pub struct SectionOverride {
    /// Indexed section to refine.
    pub section_id: String,
    /// Complete normative link chain selecting one inherited alternative.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternative_chain: Option<Vec<String>>,
    /// Optional path scope for the selected alternative.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub necessary_path_scope: Option<NecessaryPathScope>,
    /// Applicability ambiguities that prevent conservative exclusion.
    #[serde(default)]
    pub uncertainties: Vec<String>,
}

/// One LLM-authored focus area.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The grouping schema fixes the focus-area fields"
)]
pub struct FocusAreaGroup {
    /// Stable focus-area identifier used in the rendered filename.
    pub id: String,
    /// User-visible title.
    pub title: String,
    /// Indexed sections included in this area.
    pub section_ids: Vec<String>,
    /// Section-specific scope refinements.
    #[serde(default)]
    pub section_overrides: Vec<SectionOverride>,
}

/// The sole LLM output accepted by `PublishFocusAreas`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The grouping schema is one closed versioned record"
)]
pub struct FocusAreaGroups {
    /// Version of the grouping record.
    #[schemars(extend("const" = FOCUS_AREA_GROUPS_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// Candidate link IDs that carry normative requirements.
    pub normative_links: Vec<String>,
    /// Prose-only or missing normative dependencies.
    pub unresolved_normative_imports: Vec<String>,
    /// Complete focus-area grouping.
    pub focus_areas: Vec<FocusAreaGroup>,
    /// Direct or normatively reachable operational sections omitted from review.
    pub excluded_section_ids: Vec<String>,
}

impl FocusAreaGroups {
    /// Parses the strict grouping schema.
    ///
    /// # Errors
    ///
    /// Returns an error for an incompatible or malformed record.
    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let groups: Self = serde_json::from_slice(bytes)?;
        if groups.schema_version != FOCUS_AREA_GROUPS_SCHEMA_VERSION {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unsupported focus-area groups schema version",
            ));
        }
        Ok(groups)
    }

    /// Validates IDs, coverage, overrides, and path syntax against an index.
    ///
    /// # Errors
    ///
    /// Returns an error if grouping leaves reachable sections unaccounted for,
    /// duplicates assignments, or attempts a section-wide scope narrowing.
    pub fn validate(&self, index: &FocusAreaIndex) -> Result<(), AppError> {
        let links = index
            .links
            .iter()
            .map(|link| link.id.as_str())
            .collect::<BTreeSet<_>>();
        if self
            .normative_links
            .iter()
            .any(|link| !links.contains(link.as_str()))
        {
            return Err(invalid(
                "Normative link does not exist in the focus-area index",
            ));
        }
        if self.normative_links.iter().collect::<BTreeSet<_>>().len() != self.normative_links.len()
        {
            return Err(invalid("Normative links must not be duplicated"));
        }

        let reachable = normatively_reachable_sections(index, self)?;
        let mut assigned = BTreeMap::<&str, &str>::new();
        let mut area_ids = BTreeSet::new();
        for area in &self.focus_areas {
            validate_id(&area.id, "focus-area")?;
            if area.title.trim().is_empty() || !area_ids.insert(area.id.as_str()) {
                return Err(invalid(
                    "Focus-area IDs and titles must be nonempty and unique",
                ));
            }
            for section_id in &area.section_ids {
                if !reachable.contains(section_id.as_str()) {
                    return Err(invalid("Focus area contains an unreachable section"));
                }
                if assigned
                    .insert(section_id.as_str(), area.id.as_str())
                    .is_some()
                {
                    return Err(invalid("Section belongs to more than one focus area"));
                }
            }
            let mut overrides = BTreeSet::new();
            for section_override in &area.section_overrides {
                if !area
                    .section_ids
                    .iter()
                    .any(|section| section == &section_override.section_id)
                {
                    return Err(invalid(
                        "Section override does not belong to its focus area",
                    ));
                }
                if section_override.alternative_chain.is_none()
                    && section_override.necessary_path_scope.is_some()
                {
                    return Err(invalid(
                        "Section-wide override cannot narrow inherited applicability alternatives",
                    ));
                }
                if section_override
                    .alternative_chain
                    .as_ref()
                    .is_some_and(|chain| {
                        chain
                            .iter()
                            .any(|link| !self.normative_links.contains(link))
                            || !applicability_chains(index, self, &section_override.section_id)
                                .contains(chain)
                    })
                {
                    return Err(invalid(
                        "Section override selects an invalid alternative chain",
                    ));
                }
                if let Some(scope) = &section_override.necessary_path_scope {
                    validate_scope(scope)?;
                }
                let selector = (
                    section_override.section_id.clone(),
                    section_override.alternative_chain.clone(),
                );
                if !overrides.insert(selector) {
                    return Err(invalid("Duplicate section override selector"));
                }
            }
        }
        for section_id in &self.excluded_section_ids {
            if !reachable.contains(section_id.as_str())
                || assigned.insert(section_id.as_str(), "excluded").is_some()
            {
                return Err(invalid(
                    "Excluded section is unreachable or already belongs to a focus area",
                ));
            }
        }
        if reachable
            .iter()
            .any(|section| !assigned.contains_key(section.as_str()))
        {
            return Err(invalid(
                "Focus-area grouping does not account for every reachable section",
            ));
        }
        Ok(())
    }

    /// Reports whether deterministic publication has complete reference evidence.
    #[must_use]
    pub fn expansion_complete(&self, index: &FocusAreaIndex) -> bool {
        !index.truncated
            && self.unresolved_normative_imports.is_empty()
            && self.normative_links.iter().all(|id| {
                index.link(id).is_some_and(|link| {
                    matches!(
                        link.retrieval_status,
                        crate::focus_area_index::RetrievalStatus::Complete
                    ) && link.target_document_id.is_some()
                })
            })
    }
}

/// Returns direct and normatively imported reachable sections.
///
/// # Errors
///
/// Returns an error if a normative chain contains an unresolved target.
pub fn normatively_reachable_sections(
    index: &FocusAreaIndex,
    groups: &FocusAreaGroups,
) -> Result<BTreeSet<String>, AppError> {
    let mut reachable = BTreeSet::new();
    let mut pending = index
        .sections
        .iter()
        .filter(|section| {
            index
                .document(&section.document_id)
                .is_some_and(|document| document.direct)
        })
        .map(|section| section.id.clone())
        .collect::<Vec<_>>();
    let normative_links = groups.normative_links.iter().collect::<BTreeSet<_>>();
    while let Some(section_id) = pending.pop() {
        if !reachable.insert(section_id.clone()) {
            continue;
        }
        for link in index.links.iter().filter(|link| {
            link.from_section_id == section_id
                && normative_links.contains(&link.id)
                && matches!(
                    link.retrieval_status,
                    crate::focus_area_index::RetrievalStatus::Complete
                )
        }) {
            pending.extend(link.target_section_ids.iter().cloned());
        }
    }
    Ok(reachable)
}

/// Computes complete normative inheritance chains for one section.
///
/// Direct sections receive the empty chain. Imported sections retain every
/// independent normative chain rather than collapsing equivalent categories.
#[must_use]
pub fn applicability_chains(
    index: &FocusAreaIndex,
    groups: &FocusAreaGroups,
    section_id: &str,
) -> Vec<Vec<String>> {
    let is_direct = index
        .section(section_id)
        .and_then(|section| index.document(&section.document_id))
        .is_some_and(|document| document.direct);
    let normative_links = groups.normative_links.iter().collect::<BTreeSet<_>>();
    let mut complete = is_direct.then(Vec::new).into_iter().collect::<Vec<_>>();
    let mut pending = index
        .sections
        .iter()
        .filter(|section| {
            index
                .document(&section.document_id)
                .is_some_and(|document| document.direct)
        })
        .map(|section| (section.id.clone(), Vec::new(), BTreeSet::new()))
        .collect::<Vec<_>>();
    while let Some((current, chain, visited_sections)) = pending.pop() {
        let mut visited_sections = visited_sections;
        if !visited_sections.insert(current.clone()) {
            continue;
        }
        for link in index.links.iter().filter(|link| {
            link.from_section_id == current
                && normative_links.contains(&link.id)
                && matches!(
                    link.retrieval_status,
                    crate::focus_area_index::RetrievalStatus::Complete
                )
        }) {
            let mut next_chain = chain.clone();
            next_chain.push(link.id.clone());
            for target in &link.target_section_ids {
                if visited_sections.contains(target) {
                    continue;
                }
                if target == section_id {
                    complete.push(next_chain.clone());
                } else {
                    pending.push((target.clone(), next_chain.clone(), visited_sections.clone()));
                }
            }
        }
    }
    complete.sort();
    complete.dedup();
    complete
}

/// Validates one path scope's supported syntax.
fn validate_scope(scope: &NecessaryPathScope) -> Result<(), AppError> {
    if scope.base.is_empty() || scope.include.is_empty() {
        return Err(invalid("Path scope must contain a base and alternatives"));
    }
    if scope.base != "." {
        let valid = scope.base.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.contains('*')
                && !part.contains('?')
        });
        if !valid {
            return Err(invalid("Path scope base is not a safe relative path"));
        }
    }
    if scope.include.iter().any(|pattern| {
        pattern.is_empty()
            || pattern.split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || (part.contains("**") && part != "**")
            })
    }) {
        return Err(invalid("Path scope contains an unsupported glob"));
    }
    Ok(())
}

/// Validates an identifier used in immutable files and receipts.
fn validate_id(id: &str, kind: &str) -> Result<(), AppError> {
    if id.is_empty()
        || !id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
    {
        return Err(invalid(&format!("Invalid {kind} identifier")));
    }
    Ok(())
}

/// Creates a classified grouping validation error.
fn invalid(message: &str) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.to_owned())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "The test mutates one fixed two-element fixture"
    )]
    use super::{
        FocusAreaGroups, NecessaryPathScope, applicability_chains, normatively_reachable_sections,
    };
    use crate::focus_area_index::{
        ByteSpan, FocusAreaIndex, IndexedDocument, IndexedLink, IndexedSection, LineSpan,
        RetrievalStatus,
    };
    use crate::instruction_sources::InstructionSourceMode;

    fn index() -> FocusAreaIndex {
        FocusAreaIndex {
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
                section_ids: vec!["s1".into()],
            }],
            sections: vec![IndexedSection {
                id: "s1".into(),
                document_id: "d1".into(),
                level: 1,
                title: "Rule".into(),
                fragment: "rule".into(),
                bytes: ByteSpan { start: 0, end: 6 },
                lines: LineSpan { start: 1, end: 1 },
                parent_section_id: None,
                apply_to: Vec::new(),
                link_ids: Vec::new(),
                reachable: true,
            }],
            links: Vec::new(),
        }
    }

    #[test]
    fn section_wide_scope_narrowing_is_rejected_but_alternative_override_is_allowed() {
        let mut groups = FocusAreaGroups {
            schema_version: 1,
            normative_links: Vec::new(),
            unresolved_normative_imports: Vec::new(),
            focus_areas: vec![super::FocusAreaGroup {
                id: "rules".into(),
                title: "Rules".into(),
                section_ids: vec!["s1".into()],
                section_overrides: vec![super::SectionOverride {
                    section_id: "s1".into(),
                    alternative_chain: None,
                    necessary_path_scope: Some(NecessaryPathScope {
                        base: ".".into(),
                        include: vec!["**/*.rs".into()],
                    }),
                    uncertainties: Vec::new(),
                }],
            }],
            excluded_section_ids: Vec::new(),
        };
        assert!(groups.validate(&index()).is_err());
        groups.focus_areas[0].section_overrides[0].alternative_chain = Some(Vec::new());
        groups.validate(&index()).unwrap();
    }

    #[test]
    fn one_imported_section_retains_every_parent_scope_chain() {
        let mut index = index();
        let mut second = index.sections[0].clone();
        second.id = "s2".to_owned();
        second.title = "Second".to_owned();
        second.fragment = "second".to_owned();
        index.documents[0].section_ids.push("s2".to_owned());
        index.sections.push(second);
        index.documents.push(IndexedDocument {
            id: "d2".into(),
            snapshot_path: "external/child.md".into(),
            origin_root: "external".into(),
            origin_path: "child.md".into(),
            sha256: "b".repeat(64),
            direct: false,
            frontmatter: None,
            preamble: ByteSpan { start: 0, end: 0 },
            apply_to: Vec::new(),
            section_ids: vec!["s3".into()],
        });
        index.sections.push(IndexedSection {
            id: "s3".into(),
            document_id: "d2".into(),
            level: 1,
            title: "Child".into(),
            fragment: "child".into(),
            bytes: ByteSpan { start: 0, end: 1 },
            lines: LineSpan { start: 1, end: 1 },
            parent_section_id: None,
            apply_to: Vec::new(),
            link_ids: Vec::new(),
            reachable: false,
        });
        index.links = ["s1", "s2"]
            .into_iter()
            .enumerate()
            .map(|(offset, from)| IndexedLink {
                id: format!("l{}", offset.saturating_add(1)),
                from_section_id: from.into(),
                link_byte_span: ByteSpan { start: 0, end: 1 },
                target: "child.md".into(),
                target_document_id: Some("d2".into()),
                target_section_ids: vec!["s3".into()],
                retrieval_status: RetrievalStatus::Complete,
            })
            .collect();
        let groups = FocusAreaGroups {
            schema_version: 1,
            normative_links: vec!["l1".into(), "l2".into()],
            unresolved_normative_imports: Vec::new(),
            focus_areas: Vec::new(),
            excluded_section_ids: Vec::new(),
        };
        assert_eq!(
            applicability_chains(&index, &groups, "s3"),
            vec![vec!["l1"], vec!["l2"]]
        );
    }

    #[test]
    fn direct_target_keeps_direct_and_normative_contexts() {
        let mut index = index();
        let mut second = index.sections[0].clone();
        second.id = "s2".into();
        second.document_id = "d2".into();
        second.fragment = "second".into();
        index.documents.push(IndexedDocument {
            id: "d2".into(),
            snapshot_path: "external/second.md".into(),
            origin_root: "external".into(),
            origin_path: "second.md".into(),
            sha256: "b".repeat(64),
            direct: true,
            frontmatter: None,
            preamble: ByteSpan { start: 0, end: 0 },
            apply_to: Vec::new(),
            section_ids: vec!["s2".into()],
        });
        index.sections.push(second);
        index.links.push(IndexedLink {
            id: "l1".into(),
            from_section_id: "s1".into(),
            link_byte_span: ByteSpan { start: 0, end: 1 },
            target: "second.md".into(),
            target_document_id: Some("d2".into()),
            target_section_ids: vec!["s2".into()],
            retrieval_status: RetrievalStatus::Complete,
        });
        let groups = FocusAreaGroups {
            schema_version: 1,
            normative_links: vec!["l1".into()],
            unresolved_normative_imports: Vec::new(),
            focus_areas: Vec::new(),
            excluded_section_ids: Vec::new(),
        };
        assert_eq!(
            applicability_chains(&index, &groups, "s2"),
            vec![Vec::<String>::new(), vec!["l1".into()]]
        );
    }

    #[test]
    fn only_normative_failures_block_expansion_completeness() {
        let mut index = index();
        index.links.push(IndexedLink {
            id: "l1".into(),
            from_section_id: "s1".into(),
            link_byte_span: ByteSpan { start: 0, end: 1 },
            target: "https://example.invalid/policy".into(),
            target_document_id: None,
            target_section_ids: Vec::new(),
            retrieval_status: RetrievalStatus::Failed("disabled".into()),
        });
        let mut groups = FocusAreaGroups {
            schema_version: 1,
            normative_links: Vec::new(),
            unresolved_normative_imports: Vec::new(),
            focus_areas: Vec::new(),
            excluded_section_ids: Vec::new(),
        };
        assert!(groups.expansion_complete(&index));
        groups.normative_links.push("l1".into());
        assert!(!groups.expansion_complete(&index));
        groups.normative_links.clear();
        index.truncated = true;
        assert!(!groups.expansion_complete(&index));
    }

    #[test]
    fn normative_cycles_terminate_and_unreachable_sibling_links_do_not_expand() {
        let mut index = index();
        let mut imported = index.sections[0].clone();
        imported.id = "s2".into();
        imported.document_id = "d2".into();
        imported.fragment = "imported".into();
        imported.reachable = false;
        let mut sibling = imported.clone();
        sibling.id = "s3".into();
        sibling.fragment = "sibling".into();
        let mut deep = imported.clone();
        deep.id = "s4".into();
        deep.document_id = "d3".into();
        deep.fragment = "deep".into();
        index.documents.extend([
            IndexedDocument {
                id: "d2".into(),
                snapshot_path: "refs/child.md".into(),
                origin_root: "remote".into(),
                origin_path: "child.md".into(),
                sha256: "b".repeat(64),
                direct: false,
                frontmatter: None,
                preamble: ByteSpan { start: 0, end: 0 },
                apply_to: Vec::new(),
                section_ids: vec!["s2".into(), "s3".into()],
            },
            IndexedDocument {
                id: "d3".into(),
                snapshot_path: "refs/deep.md".into(),
                origin_root: "remote".into(),
                origin_path: "deep.md".into(),
                sha256: "c".repeat(64),
                direct: false,
                frontmatter: None,
                preamble: ByteSpan { start: 0, end: 0 },
                apply_to: Vec::new(),
                section_ids: vec!["s4".into()],
            },
        ]);
        index.sections.extend([imported, sibling, deep]);
        index.links = vec![
            IndexedLink {
                id: "l1".into(),
                from_section_id: "s1".into(),
                link_byte_span: ByteSpan { start: 0, end: 1 },
                target: "child".into(),
                target_document_id: Some("d2".into()),
                target_section_ids: vec!["s2".into()],
                retrieval_status: RetrievalStatus::Complete,
            },
            IndexedLink {
                id: "l2".into(),
                from_section_id: "s2".into(),
                link_byte_span: ByteSpan { start: 0, end: 1 },
                target: "self".into(),
                target_document_id: Some("d1".into()),
                target_section_ids: vec!["s1".into()],
                retrieval_status: RetrievalStatus::Complete,
            },
            IndexedLink {
                id: "l3".into(),
                from_section_id: "s3".into(),
                link_byte_span: ByteSpan { start: 0, end: 1 },
                target: "deep".into(),
                target_document_id: Some("d3".into()),
                target_section_ids: vec!["s4".into()],
                retrieval_status: RetrievalStatus::Complete,
            },
        ];
        let groups = FocusAreaGroups {
            schema_version: 1,
            normative_links: vec!["l1".into(), "l2".into(), "l3".into()],
            unresolved_normative_imports: Vec::new(),
            focus_areas: Vec::new(),
            excluded_section_ids: Vec::new(),
        };
        let reachable = normatively_reachable_sections(&index, &groups).unwrap();
        assert!(reachable.contains("s1"));
        assert!(reachable.contains("s2"));
        assert!(!reachable.contains("s3"));
        assert!(!reachable.contains("s4"));
        assert_eq!(
            applicability_chains(&index, &groups, "s2"),
            vec![vec!["l1"]]
        );
    }
}

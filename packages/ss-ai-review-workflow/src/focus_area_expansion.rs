//! Reference-expansion records and inherited applicability chains.

use std::any::type_name;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::{self, Debug};
use std::num::NonZeroU64;
use std::path::Path;

use ohno::AppError;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::powershell_json;
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes};

use crate::focus_area_source::{SourceSnapshot, Span, decode_text, same_source_path, source_path};
use crate::focus_area_verify::reset_if_compatible;
use crate::workflow_plan::parse_json;

/// Identifies the manifest format that accepts whole-file and line-range outputs.
///
/// Readers require the matching schema version
/// (Ref: `packages/ss-ai/docs/design.md#version-compatibility`).
const SCHEMA_VERSION: u32 = 2;

/// The full versioned expansion manifest.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Expansion {
    schema_version: u32,
    state: ExpansionState,
    references: Vec<Reference>,
}

/// Isolates the expansion manifest version for checks that precede publication.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpansionSchema {
    /// Schema version that selects the accepted expansion interpretation.
    schema_version: u32,
}

impl Debug for Expansion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("state", &self.state)
            .field("reference_count", &self.references.len())
            .finish_non_exhaustive()
    }
}

impl Expansion {
    /// Reports whether a canonical reference URI belongs to the expansion graph.
    #[must_use]
    pub(crate) fn contains_reference_uri(&self, origin: &str) -> bool {
        self.references
            .iter()
            .any(|reference| same_reference_uri(origin, &reference.uri))
    }

    /// Reports whether finalization completed without failed references.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.state == ExpansionState::Complete
    }

    /// Returns every currently registered chain for one reference.
    ///
    /// # Errors
    ///
    /// Returns an error if the reference is absent or its chain is cyclic.
    pub fn reference_contexts(&self, id: &str) -> Result<Vec<Value>, AppError> {
        self.contexts(id)
    }

    /// Returns reference chains for all claims on a raw output path.
    ///
    /// This path-wide lookup includes section-specific claims on `path` and is not
    /// suitable for deciding whether an individual chapter or line range applies.
    /// Assembly uses span-aware lookup (`output_chains_for_span`) for chapter
    /// applicability.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid path or an inconsistent reference chain.
    pub fn output_contexts(&self, path: &str) -> Result<Option<Vec<Value>>, AppError> {
        self.output_chains(path)?
            .map(Self::chains_to_values)
            .transpose()
    }

    /// Reports whether any reference claims a whole-file or line-range output at `path`.
    ///
    /// Assembly uses this path-only existence check after `output_chains_for_span`
    /// returns no chains to detect any claim elsewhere in a directly loaded file
    /// and preserve the direct applicability alternative without enumerating
    /// inherited chains.
    pub(crate) fn has_output_for_path(&self, path: &str) -> Result<bool, AppError> {
        let path = source_path(path)?;
        for reference in &self.references {
            for output in &reference.outputs {
                if output.matches_path(&path)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Resolves claimed output paths without losing the structure of each edge.
    pub(crate) fn output_chains(
        &self,
        path: &str,
    ) -> Result<Option<Vec<Vec<ReferenceContextLink>>>, AppError> {
        let path = source_path(path)?;
        let mut chains = Vec::new();
        for reference in &self.references {
            let mut matches = false;
            for output in &reference.outputs {
                if output.matches_path(&path)? {
                    matches = true;
                    break;
                }
            }
            if matches {
                chains.extend(self.chains(&reference.id, &mut Vec::new())?);
            }
        }
        Ok((!chains.is_empty()).then_some(chains))
    }

    /// Resolves all reference chains whose claimed output ranges contain `span`.
    ///
    /// Each matching reference contributes its chains once so a chapter covered by
    /// both a whole-file reference and a section-scoped reference requires distinct
    /// alternatives for every applicable chain, while chapters outside all claimed
    /// spans require none. The validator rejects partial overlaps so the map author
    /// splits chapters at output boundaries rather than applying a fragment's scope
    /// to unrelated lines.
    pub(crate) fn output_chains_for_span(
        &self,
        span: &Span,
    ) -> Result<Vec<Vec<ReferenceContextLink>>, AppError> {
        let path = source_path(&span.path)?;
        let mut chains = Vec::new();
        for reference in &self.references {
            let mut matches = false;
            for output in &reference.outputs {
                if output.contains_span(&path, span.start_line, span.end_line)? {
                    matches = true;
                    break;
                }
                if output.overlaps_span(&path, span.start_line, span.end_line)? {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Chapter span partially overlaps output of reference '{}'",
                            reference.id
                        ),
                    ));
                }
            }
            if matches {
                chains.extend(self.chains(&reference.id, &mut Vec::new())?);
            }
        }
        Ok(chains)
    }

    /// Returns one-based boundaries at which claimed reference outputs begin or end.
    pub(crate) fn output_boundaries_for_path(
        &self,
        path: &str,
        sources: &SourceSnapshot,
    ) -> Result<Vec<u64>, AppError> {
        let path = source_path(path)?;
        let mut boundaries = BTreeSet::new();
        for reference in &self.references {
            for output in &reference.outputs {
                let (output_path, start, end) = output.resolve_range(sources)?;
                if output_path == path {
                    boundaries.insert(start);
                    boundaries.insert(end.saturating_add(1));
                }
            }
        }
        boundaries.remove(&1);
        Ok(boundaries.into_iter().collect())
    }

    /// Serializes covering chains for read-only chapter verification records.
    pub(crate) fn covering_chain_values(&self, span: &Span) -> Result<Vec<Value>, AppError> {
        Self::chains_to_values(self.output_chains_for_span(span)?)
    }

    /// Parses and validates a stored manifest against a captured source generation.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed records, broken references, or invalid spans.
    pub fn parse(
        bytes: &[u8],
        sources: &SourceSnapshot,
        require_final: bool,
    ) -> Result<Self, AppError> {
        let document = decode_text(bytes)?;
        let document = parse_json(document.as_bytes())?;
        let document: Self = serde_json::from_value(document).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid expansion manifest",
                error,
            )
        })?;
        document.validate(sources, require_final)?;
        Ok(document)
    }

    /// Validates source references, output ownership, cycles, and finality.
    ///
    /// Scope interpretation and discovering references remain agent judgments.
    ///
    /// # Errors
    ///
    /// Returns an error when the document cannot safely represent its sources.
    pub fn validate(&self, sources: &SourceSnapshot, require_final: bool) -> Result<(), AppError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid expansion schema version",
            ));
        }
        let mut ids = HashSet::new();
        let mut references = HashMap::new();
        for reference in &self.references {
            if references
                .insert(reference.id.as_str(), reference)
                .is_some()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid or duplicate reference",
                ));
            }
        }
        let mut uris = HashSet::new();
        let mut pending = false;
        let mut failed = false;
        for reference in &self.references {
            if !valid_id(&reference.id)
                || reference.uri.trim().is_empty()
                || !ids.insert(&reference.id)
                || !uris.insert(normalize_reference_uri(&reference.uri))
                || reference.referrers.is_empty()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid or duplicate reference",
                ));
            }
            match reference.state {
                ReferenceState::Pending
                    if reference.outputs.is_empty() && reference.error.is_none() =>
                {
                    pending = true;
                }
                ReferenceState::Complete
                    if !reference.outputs.is_empty() && reference.error.is_none() => {}
                ReferenceState::Failed
                    if reference.outputs.is_empty()
                        && reference
                            .error
                            .as_ref()
                            .is_some_and(|error| !error.trim().is_empty()) =>
                {
                    failed = true;
                }
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Reference outcome disagrees with its state",
                    ));
                }
            }
            let mut reference_ranges: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
            for output in &reference.outputs {
                let (path, start, end) = output.resolve_range(sources)?;
                let ranges = reference_ranges.entry(path).or_default();
                if ranges.iter().any(|&(existing_start, existing_end)| {
                    start <= existing_end && existing_start <= end
                }) {
                    return Err(caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Reference outputs overlap",
                        OverlappingReferenceOutputs::new(),
                    )
                    .into());
                }
                ranges.push((start, end));
            }
            for referrer in &reference.referrers {
                if referrer.scope.trim().is_empty() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Referrer scope is blank",
                    ));
                }
                let source_lines = sources.span(&referrer.source)?;
                for declaration in &referrer.declarations {
                    sources.span(declaration)?;
                }
                let referrer_path = source_path(&referrer.source.path)?;
                if let Some(counterpart) = &referrer.counterpart {
                    let expected_root = if referrer.parent_id.is_some() {
                        "instruction-set-source"
                    } else {
                        "instruction-set-raw"
                    };
                    if counterpart.root != expected_root
                        || sources.span(counterpart)? != source_lines
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Referrer counterpart must match the opposite root and verbatim lines",
                        ));
                    }
                }
                if let Some(parent_id) = &referrer.parent_id {
                    if !valid_id(parent_id) || referrer.source.root != "instruction-set-raw" {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Invalid nested referrer",
                        ));
                    }
                    let parent = references.get(parent_id.as_str()).ok_or_else(|| {
                        fail(ss_ai_runtime::ErrorKind::InvalidInput, "Unknown reference")
                    })?;
                    if parent.state != ReferenceState::Complete
                        || !parent.outputs.iter().any(|output| {
                            output
                                .contains_span(
                                    &referrer_path,
                                    referrer.source.start_line,
                                    referrer.source.end_line,
                                )
                                .unwrap_or(false)
                        })
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Nested referrer must name a completed parent output",
                        ));
                    }
                } else if referrer.source.root != "instruction-set-source" {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Direct referrer must name a materialized source",
                    ));
                }
            }
        }
        self.validate_cycles(&references)?;
        let expected = if failed {
            ExpansionState::Degraded
        } else {
            ExpansionState::Complete
        };
        if self.state != ExpansionState::Unknown && (pending || self.state != expected) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion state disagrees with reference outcomes",
            ));
        }
        if require_final && (pending || self.state == ExpansionState::Unknown) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion must be finalized",
            ));
        }
        if self.state != ExpansionState::Unknown {
            self.validate_covering_parents(sources, &references)?;
        }
        Ok(())
    }

    /// Requires a matching referrer for each covering parent.
    ///
    /// Covers nested links in `instruction-set-raw`, direct links in unchanged
    /// `instruction-set-source` files whose lines correspond 1:1 to
    /// `instruction-set-raw`, and edited direct files via verified `counterpart`
    /// spans. Matching uses normalized path, line endpoints, local `scope`, and
    /// normalized declaration evidence because distinct local contexts can share
    /// the same link coordinates. Skips self and descendant candidates to avoid
    /// demanding cycles, and rejects partial overlaps with completed outputs.
    fn validate_covering_parents<'a>(
        &'a self,
        sources: &SourceSnapshot,
        references: &HashMap<&'a str, &'a Reference>,
    ) -> Result<(), AppError> {
        let mut ancestry_visited = HashSet::new();
        let mut ancestry_stack = Vec::new();
        for reference in &self.references {
            for referrer in &reference.referrers {
                let referrer_path = source_path(&referrer.source.path)?;
                let unchanged_direct = sources.direct_source_matches_raw(&referrer_path)?;
                let has_direct = unchanged_direct || sources.has_direct_source(&referrer_path)?;
                if referrer.parent_id.is_some() && (has_direct || referrer.counterpart.is_some()) {
                    let (direct_path, direct_start, direct_end) = if let Some(counterpart) =
                        &referrer.counterpart
                    {
                        (
                            source_path(&counterpart.path)?,
                            counterpart.start_line,
                            counterpart.end_line,
                        )
                    } else if unchanged_direct {
                        (
                            referrer_path.clone(),
                            referrer.source.start_line,
                            referrer.source.end_line,
                        )
                    } else {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Nested referrer in edited direct file must declare its counterpart span in instruction-set-source",
                        ));
                    };
                    if !reference.referrers.iter().any(|other| {
                        other.parent_id.is_none()
                            && other.source.root == "instruction-set-source"
                            && same_referrer_context(
                                other,
                                referrer,
                                &direct_path,
                                direct_start,
                                direct_end,
                                sources,
                            )
                    }) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Nested referrer in instruction-set-raw is missing its matching direct referrer in instruction-set-source",
                        ));
                    }
                }
                let (raw_path, raw_start, raw_end) = if referrer.parent_id.is_some()
                    || unchanged_direct
                {
                    (
                        referrer_path.clone(),
                        referrer.source.start_line,
                        referrer.source.end_line,
                    )
                } else if let Some(counterpart) = &referrer.counterpart {
                    (
                        source_path(&counterpart.path)?,
                        counterpart.start_line,
                        counterpart.end_line,
                    )
                } else if has_direct {
                    // For an edited direct file without an explicit counterpart,
                    // search the raw file for every verbatim occurrence of the
                    // link lines and reject if any occurrence overlaps (contains
                    // or partially overlaps) a completed output.
                    let direct_lines = sources.span(&referrer.source)?;
                    if let Ok(raw_lines) = sources.raw_output(&referrer_path) {
                        let match_ranges: Vec<(u64, u64)> = raw_lines
                            .windows(direct_lines.len())
                            .enumerate()
                            .filter(|(_, window)| *window == direct_lines)
                            .filter_map(|(index, _)| {
                                let start = u64::try_from(index).ok()?.checked_add(1)?;
                                let len = u64::try_from(direct_lines.len()).ok()?;
                                let end = start.checked_add(len)?.checked_sub(1)?;
                                Some((start, end))
                            })
                            .collect();
                        for candidate in &self.references {
                            if candidate.state != ReferenceState::Complete
                                || candidate.id == reference.id
                            {
                                continue;
                            }
                            let mut overlaps_candidate = false;
                            'outputs: for output in &candidate.outputs {
                                for &(start, end) in &match_ranges {
                                    if output.overlaps_span(&referrer_path, start, end)? {
                                        overlaps_candidate = true;
                                        break 'outputs;
                                    }
                                }
                            }
                            if overlaps_candidate
                                && !is_self_or_descendant(
                                    &reference.id,
                                    &candidate.id,
                                    references,
                                    &mut ancestry_visited,
                                    &mut ancestry_stack,
                                )
                            {
                                return Err(fail(
                                    ss_ai_runtime::ErrorKind::InvalidInput,
                                    "Direct referrer in edited file overlaps a covering reference output and requires a counterpart span",
                                ));
                            }
                        }
                    }
                    continue;
                } else {
                    continue;
                };
                for candidate in &self.references {
                    if candidate.state != ReferenceState::Complete || candidate.id == reference.id {
                        continue;
                    }
                    // Check output overlap before traversing ancestry so unrelated
                    // files avoid walking the parent graph.
                    let mut covers = false;
                    let mut partial = false;
                    for output in &candidate.outputs {
                        if output.contains_span(&raw_path, raw_start, raw_end)? {
                            covers = true;
                            break;
                        }
                        if output.overlaps_span(&raw_path, raw_start, raw_end)? {
                            partial = true;
                        }
                    }
                    if (!covers && !partial)
                        || is_self_or_descendant(
                            &reference.id,
                            &candidate.id,
                            references,
                            &mut ancestry_visited,
                            &mut ancestry_stack,
                        )
                    {
                        continue;
                    }
                    if partial && !covers {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Referrer span partially overlaps a completed reference output",
                        ));
                    }
                    if !reference.referrers.iter().any(|other| {
                        other.parent_id.as_deref() == Some(candidate.id.as_str())
                            && other.source.root == "instruction-set-raw"
                            && same_referrer_context(
                                other, referrer, &raw_path, raw_start, raw_end, sources,
                            )
                    }) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Missing a matching nested referrer for a covering parent reference",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Checks the graph once without constructing the potentially many paths.
    fn validate_cycles<'a>(
        &'a self,
        references: &HashMap<&'a str, &'a Reference>,
    ) -> Result<(), AppError> {
        let mut checked = HashSet::new();
        let mut active = HashSet::new();
        for root in &self.references {
            if checked.contains(root.id.as_str()) {
                continue;
            }
            active.insert(root.id.as_str());
            let mut stack = vec![(root, root.referrers.iter())];
            while let Some((reference, referrers)) = stack.last_mut() {
                if let Some(referrer) = referrers.next() {
                    if let Some(parent_id) = referrer.parent_id.as_deref() {
                        if active.contains(parent_id) {
                            return Err(fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Reference cycle detected",
                            ));
                        }
                        if !checked.contains(parent_id) {
                            let parent = references.get(parent_id).ok_or_else(|| {
                                fail(ss_ai_runtime::ErrorKind::InvalidInput, "Unknown reference")
                            })?;
                            active.insert(parent_id);
                            stack.push((parent, parent.referrers.iter()));
                        }
                    }
                } else {
                    active.remove(reference.id.as_str());
                    checked.insert(reference.id.as_str());
                    stack.pop();
                }
            }
        }
        Ok(())
    }

    /// Resolves every distinct referring chain, including late parent additions.
    fn contexts(&self, id: &str) -> Result<Vec<Value>, AppError> {
        Self::chains_to_values(self.chains(id, &mut Vec::new())?)
    }

    /// Preserves the established JSON chain representation for command callers.
    fn chains_to_values(chains: Vec<Vec<ReferenceContextLink>>) -> Result<Vec<Value>, AppError> {
        chains
            .into_iter()
            .map(|chain| {
                let chain = serde_json::to_value(chain).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Cannot serialize reference chain",
                        error,
                    )
                })?;
                Ok(json!({"chain": chain}))
            })
            .collect()
    }

    /// Follows each referrer independently and rejects path-local cycles.
    fn chains(
        &self,
        id: &str,
        ancestors: &mut Vec<String>,
    ) -> Result<Vec<Vec<ReferenceContextLink>>, AppError> {
        if ancestors.iter().any(|ancestor| ancestor == id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Reference cycle detected",
            ));
        }
        ancestors.push(id.to_owned());
        let reference = self.reference(id)?;
        let mut chains = Vec::new();
        for referrer in &reference.referrers {
            let local = ReferenceContextLink {
                reference_id: reference.id.clone(),
                uri: reference.uri.clone(),
                source: referrer.source.clone(),
                scope: referrer.scope.clone(),
                declarations: referrer.declarations.clone(),
            };
            if let Some(parent) = &referrer.parent_id {
                for mut chain in self.chains(parent, ancestors)? {
                    chain.push(local.clone());
                    chains.push(chain);
                }
            } else {
                chains.push(vec![local]);
            }
        }
        ancestors.pop();
        Ok(chains)
    }

    /// Resolves a unique reference by its case-sensitive identifier.
    fn reference(&self, id: &str) -> Result<&Reference, AppError> {
        let mut matches = self
            .references
            .iter()
            .filter(|reference| reference.id == id);
        let reference = matches
            .next()
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Unknown reference"))?;
        if matches.next().is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Repeated reference identifier",
            ));
        }
        Ok(reference)
    }

    /// Applies an operation to a private copy before any publication occurs.
    fn apply(&mut self, operation: &Operation, sources: &SourceSnapshot) -> Result<(), AppError> {
        if !matches!(operation, Operation::Read(_) | Operation::Finalize)
            && self.state != ExpansionState::Unknown
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Finalized expansion inputs are immutable",
            ));
        }
        match operation {
            Operation::Register(input) => {
                if !valid_id(&input.id) || input.uri.trim().is_empty() || input.referrers.is_empty()
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid reference registration",
                    ));
                }
                if let Some(reference) = self
                    .references
                    .iter_mut()
                    .find(|reference| reference.id == input.id)
                {
                    if !same_reference_uri(&reference.uri, &input.uri) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Reference ID cannot change URI",
                        ));
                    }
                    for referrer in &input.referrers {
                        if let Some(existing) = reference.referrers.iter_mut().find(|existing| {
                            existing.parent_id == referrer.parent_id
                                && existing.source == referrer.source
                                && existing.scope == referrer.scope
                                && existing.declarations == referrer.declarations
                        }) {
                            match (&existing.counterpart, &referrer.counterpart) {
                                (None, Some(counterpart)) => {
                                    existing.counterpart = Some(counterpart.clone());
                                }
                                (Some(current), Some(incoming)) if current != incoming => {
                                    return Err(fail(
                                        ss_ai_runtime::ErrorKind::InvalidInput,
                                        "Conflicting counterpart span for existing referrer",
                                    ));
                                }
                                _ => {}
                            }
                        } else {
                            reference.referrers.push(referrer.clone());
                        }
                    }
                } else {
                    self.references.push(Reference {
                        id: input.id.clone(),
                        uri: input.uri.clone(),
                        referrers: input.referrers.clone(),
                        state: ReferenceState::Pending,
                        outputs: Vec::new(),
                        error: None,
                    });
                }
            }
            Operation::Complete(result) | Operation::Fail(result) => {
                let reference = self
                    .references
                    .iter_mut()
                    .find(|reference| reference.id == result.reference_id)
                    .ok_or_else(|| {
                        fail(ss_ai_runtime::ErrorKind::InvalidInput, "Unknown reference")
                    })?;
                if matches!(operation, Operation::Complete(_)) {
                    if result.error.is_some() {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Successful result cannot carry an error",
                        ));
                    }
                    reference.state = ReferenceState::Complete;
                    reference.outputs.clone_from(&result.outputs);
                    reference.error = None;
                } else {
                    if !result.outputs.is_empty() {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Failed result cannot claim outputs",
                        ));
                    }
                    reference.state = ReferenceState::Failed;
                    reference.outputs.clear();
                    reference.error.clone_from(&result.error);
                }
            }
            Operation::Finalize => {
                if self
                    .references
                    .iter()
                    .any(|reference| reference.state == ReferenceState::Pending)
                {
                    return Err(caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Cannot finalize pending references",
                        PendingReferences::new(),
                    )
                    .into());
                }
                self.state = if self
                    .references
                    .iter()
                    .any(|reference| reference.state == ReferenceState::Failed)
                {
                    ExpansionState::Degraded
                } else {
                    ExpansionState::Complete
                };
            }
            Operation::Read(_) => {}
            Operation::Initialize => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Manifest already exists",
                ));
            }
        }
        self.validate(sources, false)
    }

    /// Produces the established operation summary without losing alternatives.
    fn summary(&self, reference: Option<&str>) -> Result<Value, AppError> {
        let pending: Vec<_> = self
            .references
            .iter()
            .filter(|reference| reference.state == ReferenceState::Pending)
            .map(|reference| &reference.id)
            .collect();
        let failed: Vec<_> = self.references.iter().filter(|reference| reference.state == ReferenceState::Failed)
            .map(|reference| json!({"referenceId": reference.id, "uri": reference.uri, "error": reference.error})).collect();
        let contexts = reference
            .map(|id| self.contexts(id))
            .transpose()?
            .unwrap_or_default();
        Ok(
            json!({"state": self.state, "referenceCount": self.references.len(),
            "pendingReferenceIds": pending, "failedReferences": failed, "contexts": contexts}),
        )
    }
}

/// A reference source and the scope inherited from that source.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The wire schema defines these exact fields"
)]
pub struct Referrer {
    /// Parent reference, or null for a materialized direct source.
    #[serde(deserialize_with = "required_option")]
    pub parent_id: Option<String>,
    /// Exact source span containing the reference.
    pub source: Span,
    /// Optional verified counterpart span in the opposite source tree when a
    /// direct instruction file was edited in `instruction-set-raw`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterpart: Option<Span>,
    /// Agent-authored scope judgment.
    pub scope: String,
    /// Exact source spans supporting the scope judgment.
    pub declarations: Vec<Span>,
}

impl Debug for Referrer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("parent_id", &self.parent_id)
            .field("source", &self.source)
            .field("declaration_count", &self.declarations.len())
            .finish_non_exhaustive()
    }
}

/// An agent-authored registration for a canonical reference.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The wire schema defines these exact fields"
)]
pub struct ReferenceInput {
    /// Stable identifier for this target.
    pub id: String,
    /// Canonical target URI.
    pub uri: String,
    /// Independent contexts that refer to this target.
    pub referrers: Vec<Referrer>,
}

impl Debug for ReferenceInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("id", &self.id)
            .field("uri", &self.uri)
            .field("referrer_count", &self.referrers.len())
            .finish_non_exhaustive()
    }
}

/// An agent-authored result for a previously registered target.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The wire schema defines these exact fields"
)]
pub struct ReferenceResult {
    /// Registered target identifier.
    pub reference_id: String,
    /// Claimed whole-file or line-range targets relative to the raw source root.
    pub outputs: Vec<ReferenceOutput>,
    /// Failure explanation, or null for success.
    #[serde(deserialize_with = "required_option")]
    pub error: Option<String>,
}

impl Debug for ReferenceResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("reference_id", &self.reference_id)
            .field("output_count", &self.outputs.len())
            .field("has_error", &self.error.is_some())
            .finish_non_exhaustive()
    }
}

/// One claimed target under `instruction-set-raw` for a completed reference.
///
/// Whole-file outputs serialize as raw-root-relative path strings; section-scoped
/// outputs serialize as `{ path, startLine, endLine }` objects.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The wire schema defines whole-file and line-range outputs"
)]
pub enum ReferenceOutput {
    /// Claims every line of an expanded raw file.
    File(String),
    /// Claims an inclusive one-based line range within an expanded raw file.
    Span(OutputSpan),
}

impl ReferenceOutput {
    /// Constructs a section-scoped output target for tests.
    #[cfg(test)]
    fn span(path: impl Into<String>, start_line: u64, end_line: u64) -> Self {
        Self::Span(OutputSpan {
            path: path.into(),
            start_line: NonZeroU64::new(start_line).expect("test start_line must be nonzero"),
            end_line: NonZeroU64::new(end_line).expect("test end_line must be nonzero"),
        })
    }

    /// Reports whether this output targets `normalized` without allocating.
    fn matches_path(&self, normalized: &str) -> Result<bool, AppError> {
        match self {
            Self::File(path) => same_source_path(path, normalized),
            Self::Span(span) => same_source_path(&span.path, normalized),
        }
    }

    /// Validates the output against `sources` and returns its effective inclusive range.
    fn resolve_range(&self, sources: &SourceSnapshot) -> Result<(String, u64, u64), AppError> {
        match self {
            Self::File(path) => {
                let normalized = source_path(path)?;
                let lines = sources.raw_output(path)?;
                let end = u64::try_from(lines.len()).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid source line",
                        error,
                    )
                })?;
                Ok((normalized, 1, end))
            }
            Self::Span(span) => {
                let normalized = source_path(&span.path)?;
                let start = span.start_line.get();
                let end = span.end_line.get();
                let raw_span = Span {
                    root: "instruction-set-raw".to_owned(),
                    path: span.path.clone(),
                    start_line: start,
                    end_line: end,
                };
                sources.span(&raw_span)?;
                Ok((normalized, start, end))
            }
        }
    }

    /// Reports whether this output overlaps the given raw-file line range.
    fn overlaps_span(&self, path: &str, start_line: u64, end_line: u64) -> Result<bool, AppError> {
        match self {
            Self::File(out_path) => same_source_path(out_path, path),
            Self::Span(out_span) => Ok(same_source_path(&out_span.path, path)?
                && out_span.start_line.get() <= end_line
                && start_line <= out_span.end_line.get()),
        }
    }

    /// Reports whether this output completely contains the given raw-file line range.
    fn contains_span(&self, path: &str, start_line: u64, end_line: u64) -> Result<bool, AppError> {
        match self {
            Self::File(out_path) => same_source_path(out_path, path),
            Self::Span(out_span) => Ok(same_source_path(&out_span.path, path)?
                && out_span.start_line.get() <= start_line
                && end_line <= out_span.end_line.get()),
        }
    }
}

impl From<String> for ReferenceOutput {
    #[inline]
    fn from(path: String) -> Self {
        Self::File(path)
    }
}

impl From<&str> for ReferenceOutput {
    #[inline]
    fn from(path: &str) -> Self {
        Self::File(path.to_owned())
    }
}

/// An inclusive one-based line selection within `instruction-set-raw`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The wire schema defines these exact fields"
)]
pub struct OutputSpan {
    /// Exact relative spelling under `instruction-set-raw`, with either separator.
    pub path: String,
    /// First selected one-based line.
    pub start_line: NonZeroU64,
    /// Last selected one-based line.
    pub end_line: NonZeroU64,
}

/// One reference and its recorded expansion outcome.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    id: String,
    uri: String,
    referrers: Vec<Referrer>,
    state: ReferenceState,
    outputs: Vec<ReferenceOutput>,
    #[serde(deserialize_with = "required_option")]
    error: Option<String>,
}

/// One reference edge in a resolved inheritance chain.
#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReferenceContextLink {
    pub(crate) reference_id: String,
    pub(crate) uri: String,
    pub(crate) source: Span,
    pub(crate) scope: String,
    pub(crate) declarations: Vec<Span>,
}

impl Debug for ReferenceContextLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("reference_id", &self.reference_id)
            .field("uri", &self.uri)
            .field("declaration_count", &self.declarations.len())
            .finish_non_exhaustive()
    }
}

/// The schema's reference outcome vocabulary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum ReferenceState {
    Pending,
    Complete,
    Failed,
}

/// The schema's aggregate expansion state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum ExpansionState {
    Unknown,
    Complete,
    Degraded,
}

/// Identifies unfinished discovery when finalization is requested.
#[ohno::error]
#[display("References are still pending")]
struct PendingReferences;

/// Identifies overlapping output ranges claimed by a single reference.
#[ohno::error]
#[display("Reference outputs overlap")]
struct OverlappingReferenceOutputs;

/// A single transaction on the expansion manifest.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants define the supported operations"
)]
pub enum Operation {
    /// Create an empty, unfinished manifest.
    Initialize,
    /// Add a target or another distinct referring context.
    Register(ReferenceInput),
    /// Record a successful worker result.
    Complete(ReferenceResult),
    /// Record a failed worker result.
    Fail(ReferenceResult),
    /// Derive the aggregate state after discovery finishes.
    Finalize,
    /// Read the manifest and optionally expand one target's chains.
    Read(Option<String>),
}

/// Requires explicit null for nullable schema fields instead of accepting omissions.
fn required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Checks the workflow schema's reference identifier vocabulary.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Normalizes local separators while retaining URI fragments as part of identity.
///
/// Local policy files use either platform separator in worker input. Fragment
/// text remains untouched because a section-scoped referral is a distinct target
/// even when it shares the same base path as a whole-file referral.
fn normalize_reference_uri(uri: &str) -> String {
    let (target, fragment) = uri
        .split_once('#')
        .map_or((uri, None), |(target, fragment)| (target, Some(fragment)));
    if has_uri_scheme(target) {
        return uri.to_owned();
    }
    let target = target.replace('\\', "/");
    fragment.map_or_else(|| target.clone(), |fragment| format!("{target}#{fragment}"))
}

/// Compares reference targets using the same local-path identity as registration.
pub(crate) fn same_reference_uri(left: &str, right: &str) -> bool {
    normalize_reference_uri(left) == normalize_reference_uri(right)
}

/// Distinguishes external URI schemes from platform-local drive paths.
fn has_uri_scheme(target: &str) -> bool {
    let Some(separator) = target.find(':') else {
        return false;
    };
    if separator == 1
        && target
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
    {
        return false;
    }
    let scheme = target.as_bytes().get(..separator).unwrap_or_default();
    scheme.first().is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// Reports whether `candidate_id` is `ancestor_id` or reaches it via parent links.
///
/// Callers validate acyclicity first, so the ancestor walk is bounded by the
/// reference set. Clears `visited` and `stack` on entry so callers can reuse
/// scratch buffers across sequential walks.
fn is_self_or_descendant<'a>(
    ancestor_id: &str,
    candidate_id: &'a str,
    references: &HashMap<&'a str, &'a Reference>,
    visited: &mut HashSet<&'a str>,
    stack: &mut Vec<&'a str>,
) -> bool {
    visited.clear();
    stack.clear();
    if ancestor_id == candidate_id {
        return true;
    }
    stack.push(candidate_id);
    while let Some(current) = stack.pop() {
        if !visited.insert(current) {
            continue;
        }
        let Some(reference) = references.get(current) else {
            continue;
        };
        for referrer in &reference.referrers {
            if let Some(parent_id) = referrer.parent_id.as_deref() {
                if parent_id == ancestor_id {
                    return true;
                }
                stack.push(parent_id);
            }
        }
    }
    false
}

/// Reports whether `candidate` represents the same link location and local
/// applicability context (`scope` and normalized `declarations`) as `expected`.
fn same_referrer_context(
    candidate: &Referrer,
    expected: &Referrer,
    normalized_path: &str,
    start_line: u64,
    end_line: u64,
    sources: &SourceSnapshot,
) -> bool {
    same_source_path(&candidate.source.path, normalized_path).unwrap_or(false)
        && candidate.source.start_line == start_line
        && candidate.source.end_line == end_line
        && candidate.scope == expected.scope
        && same_declarations(&candidate.declarations, &expected.declarations, sources)
}

/// Compares declaration spans for equivalence, ignoring order.
///
/// Normalizes source paths and equates identical `instruction-set-source` and
/// `instruction-set-raw` spans when `sources` proves both copies match or when
/// both copies of an edited direct file contain identical declaration lines.
fn same_declarations(left: &[Span], right: &[Span], sources: &SourceSnapshot) -> bool {
    #[derive(Eq, Ord, PartialEq, PartialOrd)]
    enum DeclarationKey {
        Exact(String, String, u64, u64),
        EditedDirect(String, Vec<String>),
    }

    let normalize = |spans: &[Span]| -> Option<BTreeSet<DeclarationKey>> {
        spans
            .iter()
            .map(|span| {
                let path = source_path(&span.path).ok()?;
                if sources.direct_source_matches_raw(&path).unwrap_or(false) {
                    let root = if span.root == "instruction-set-raw" {
                        "instruction-set-source".to_owned()
                    } else {
                        span.root.clone()
                    };
                    Some(DeclarationKey::Exact(
                        root,
                        path,
                        span.start_line,
                        span.end_line,
                    ))
                } else if sources.has_direct_source(&path).unwrap_or(false)
                    && matches!(
                        span.root.as_str(),
                        "instruction-set-source" | "instruction-set-raw"
                    )
                {
                    let lines = sources.span(span).ok()?.to_vec();
                    Some(DeclarationKey::EditedDirect(path, lines))
                } else {
                    Some(DeclarationKey::Exact(
                        span.root.clone(),
                        path,
                        span.start_line,
                        span.end_line,
                    ))
                }
            })
            .collect()
    };
    match (normalize(left), normalize(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// Reads the manifest while the caller owns the session operation lock.
///
/// This function does not acquire locks and can be used inside a cache transaction.
///
/// # Errors
///
/// Returns an error for missing or invalid sources or manifest.
pub fn read_locked(
    session: &Path,
    clock: &dyn Clock,
    require_final: bool,
) -> Result<Expansion, AppError> {
    read_locked_split(
        &session.join("instruction-set-source"),
        session,
        clock,
        require_final,
    )
}

/// Reads one expansion whose source and output roots are stored separately.
pub(crate) fn read_locked_split(
    source_root: &Path,
    output_root: &Path,
    clock: &dyn Clock,
    require_final: bool,
) -> Result<Expansion, AppError> {
    let sources =
        SourceSnapshot::read_split(source_root, &output_root.join("instruction-set-raw"), clock)?;
    let path = output_root.join("focus-area-expansion-status.json");
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expansion manifest is missing",
        )
    })?;
    Expansion::parse(&bytes, &sources, require_final)
}

/// Validates an expansion manifest schema without loading its source graph.
///
/// The caller uses this pre-seal check to reject incompatible records before
/// publication mutates generation state. Complete graph validation occurs after
/// staging, where it can validate the copied expansion against its staged sources.
pub(crate) fn validate_schema(output_root: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let path = output_root.join("focus-area-expansion-status.json");
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expansion manifest is missing",
        )
    })?;
    let document = decode_text(&bytes)?;
    let document = parse_json(document.as_bytes())?;
    let document: ExpansionSchema = serde_json::from_value(document).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid expansion manifest",
            error,
        )
    })?;
    if document.schema_version != SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid expansion schema version",
        ));
    }
    Ok(())
}

/// Validates one reference outcome without publishing it.
///
/// This applies the same success-or-failure state transition and range checks as
/// the durable expansion update command.
///
/// # Errors
///
/// Returns an error for unknown references, invalid outcomes, or invalid output
/// ranges.
pub(crate) fn validate_result(
    session: &Path,
    result: &ReferenceResult,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let sources = SourceSnapshot::read(session, clock)?;
    let path = session.join("focus-area-expansion-status.json");
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expansion manifest is missing",
        )
    })?;
    let mut expansion = Expansion::parse(&bytes, &sources, false)?;
    let operation = if result.error.is_some() {
        Operation::Fail(result.clone())
    } else {
        Operation::Complete(result.clone())
    };
    expansion.apply(&operation, &sources)?;
    expansion.validate(&sources, false)
}

/// Reopens one finalized expansion after its semantic evidence becomes stale.
///
/// The caller holds the generation operation lock. The verification record is
/// removed only after the expansion has been fully validated, and before the
/// manifest becomes editable, so a failed transition cannot leave a clean
/// verification bound to reopened inputs.
///
/// # Errors
///
/// Returns an error for missing, malformed, or unfinished manifests and I/O failures.
pub fn reopen_locked(session: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    crate::focus_area_generation::ensure_generation_unsealed(session, clock)?;
    let sources = SourceSnapshot::read(session, clock)?;
    let transaction = FileTransaction::open_existing_parent(
        &session.join("focus-area-expansion-status.json"),
        clock,
    )?;
    let bytes = transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expansion manifest is missing",
        )
    })?;
    let mut document = Expansion::parse(&bytes, &sources, false)?;
    if document.state == ExpansionState::Unknown {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expansion is already open",
        ));
    }
    document.state = ExpansionState::Unknown;
    document.validate(&sources, false)?;
    let summary = document.summary(None)?;
    let verification_path = session.join("scope-verification.json");
    let verification = FileTransaction::open_existing_parent(&verification_path, clock)?;
    let generation_id = session
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Preparation state does not identify a generation",
            )
        })?;
    reset_if_compatible(&verification, generation_id)?;
    transaction.write_bytes(powershell_json(&serde_json::to_value(&document)?)?.as_bytes())?;
    Ok(summary)
}

/// Validates every durable compatibility condition before a reopen mutates authority.
pub(crate) fn validate_reopen_locked(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    crate::focus_area_generation::ensure_generation_unsealed(session, clock)?;
    let sources = SourceSnapshot::read(session, clock)?;
    let bytes =
        read_bytes(&session.join("focus-area-expansion-status.json"), clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion manifest is missing",
            )
        })?;
    let mut document = Expansion::parse(&bytes, &sources, false)?;
    if document.state == ExpansionState::Unknown {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expansion is already open",
        ));
    }
    document.state = ExpansionState::Unknown;
    document.validate(&sources, false)?;
    let verification =
        FileTransaction::open_existing_parent(&session.join("scope-verification.json"), clock)?;
    let generation_id = session
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Preparation state does not identify a generation",
            )
        })?;
    if let Some(bytes) = verification.read_bytes()? {
        crate::focus_area_verify::validate_reset_compatibility(&bytes, generation_id)?;
    }
    Ok(())
}

/// Updates the manifest under the coordinated source and record locks.
///
/// The source generation is captured before reading or publishing the record.
/// The returned JSON has the same summary shape as the PowerShell command.
///
/// # Errors
///
/// Returns an error for invalid state, input, source data, or I/O failure.
pub fn update(session: &Path, operation: Operation, clock: &dyn Clock) -> Result<Value, AppError> {
    update_with_reference(session, operation, None, clock)
}

/// Updates the manifest and optionally returns another reference's chains.
///
/// The explicit reference takes precedence over the result's identifier.
///
/// # Errors
///
/// Returns an error for invalid state, input, source data, or I/O failure.
#[expect(
    clippy::needless_pass_by_value,
    reason = "The transaction API consumes the caller's authored operation"
)]
pub fn update_with_reference(
    session: &Path,
    operation: Operation,
    reference_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !session.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Session path must be absolute",
        ));
    }
    let _source_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    crate::focus_area_generation::ensure_generation_unsealed(session, clock)?;
    let path = session.join("focus-area-expansion-status.json");
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
    let sources = SourceSnapshot::read(session, clock)?;
    let existing = transaction.read_bytes()?;
    let mut document = if matches!(operation, Operation::Initialize) {
        if existing.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion manifest already exists",
            ));
        }
        Expansion {
            schema_version: SCHEMA_VERSION,
            state: ExpansionState::Unknown,
            references: Vec::new(),
        }
    } else {
        let bytes = existing.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion manifest is missing",
            )
        })?;
        let mut document = Expansion::parse(&bytes, &sources, false)?;
        document.apply(&operation, &sources)?;
        document
    };
    document.validate(&sources, false)?;
    let reference = reference_id.or(match &operation {
        Operation::Read(id) => id.as_deref(),
        Operation::Complete(result) | Operation::Fail(result) => Some(result.reference_id.as_str()),
        _ => None,
    });
    let summary = document.summary(reference)?;
    if !matches!(operation, Operation::Read(_)) {
        let value = serde_json::to_value(&mut document).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot serialize expansion manifest",
                error,
            )
        })?;
        transaction.write_bytes(powershell_json(&value)?.as_bytes())?;
    }
    Ok(summary)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(
    clippy::assertions_on_result_states,
    reason = "Boolean result checks make invalid-record cases concise"
)]
#[allow(
    clippy::indexing_slicing,
    reason = "Tests index known JSON fixture and summary shapes"
)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::num::NonZeroU64;

    use serde_json::{from_value, json};

    use super::{
        Expansion, ExpansionState, Operation, OutputSpan, Reference, ReferenceInput,
        ReferenceOutput, ReferenceResult, ReferenceState, Referrer, SCHEMA_VERSION,
    };
    use crate::focus_area_source::{SourceSnapshot, Span};

    fn sources() -> SourceSnapshot {
        let files = [
            (("instruction-set-source", "source.md"), "Direct reference."),
            (("instruction-set-raw", "parent.md"), "Nested reference."),
            (("instruction-set-raw", "child.md"), "Child guidance."),
        ];
        SourceSnapshot::from_files(
            files
                .into_iter()
                .map(|((root, path), text)| {
                    ((root.to_owned(), path.to_owned()), vec![text.to_owned()])
                })
                .collect::<BTreeMap<_, _>>(),
        )
    }

    fn input(id: &str, parent: Option<&str>, path: &str, scope: &str) -> ReferenceInput {
        from_value(json!({"id": id, "uri": format!("https://example.invalid/{id}"),
            "referrers": [{"parentId": parent, "source": {
                "root": if parent.is_some() { "instruction-set-raw" } else { "instruction-set-source" },
                "path": path, "startLine": 1, "endLine": 1
            }, "scope": scope, "declarations": []}]})).unwrap()
    }

    fn complete(id: &str, path: &str) -> Operation {
        Operation::Complete(ReferenceResult {
            reference_id: id.to_owned(),
            outputs: vec![path.into()],
            error: None,
        })
    }

    fn branching_graph(length: usize) -> (Expansion, SourceSnapshot) {
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "source.md".to_owned()),
            vec!["source".to_owned()],
        );
        let mut references = Vec::new();
        for index in 0..length {
            let id = format!("ref-{index}");
            let output = format!("output-{index}.md");
            files.insert(
                ("instruction-set-raw".to_owned(), output.clone()),
                vec!["reference".to_owned()],
            );
            let parent = index.checked_sub(1);
            let referrers = ["first", "second"]
                .into_iter()
                .map(|scope| Referrer {
                    parent_id: parent.map(|parent| format!("ref-{parent}")),
                    source: Span {
                        root: if parent.is_some() {
                            "instruction-set-raw"
                        } else {
                            "instruction-set-source"
                        }
                        .to_owned(),
                        path: parent.map_or_else(
                            || "source.md".to_owned(),
                            |parent| format!("output-{parent}.md"),
                        ),
                        start_line: 1,
                        end_line: 1,
                    },
                    counterpart: None,
                    scope: scope.to_owned(),
                    declarations: Vec::new(),
                })
                .collect();
            references.push(Reference {
                id: id.clone(),
                uri: format!("https://example.invalid/{id}"),
                referrers,
                state: ReferenceState::Complete,
                outputs: vec![output.into()],
                error: None,
            });
        }
        (
            Expansion {
                schema_version: SCHEMA_VERSION,
                state: ExpansionState::Complete,
                references,
            },
            SourceSnapshot::from_files(files),
        )
    }

    #[test]
    fn validation_handles_branching_graph_and_preserves_all_requested_contexts() {
        // Keep the graph bounded even if validation materializes every chain.
        let (branching, sources) = branching_graph(8);
        branching.validate(&sources, true).unwrap();
        let (small, sources) = branching_graph(3);
        small.validate(&sources, true).unwrap();
        let contexts = small.reference_contexts("ref-2").unwrap();
        let scopes: Vec<Vec<&str>> = contexts
            .iter()
            .map(|context| {
                context["chain"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|link| link["scope"].as_str().unwrap())
                    .collect()
            })
            .collect();
        assert_eq!(
            scopes,
            vec![
                vec!["first", "first", "first"],
                vec!["second", "first", "first"],
                vec!["first", "second", "first"],
                vec!["second", "second", "first"],
                vec!["first", "first", "second"],
                vec!["second", "first", "second"],
                vec!["first", "second", "second"],
                vec!["second", "second", "second"],
            ]
        );
        drop(format!("{small:?} {:?}", small.references[0].referrers[0]));
    }

    #[test]
    fn graph_validation_rejects_unknown_parents_cycles_and_wrong_owners() {
        let (mut expansion, sources) = branching_graph(3);
        expansion.references[1].referrers[0].parent_id = Some("missing".to_owned());
        assert!(expansion.validate(&sources, true).is_err());
        expansion.references[1].referrers[0].parent_id = Some("ref-0".to_owned());
        expansion.references[1].referrers[0].source.path = "output-1.md".to_owned();
        assert!(expansion.validate(&sources, true).is_err());
        expansion.references[1].referrers[0].source.path = "output-0.md".to_owned();
        expansion.references[0].referrers[0].parent_id = Some("ref-2".to_owned());
        expansion.references[0].referrers[0].source.root = "instruction-set-raw".to_owned();
        expansion.references[0].referrers[0].source.path = "output-2.md".to_owned();
        assert!(expansion.validate(&sources, true).is_err());
    }

    #[test]
    fn late_referrers_extend_child_chains_and_finality() {
        let sources = sources();
        // Reject the expansion manifest format from before line-range claims
        // under the version-compatibility policy.
        assert!(
            Expansion::parse(
                br#"{"schemaVersion":1,"state":"Unknown","references":[]}"#,
                &sources,
                false,
            )
            .is_err()
        );
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();
        expansion
            .apply(
                &Operation::Register(input("parent", None, "source.md", "First")),
                &sources,
            )
            .unwrap();
        let error = expansion.apply(&Operation::Finalize, &sources).unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        expansion
            .apply(&complete("parent", "parent.md"), &sources)
            .unwrap();
        expansion
            .apply(
                &Operation::Register(input("child", Some("parent"), "parent.md", "Nested")),
                &sources,
            )
            .unwrap();
        expansion
            .apply(&complete("child", "child.md"), &sources)
            .unwrap();
        expansion
            .apply(
                &Operation::Register(input("parent", None, "source.md", "Second")),
                &sources,
            )
            .unwrap();
        let summary = expansion.summary(Some("child")).unwrap();
        assert_eq!(summary["contexts"].as_array().unwrap().len(), 2);
        assert_eq!(summary["contexts"][1]["chain"][0]["scope"], "Second");
        expansion.apply(&Operation::Finalize, &sources).unwrap();
        assert!(expansion.is_complete());
        assert!(
            expansion
                .apply(
                    &Operation::Register(input("parent", None, "source.md", "Third")),
                    &sources
                )
                .is_err()
        );
    }

    #[test]
    fn rejects_broken_schema_cycles_and_wrong_provenance() {
        let sources = sources();
        let missing = br#"{"schemaVersion":2,"state":"Unknown","references":[{"id":"a","uri":"x","referrers":[{"source":{"root":"instruction-set-source","path":"source.md","startLine":1,"endLine":1},"scope":"x","declarations":[]}],"state":"Pending","outputs":[],"error":null}]}"#;
        assert!(Expansion::parse(missing, &sources, false).is_err());
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();
        expansion
            .apply(
                &Operation::Register(input("parent", None, "source.md", "All")),
                &sources,
            )
            .unwrap();
        expansion
            .apply(&complete("parent", "parent.md"), &sources)
            .unwrap();
        assert!(
            expansion
                .apply(
                    &Operation::Register(input("parent", Some("parent"), "parent.md", "All")),
                    &sources
                )
                .is_err()
        );
    }

    #[test]
    fn rejects_direct_raw_referrer_duplicate_uri_missing_parent_and_conflicting_output() {
        let sources = sources();
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();

        let direct_raw: ReferenceInput = from_value(json!({
            "id": "bad",
            "uri": "https://example.invalid/bad",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-raw", "path": "parent.md", "startLine": 1, "endLine": 1},
                "scope": "Published APIs",
                "declarations": []
            }]
        }))
        .unwrap();
        assert!(
            expansion
                .clone()
                .apply(&Operation::Register(direct_raw), &sources)
                .is_err()
        );

        expansion
            .apply(
                &Operation::Register(input("parent", None, "source.md", "Published APIs")),
                &sources,
            )
            .unwrap();

        let duplicate_uri: ReferenceInput = from_value(json!({
            "id": "duplicate",
            "uri": "https://example.invalid/parent",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "source.md", "startLine": 1, "endLine": 1},
                "scope": "Published APIs",
                "declarations": []
            }]
        }))
        .unwrap();
        assert!(
            expansion
                .clone()
                .apply(&Operation::Register(duplicate_uri), &sources)
                .is_err()
        );

        assert!(
            expansion
                .clone()
                .apply(
                    &Operation::Register(input(
                        "child",
                        Some("missing"),
                        "parent.md",
                        "Published APIs"
                    )),
                    &sources,
                )
                .is_err()
        );

        expansion
            .apply(&complete("parent", "parent.md"), &sources)
            .unwrap();

        expansion
            .apply(
                &Operation::Register(input(
                    "child",
                    Some("parent"),
                    "parent.md",
                    "Published APIs",
                )),
                &sources,
            )
            .unwrap();

        // Distinct canonical URIs may share the same materialized output range
        // so both scopes survive without duplicating raw content.
        expansion
            .clone()
            .apply(&complete("child", "parent.md"), &sources)
            .unwrap();
    }

    #[test]
    fn failure_is_retained_and_inconsistent_final_state_is_rejected() {
        let sources = sources();
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();
        expansion
            .apply(
                &Operation::Register(input("parent", None, "source.md", "All")),
                &sources,
            )
            .unwrap();
        expansion
            .apply(
                &Operation::Fail(ReferenceResult {
                    reference_id: "parent".into(),
                    outputs: vec![],
                    error: Some("Unavailable".into()),
                }),
                &sources,
            )
            .unwrap();
        expansion.apply(&Operation::Finalize, &sources).unwrap();
        let summary = expansion.summary(None).unwrap();
        assert_eq!(summary["state"], "Degraded");
        assert_eq!(summary["failedReferences"][0]["error"], "Unavailable");
        let mut invalid = serde_json::to_value(expansion).unwrap();
        invalid["state"] = json!("Complete");
        assert!(Expansion::parse(&serde_json::to_vec(&invalid).unwrap(), &sources, true).is_err());
    }

    #[test]
    fn span_outputs_scope_chains_enforce_overlap_rules_and_bound_nested_referrers() {
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "agent.md".to_owned()),
            vec!["See #strict".to_owned(), "See #stable".to_owned()],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "ps.md".to_owned()),
            vec![
                "# Target stable".to_owned(),
                "Use latest.".to_owned(),
                "# Strict mode".to_owned(),
                "Enable strict mode.".to_owned(),
            ],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "nested.md".to_owned()),
            vec!["Nested detail.".to_owned()],
        );
        let sources = SourceSnapshot::from_files(files);
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();

        // Register two disjoint fragment references into the same multi-section file.
        let strict_ref: ReferenceInput = from_value(json!({
            "id": "ps-strict",
            "uri": "file:///ps.md#strict-mode",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "agent.md", "startLine": 1, "endLine": 1},
                "scope": "Agent PowerShell commands",
                "declarations": []
            }]
        }))
        .unwrap();
        let stable_ref: ReferenceInput = from_value(json!({
            "id": "ps-stable",
            "uri": "file:///ps.md#target-stable",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "agent.md", "startLine": 2, "endLine": 2},
                "scope": "Agent PowerShell versions",
                "declarations": []
            }]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(strict_ref), &sources)
            .unwrap();
        expansion
            .apply(&Operation::Register(stable_ref), &sources)
            .unwrap();

        // Reject overlapping outputs within a single reference with a typed cause.
        let overlap_error = expansion
            .clone()
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "ps-strict".into(),
                    outputs: vec![
                        ReferenceOutput::span("ps.md", 3, 4),
                        ReferenceOutput::span("ps.md", 4, 4),
                    ],
                    error: None,
                }),
                &sources,
            )
            .unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&overlap_error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        // Complete both with disjoint ranges.
        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "ps-strict".into(),
                    outputs: vec![ReferenceOutput::span("ps.md", 3, 4)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();

        // Distinct canonical URIs claiming the same line range preserve both chains.
        let mut shared_range = expansion.clone();
        shared_range
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "ps-stable".into(),
                    outputs: vec![ReferenceOutput::span("ps.md", 3, 4)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();
        let shared_chains = shared_range
            .output_chains_for_span(&Span {
                root: "instruction-set-raw".into(),
                path: "ps.md".into(),
                start_line: 3,
                end_line: 4,
            })
            .unwrap();
        let shared_uris: BTreeSet<&str> = shared_chains
            .iter()
            .map(|chain| chain[0].uri.as_str())
            .collect();
        assert_eq!(
            shared_uris,
            BTreeSet::from(["file:///ps.md#strict-mode", "file:///ps.md#target-stable"])
        );

        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "ps-stable".into(),
                    outputs: vec![ReferenceOutput::span("ps.md", 1, 2)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();

        // Reject a nested referrer whose source line falls outside its parent's span.
        let out_of_range_nested: ReferenceInput = from_value(json!({
            "id": "nested",
            "uri": "https://example.invalid/nested",
            "referrers": [{
                "parentId": "ps-strict",
                "source": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 1, "endLine": 1},
                "scope": "Nested",
                "declarations": []
            }]
        }))
        .unwrap();
        assert!(
            expansion
                .clone()
                .apply(&Operation::Register(out_of_range_nested), &sources)
                .is_err()
        );

        // Accept a nested referrer inside its parent's claimed span.
        let in_range_nested: ReferenceInput = from_value(json!({
            "id": "nested",
            "uri": "https://example.invalid/nested",
            "referrers": [{
                "parentId": "ps-strict",
                "source": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 4, "endLine": 4},
                "scope": "Nested",
                "declarations": []
            }]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(in_range_nested), &sources)
            .unwrap();
        expansion
            .apply(&complete("nested", "nested.md"), &sources)
            .unwrap();

        // Span queries return only chains whose outputs fully contain the requested span,
        // and reject partial overlaps so chapters must be split at output boundaries.
        let stable_chains = expansion
            .output_chains_for_span(&Span {
                root: "instruction-set-raw".into(),
                path: "ps.md".into(),
                start_line: 1,
                end_line: 2,
            })
            .unwrap();
        assert_eq!(stable_chains.len(), 1);
        assert_eq!(stable_chains[0][0].uri, "file:///ps.md#target-stable");

        let strict_chains = expansion
            .output_chains_for_span(&Span {
                root: "instruction-set-raw".into(),
                path: "ps.md".into(),
                start_line: 3,
                end_line: 4,
            })
            .unwrap();
        assert_eq!(strict_chains.len(), 1);
        assert_eq!(strict_chains[0][0].uri, "file:///ps.md#strict-mode");

        // Partial overlap with a fragment output is rejected.
        assert!(
            expansion
                .output_chains_for_span(&Span {
                    root: "instruction-set-raw".into(),
                    path: "ps.md".into(),
                    start_line: 2,
                    end_line: 4,
                })
                .is_err()
        );
    }

    #[test]
    fn finalization_requires_nested_referrers_for_every_covering_parent() {
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "source.md".to_owned()),
            vec!["See guide.md".to_owned(), "See guide.md#sec".to_owned()],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "guide.md".to_owned()),
            vec![
                "# Intro".to_owned(),
                "# Sec".to_owned(),
                "See child.md".to_owned(),
            ],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "child.md".to_owned()),
            vec!["Child guidance.".to_owned()],
        );
        let sources = SourceSnapshot::from_files(files);
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();

        let whole_ref: ReferenceInput = from_value(json!({
            "id": "whole",
            "uri": "https://example.invalid/guide",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "source.md", "startLine": 1, "endLine": 1},
                "scope": "Whole",
                "declarations": []
            }]
        }))
        .unwrap();
        let frag_ref: ReferenceInput = from_value(json!({
            "id": "frag",
            "uri": "https://example.invalid/guide#sec",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "source.md", "startLine": 2, "endLine": 2},
                "scope": "Fragment",
                "declarations": []
            }]
        }))
        .unwrap();
        let child_from_whole: ReferenceInput = from_value(json!({
            "id": "child",
            "uri": "https://example.invalid/child",
            "referrers": [{
                "parentId": "whole",
                "source": {"root": "instruction-set-raw", "path": "guide.md", "startLine": 3, "endLine": 3},
                "scope": "Nested",
                "declarations": []
            }]
        }))
        .unwrap();
        let child_from_frag: ReferenceInput = from_value(json!({
            "id": "child",
            "uri": "https://example.invalid/child",
            "referrers": [{
                "parentId": "frag",
                "source": {"root": "instruction-set-raw", "path": "guide.md", "startLine": 3, "endLine": 3},
                "scope": "Nested",
                "declarations": []
            }]
        }))
        .unwrap();

        expansion
            .apply(&Operation::Register(whole_ref), &sources)
            .unwrap();
        expansion
            .apply(&complete("whole", "guide.md"), &sources)
            .unwrap();
        expansion
            .apply(&Operation::Register(child_from_whole), &sources)
            .unwrap();
        expansion
            .apply(&complete("child", "child.md"), &sources)
            .unwrap();
        // Complete the fragment parent after the child was already registered.
        expansion
            .apply(&Operation::Register(frag_ref), &sources)
            .unwrap();
        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "frag".into(),
                    outputs: vec![ReferenceOutput::span("guide.md", 2, 3)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();

        // Finalization must fail because `child` lacks a matching nested referrer for `frag`.
        assert!(
            expansion
                .clone()
                .apply(&Operation::Finalize, &sources)
                .is_err()
        );

        // Registering the missing covering parent allows finalization and exposes both
        // distinct inherited chains `[whole, child]` and `[frag, child]`.
        let mut single_context = expansion.clone();
        single_context
            .apply(&Operation::Register(child_from_frag.clone()), &sources)
            .unwrap();
        single_context
            .apply(&Operation::Finalize, &sources)
            .unwrap();
        let chain_ids: BTreeSet<Vec<String>> = single_context
            .reference_contexts("child")
            .unwrap()
            .into_iter()
            .map(|context| {
                context["chain"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|link| link["referenceId"].as_str().unwrap().to_owned())
                    .collect()
            })
            .collect();
        assert_eq!(
            chain_ids,
            BTreeSet::from([
                vec!["whole".to_owned(), "child".to_owned()],
                vec!["frag".to_owned(), "child".to_owned()],
            ])
        );

        // Two local contexts at the same raw-only link under `whole` require both
        // matching local contexts under `frag` (isolated from direct-source checks).
        let mut second_whole = child_from_frag.clone();
        second_whole.referrers[0].parent_id = Some("whole".to_owned());
        second_whole.referrers[0].scope = "Second local context".to_owned();
        expansion
            .apply(&Operation::Register(child_from_frag), &sources)
            .unwrap();
        expansion
            .apply(&Operation::Register(second_whole.clone()), &sources)
            .unwrap();
        assert!(
            expansion
                .clone()
                .apply(&Operation::Finalize, &sources)
                .is_err()
        );
        second_whole.referrers[0].parent_id = Some("frag".to_owned());
        expansion
            .apply(&Operation::Register(second_whole), &sources)
            .unwrap();
        expansion.apply(&Operation::Finalize, &sources).unwrap();
    }

    #[test]
    fn fragment_qualified_targets_remain_independent_and_merge_repeat_referrers() {
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "source.md".to_owned()),
            vec!["See policy.md".to_owned(), "See policy.md again".to_owned()],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "policy.md".to_owned()),
            (1..=42).map(|line| format!("line {line}")).collect(),
        );
        let sources = SourceSnapshot::from_files(files);
        let span = |line| Span {
            root: "instruction-set-source".to_owned(),
            path: "source.md".to_owned(),
            start_line: line,
            end_line: line,
        };
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();
        let whole = ReferenceInput {
            id: "whole".to_owned(),
            uri: "docs\\policy.md".to_owned(),
            referrers: vec![Referrer {
                parent_id: None,
                counterpart: None,
                source: span(1),
                scope: "Whole".to_owned(),
                declarations: Vec::new(),
            }],
        };
        let repeated = ReferenceInput {
            id: "whole".to_owned(),
            uri: "docs/policy.md".to_owned(),
            referrers: vec![Referrer {
                parent_id: None,
                counterpart: None,
                source: span(2),
                scope: "Whole again".to_owned(),
                declarations: Vec::new(),
            }],
        };
        let section = ReferenceInput {
            id: "section".to_owned(),
            uri: "docs/policy.md#exception".to_owned(),
            referrers: vec![Referrer {
                parent_id: None,
                counterpart: None,
                source: span(2),
                scope: "Exception".to_owned(),
                declarations: Vec::new(),
            }],
        };
        expansion
            .apply(&Operation::Register(whole), &sources)
            .unwrap();
        expansion
            .apply(&Operation::Register(repeated), &sources)
            .unwrap();
        expansion
            .apply(&Operation::Register(section), &sources)
            .unwrap();
        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "whole".to_owned(),
                    outputs: vec!["policy.md".into()],
                    error: None,
                }),
                &sources,
            )
            .unwrap();
        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "section".to_owned(),
                    outputs: vec![ReferenceOutput::Span(OutputSpan {
                        path: "policy.md".to_owned(),
                        start_line: NonZeroU64::new(38).unwrap(),
                        end_line: NonZeroU64::new(42).unwrap(),
                    })],
                    error: None,
                }),
                &sources,
            )
            .unwrap();
        expansion.apply(&Operation::Finalize, &sources).unwrap();

        assert_eq!(expansion.references.len(), 2);
        assert_eq!(expansion.reference("whole").unwrap().referrers.len(), 2);
        assert_eq!(expansion.reference("section").unwrap().outputs.len(), 1);
        let section_chains = expansion
            .output_chains_for_span(&Span {
                root: "instruction-set-raw".to_owned(),
                path: "policy.md".to_owned(),
                start_line: 38,
                end_line: 42,
            })
            .unwrap();
        assert_eq!(section_chains.len(), 3);
        let ordinary_chains = expansion
            .output_chains_for_span(&Span {
                root: "instruction-set-raw".to_owned(),
                path: "policy.md".to_owned(),
                start_line: 1,
                end_line: 2,
            })
            .unwrap();
        assert_eq!(ordinary_chains.len(), 2);
    }

    #[test]
    fn covering_parents_handle_direct_sources_descendants_local_contexts_and_partial_overlaps() {
        let ps_lines = vec![
            "# Intro".to_owned(),
            "# Strict".to_owned(),
            "See leaf.md".to_owned(),
            "Detail.".to_owned(),
        ];
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "agent.md".to_owned()),
            vec!["See ps.md#strict".to_owned()],
        );
        files.insert(
            ("instruction-set-source".to_owned(), "ps.md".to_owned()),
            ps_lines.clone(),
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "ps.md".to_owned()),
            ps_lines,
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "leaf.md".to_owned()),
            vec!["Leaf back-link.".to_owned()],
        );
        let sources = SourceSnapshot::from_files(files);
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();

        // `ps-strict` claims a section of the unchanged direct file `ps.md`.
        let ps_strict: ReferenceInput = from_value(json!({
            "id": "ps-strict",
            "uri": "file:///ps.md#strict",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "agent.md", "startLine": 1, "endLine": 1},
                "scope": "Agent workflows",
                "declarations": []
            }]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(ps_strict), &sources)
            .unwrap();
        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "ps-strict".into(),
                    outputs: vec![ReferenceOutput::span("ps.md", 2, 4)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();

        // A direct link inside the claimed section of the unchanged direct file
        // requires a matching nested counterpart under `ps-strict` at finalization.
        let leaf_direct: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "ps.md", "startLine": 3, "endLine": 3},
                "scope": "Local A",
                "declarations": [
                    {"root": "instruction-set-source", "path": "ps.md", "startLine": 1, "endLine": 1},
                    {"root": "instruction-set-source", "path": "ps.md", "startLine": 2, "endLine": 2}
                ]
            }]
        }))
        .unwrap();
        // A nested-only link in an unchanged direct file without its direct counterpart is rejected.
        let leaf_nested_only: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": "ps-strict",
                "source": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 3, "endLine": 3},
                "scope": "Local A",
                "declarations": [
                    {"root": "instruction-set-raw", "path": "ps.md", "startLine": 2, "endLine": 2},
                    {"root": "instruction-set-source", "path": "ps.md", "startLine": 1, "endLine": 1}
                ]
            }]
        }))
        .unwrap();
        let mut nested_only = expansion.clone();
        nested_only
            .apply(&Operation::Register(leaf_nested_only.clone()), &sources)
            .unwrap();
        nested_only
            .apply(&complete("leaf", "leaf.md"), &sources)
            .unwrap();
        assert!(nested_only.apply(&Operation::Finalize, &sources).is_err());

        expansion
            .apply(&Operation::Register(leaf_direct), &sources)
            .unwrap();
        expansion
            .apply(&complete("leaf", "leaf.md"), &sources)
            .unwrap();
        assert!(
            expansion
                .clone()
                .apply(&Operation::Finalize, &sources)
                .is_err()
        );

        // Changing only the local scope on the nested counterpart must be rejected.
        let mut leaf_wrong_scope = leaf_nested_only.clone();
        leaf_wrong_scope.referrers[0].scope = "Different scope".to_owned();
        let mut wrong_scope = expansion.clone();
        wrong_scope
            .apply(&Operation::Register(leaf_wrong_scope), &sources)
            .unwrap();
        assert!(wrong_scope.apply(&Operation::Finalize, &sources).is_err());

        // Reordered declarations using equivalent raw/source roots satisfy the covering parent.
        expansion
            .apply(&Operation::Register(leaf_nested_only), &sources)
            .unwrap();

        // A descendant back-link claiming a section covering `leaf`'s source must
        // not force `leaf` into a cycle.
        let back_link: ReferenceInput = from_value(json!({
            "id": "back",
            "uri": "file:///ps.md#back",
            "referrers": [{
                "parentId": "leaf",
                "source": {"root": "instruction-set-raw", "path": "leaf.md", "startLine": 1, "endLine": 1},
                "scope": "Back",
                "declarations": []
            }]
        }))
        .unwrap();
        let mut with_back_link = expansion.clone();
        with_back_link
            .apply(&Operation::Register(back_link), &sources)
            .unwrap();
        with_back_link
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "back".into(),
                    outputs: vec![ReferenceOutput::span("ps.md", 2, 3)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();
        with_back_link
            .apply(&Operation::Finalize, &sources)
            .unwrap();

        // A referrer span partially overlapping a completed output is rejected at finalization.
        let partial_referrer: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "ps.md", "startLine": 1, "endLine": 2},
                "scope": "Straddling",
                "declarations": []
            }]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(partial_referrer), &sources)
            .unwrap();
        assert!(expansion.apply(&Operation::Finalize, &sources).is_err());
    }

    #[test]
    fn edited_direct_file_preserves_direct_and_inherited_scope_via_counterpart() {
        let mut files = BTreeMap::new();
        files.insert(
            ("instruction-set-source".to_owned(), "agent.md".to_owned()),
            vec!["See ps.md#strict".to_owned()],
        );
        // Original direct file has a reviewer-only chapter removed in the raw copy,
        // plus an identical link outside the fragment to verify disambiguation.
        files.insert(
            ("instruction-set-source".to_owned(), "ps.md".to_owned()),
            vec![
                "# General".to_owned(),
                "See leaf.md".to_owned(),
                "# Strict".to_owned(),
                "See leaf.md".to_owned(),
                "# Reviewer-only".to_owned(),
                "Removed from raw.".to_owned(),
            ],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "ps.md".to_owned()),
            vec![
                "# General".to_owned(),
                "See leaf.md".to_owned(),
                "# Strict".to_owned(),
                "See leaf.md".to_owned(),
            ],
        );
        files.insert(
            ("instruction-set-raw".to_owned(), "leaf.md".to_owned()),
            vec!["Leaf guidance.".to_owned()],
        );
        let sources = SourceSnapshot::from_files(files);
        let mut expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &sources,
            false,
        )
        .unwrap();

        let ps_strict: ReferenceInput = from_value(json!({
            "id": "ps-strict",
            "uri": "file:///ps.md#strict",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "agent.md", "startLine": 1, "endLine": 1},
                "scope": "Agent workflows",
                "declarations": []
            }]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(ps_strict), &sources)
            .unwrap();
        expansion
            .apply(
                &Operation::Complete(ReferenceResult {
                    reference_id: "ps-strict".into(),
                    outputs: vec![ReferenceOutput::span("ps.md", 3, 4)],
                    error: None,
                }),
                &sources,
            )
            .unwrap();

        // A nested-only referrer in an edited direct file without a counterpart is rejected.
        let nested_without_counterpart: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": "ps-strict",
                "source": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 4, "endLine": 4},
                "scope": "Strict link",
                "declarations": []
            }]
        }))
        .unwrap();
        let mut missing_counterpart = expansion.clone();
        missing_counterpart
            .apply(&Operation::Register(nested_without_counterpart), &sources)
            .unwrap();
        missing_counterpart
            .apply(&complete("leaf", "leaf.md"), &sources)
            .unwrap();
        assert!(
            missing_counterpart
                .apply(&Operation::Finalize, &sources)
                .is_err()
        );

        // A direct referrer whose link text is outside the fragment passes when its
        // explicit counterpart pinpoints the non-fragment raw line, even though
        // identical text also appears inside the fragment.
        let direct_outside_with_counterpart: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "ps.md", "startLine": 2, "endLine": 2},
                "counterpart": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 2, "endLine": 2},
                "scope": "General link",
                "declarations": []
            }]
        }))
        .unwrap();
        let mut outside_only = expansion.clone();
        outside_only
            .apply(
                &Operation::Register(direct_outside_with_counterpart),
                &sources,
            )
            .unwrap();
        outside_only
            .apply(&complete("leaf", "leaf.md"), &sources)
            .unwrap();
        outside_only.apply(&Operation::Finalize, &sources).unwrap();

        // Supplying verified counterparts for both the direct and nested registrations
        // at the fragment-covered link satisfies finalization, including when
        // declarations cite the edited source vs raw copies and when counterpart
        // metadata is merged into an existing referrer on a later Register call.
        let initial_direct_only: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "ps.md", "startLine": 4, "endLine": 4},
                "scope": "Strict link",
                "declarations": [{"root": "instruction-set-source", "path": "ps.md", "startLine": 3, "endLine": 3}]
            }]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(initial_direct_only), &sources)
            .unwrap();
        let merge_counterpart_and_nested: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [
                {
                    "parentId": null,
                    "source": {"root": "instruction-set-source", "path": "ps.md", "startLine": 4, "endLine": 4},
                    "counterpart": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 4, "endLine": 4},
                    "scope": "Strict link",
                    "declarations": [{"root": "instruction-set-source", "path": "ps.md", "startLine": 3, "endLine": 3}]
                },
                {
                    "parentId": "ps-strict",
                    "source": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 4, "endLine": 4},
                    "counterpart": {"root": "instruction-set-source", "path": "ps.md", "startLine": 4, "endLine": 4},
                    "scope": "Strict link",
                    "declarations": [{"root": "instruction-set-raw", "path": "ps.md", "startLine": 3, "endLine": 3}]
                }
            ]
        }))
        .unwrap();
        expansion
            .apply(&Operation::Register(merge_counterpart_and_nested), &sources)
            .unwrap();
        // Conflicting counterpart for an existing referrer is rejected.
        let conflicting_counterpart: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "ps.md", "startLine": 4, "endLine": 4},
                "counterpart": {"root": "instruction-set-raw", "path": "ps.md", "startLine": 2, "endLine": 2},
                "scope": "Strict link",
                "declarations": [{"root": "instruction-set-source", "path": "ps.md", "startLine": 3, "endLine": 3}]
            }]
        }))
        .unwrap();
        assert!(
            expansion
                .clone()
                .apply(&Operation::Register(conflicting_counterpart), &sources)
                .is_err()
        );
        expansion
            .apply(&complete("leaf", "leaf.md"), &sources)
            .unwrap();
        expansion.apply(&Operation::Finalize, &sources).unwrap();
        assert_eq!(expansion.reference_contexts("leaf").unwrap().len(), 2);

        // Verified cross-path counterpart works when direct `ps.md` is split into `section.md`.
        let mut split_files = BTreeMap::new();
        split_files.insert(
            ("instruction-set-source".to_owned(), "agent.md".to_owned()),
            vec!["See section.md".to_owned()],
        );
        split_files.insert(
            ("instruction-set-source".to_owned(), "guide.md".to_owned()),
            vec!["# Strict".to_owned(), "See leaf.md".to_owned()],
        );
        split_files.insert(
            ("instruction-set-raw".to_owned(), "section.md".to_owned()),
            vec!["# Strict".to_owned(), "See leaf.md".to_owned()],
        );
        split_files.insert(
            ("instruction-set-raw".to_owned(), "leaf.md".to_owned()),
            vec!["Leaf.".to_owned()],
        );
        let split_sources = SourceSnapshot::from_files(split_files);
        let mut split_expansion = Expansion::parse(
            br#"{"schemaVersion":2,"state":"Unknown","references":[]}"#,
            &split_sources,
            false,
        )
        .unwrap();
        let section_ref: ReferenceInput = from_value(json!({
            "id": "sec",
            "uri": "file:///section.md",
            "referrers": [{
                "parentId": null,
                "source": {"root": "instruction-set-source", "path": "agent.md", "startLine": 1, "endLine": 1},
                "scope": "Agent",
                "declarations": []
            }]
        }))
        .unwrap();
        split_expansion
            .apply(&Operation::Register(section_ref), &split_sources)
            .unwrap();
        split_expansion
            .apply(&complete("sec", "section.md"), &split_sources)
            .unwrap();
        let cross_path_leaf: ReferenceInput = from_value(json!({
            "id": "leaf",
            "uri": "https://example.invalid/leaf",
            "referrers": [
                {
                    "parentId": null,
                    "source": {"root": "instruction-set-source", "path": "guide.md", "startLine": 2, "endLine": 2},
                    "counterpart": {"root": "instruction-set-raw", "path": "section.md", "startLine": 2, "endLine": 2},
                    "scope": "Split",
                    "declarations": []
                },
                {
                    "parentId": "sec",
                    "source": {"root": "instruction-set-raw", "path": "section.md", "startLine": 2, "endLine": 2},
                    "counterpart": {"root": "instruction-set-source", "path": "guide.md", "startLine": 2, "endLine": 2},
                    "scope": "Split",
                    "declarations": []
                }
            ]
        }))
        .unwrap();
        split_expansion
            .apply(&Operation::Register(cross_path_leaf), &split_sources)
            .unwrap();
        split_expansion
            .apply(&complete("leaf", "leaf.md"), &split_sources)
            .unwrap();
        split_expansion
            .apply(&Operation::Finalize, &split_sources)
            .unwrap();
    }
}

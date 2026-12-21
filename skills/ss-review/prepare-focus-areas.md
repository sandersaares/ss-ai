# Prepare focus areas

Use the absolute paths supplied in the direct Phase 1 assignment. Read the
immutable `focus-area-index.json`, the grouping guide, and the
`$defs/focusAreaGroups` contract in `schemas/workflow-data.schema.json`. Do not
rewrite or copy normative source text.

Write one `focus-area-groups.json` to the private output path:

- list discovered link IDs that carry actionable normative imports;
- list prose-only or unavailable normative-import descriptions in
  `unresolvedNormativeImports` as strings;
- group every direct or normatively reachable section into one focus area;
- list operational sections in `excludedSectionIds`; and
- use `sectionOverrides` only to add section-wide uncertainty with
  `sectionId` and `uncertainties`, or to refine one complete `alternativeChain`.

A section-wide override must not narrow inherited path scope. Any path-specific
override must name the exact normative link chain for one applicability
alternative.

Preserve every independent route to a section. Do not collapse two differently
scoped parents into one scope. Keep uncertainty when the path scope is not
fully known.

Return the private grouping file path. Do not run validation, rendering, cache
publication, or any nested worker dispatch. The coordinator runs
`ss-ai workflow publish-focus-areas` as the sole deterministic validation and
publication command.

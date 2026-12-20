# ss-review implementation

## Phase 1 inputs and outputs

The coordinator snapshots instruction sources into `is/<8-hex>/` and begins a
private `fa/g-<8-hex>/` generation after a confirmed cache miss. It copies the
immutable source snapshot, preserves the typed snapshot record, and runs
`IndexFocusAreaSources`. The index command writes `focus-area-index.json` and
copies retrieved local or remote document bytes into immutable reference files.
The workflow indexes remote links through an injected synchronous fetch
boundary; unit tests use a disabled or fake fetcher.

The direct `ss-review-prep` assignment provides:

- the active source and generation bindings;
- the immutable index path;
- the grouping guide and schema;
- the resolved `ss-ai` executable path; and
- one private `focus-area-groups.json` output path.

The worker writes the grouping record only. The coordinator runs
`PublishFocusAreas`, which validates coverage, normative retrieval,
fragment selection, `alternativeChain` overrides, and path globs. It renders
`focus-<id>.md` and `catalog.json` from exact immutable bytes. The active
publication pointer changes only after the complete output directory and its
content identity are ready.

## Reference completeness

Index links remain compact: source offset, originating section, canonical target
document, selected section IDs, and retrieval result. The grouping worker names
normative link IDs and unresolved normative prose imports. Expansion is complete
only when every normative target resolves, unresolved imports is empty, and
indexing did not truncate candidate discovery.

## Cache identity

Cache discovery uses the source snapshot digest, source mode, grouping schema,
installed native inputs, grouping recipe, and profile. Publication identity
separately binds the index bytes, reference bytes, grouping bytes, rendered
documents, and catalog. A degraded publication stays available to review but is
never returned or stored as a complete cache hit.

## Worker ownership

Phase 1 has no nested owner, leaf manifest, batch receipt, or hand-back
envelope. The coordinator sends one immutable assignment directly to the
installed `ss-review-prep` profile. Later phases use the same principle:
workers write private attempt output, and the coordinator aggregates completed
outputs once at the authoritative boundary.

Phase 2A, Phase 2B, Phase 2C, and Phase 5 prepare immutable item inputs under
one manifest directory. A worker launch writes one
`outputs/<item-id>/attempt-<n>.json` with exclusive creation. The coordinator
runs the phase status command, validates each item, and publishes one
write-once aggregate. Existing aggregates make every later resume read-only with
respect to late worker output.

Phase 2B workers return `excludedFiles` and `assessments`. Phase 2C workers
return one formatted finding. Phase 5 workers return the assigned policy
decisions. Phase 5 aggregation commits under the human decision-journal lock
and leaves conflicting human verdicts unchanged.

Phase 3 computes connected components from candidate clusters. A component
within the cluster and finding caps becomes one assignment. An oversized
component splits into per-cluster assignments, preserving bounded worker
prompts. Each assignment writes a private `outcome.json` with a required
`merges` array. The empty array carries all assigned findings; the aggregate
does not infer worker completion from plan contents.

The coordinator passes every private output to one aggregation call. Native
validation binds each output to its sibling assignment, requires candidate
cluster coverage, validates merge destinations, and atomically publishes the
schema-version-3 merge plan. Overlapping merge source IDs across split outputs
fail with the exact sorted IDs. The workflow stores no buffered draft,
component receipt, or reconciliation digest. Consolidation consumes only the
validated merge plan and carries every source that no merge claims.

## Implementation guardrail

Add a persisted file, schema field, or lock only when an external or final
outcome invariant depends on it.

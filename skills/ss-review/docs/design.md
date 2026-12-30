# ss-review design

## Outcome integrity

`ss-review` uses deterministic native state only for source authority, provider
transactions, human decision gates, final coverage, and bounded transport.
Workers own review judgment and write private, non-overlapping outputs. The
coordinator publishes one sealed aggregate from completed outputs. The workflow
does not persist proof that an LLM read a passage, rejected an option, or
completed an intermediate reasoning step.

## Review invocation

An explicit review or authorized proactor handoff runs the complete review
pipeline. Terminal delivery requires native verification of the durable phase
artifacts and exact human decisions.

## Immutable-source focus areas

Phase 1 snapshots instruction sources once. `IndexFocusAreaSources` records
frontmatter, preamble, heading ancestry, exact offsets, and compact candidate
link edges. Relative links resolve from the referring document directory.
Fragment imports select only the target heading subtree. Candidate traversal
uses deterministic depth and target caps; truncation forces incomplete
expansion.

One directly dispatched `ss-review-prep` worker reads the immutable index and
writes `focus-area-groups.json`. It classifies normative links, records
unresolved prose-only imports, groups reachable sections, and lists explicit
operational exclusions. It never rewrites source text or verifies its own
output.

`PublishFocusAreas` is the only Phase 1 validation boundary. It accounts for
every direct or normatively reachable section, resolves every complete
inheritance chain, validates overrides, renders exact source bytes, and writes
the catalog. A section reached through differently scoped parents retains each
complete alternative independently.

A section-wide override cannot narrow inherited path alternatives. A
path-specific override names one complete alternative chain. Native filtering
excludes a focus area only when every section and alternative has a valid
necessary path scope, has no uncertainty, and matches no changed path.

`ss-review` accepts a degraded publication with an explicit warning. It never
silently treats truncated or failed normative discovery as complete.

## Direct worker dispatch

The coordinator dispatches workers directly. Workers consume immutable
assignments and write `outputs/<item-id>/attempt-<n>.json` into manifest-owned
private directories. Exclusive ordinals let retries overlap without replacing
accepted output. The coordinator reads completed attempts once and publishes a
phase-owned write-once aggregate. Existing aggregates make later attempts
irrelevant. Workers do not hand work to a nested coordinator or produce
`NESTED_TASK_DISPATCH_REQUIRED` envelopes.

Review-rule headings are stable authority anchors. A worker phase can apply a
checked-in rule document only when its dispatch delivers that authority or a
prepared document containing it. Every cross-file reference to a specific rule
names an existing, unique, substantive section, so preparation and dispatch
cannot silently separate a worker from the authority it must apply.

## Findings and publication

Reviewers emit `excludedFiles` and evidence-backed `assessments`. Writeup
workers format approved candidates into independent findings. Phase 2A, 2B,
and 2C publish `sealed-decisions.json`, `review-detection.json` with
`writeup-manifest.json`, and `findings-index.json`, respectively. Deterministic
validation enforces source anchors, destination shape, and complete final
coverage. Human audit and publication retain explicit authority gates.
Human audit presentation opens rendered HTML in a browser canvas by default when available and uses client-native clickable document attachments with Markdown-link and path fallbacks.

Phase 3 adjudicates connected candidate components in bounded units. A unit
emits only positive merges. Its private `{ "merges": [] }` output explicitly
keeps all assigned findings separate, while a missing or invalid output blocks
consolidation. Oversized components split into bounded units without creating a
persistent reconciliation ledger. Aggregation accepts overlapping candidate
clusters but rejects source finding IDs claimed by different units, reporting
every conflict. All unmerged findings carry into consolidation.

## Failure and recovery

Missing, invalid, or stale worker output blocks the dependent phase. The
coordinator retries only the failed private attempt and preserves unrelated
workers. Cache and provider transactions remain transactional; local Phase 3
analysis drafts do not use shared runtime dispatch ledgers.

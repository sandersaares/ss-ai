# Evidence and classification guide

Read this guide before writing a contract profile in Stage 1 or classifying assertions in Stage 3. The always-loaded workflow contract remains in [SKILL.md](SKILL.md#evidence-and-classification-contract).

# Contract profile and authority rules

The strict profile establishes one policy for the audit:

| Field | Rule |
| --- | --- |
| `interface` | Repeat this exact string in every `authorities[]` entry. Use `pathPrefix` and `scope` to distinguish packages, skills, or documents. |
| `subjectScopes` | Give each governed project or subject an `id` and `pathPrefix`. A parent scope can govern child paths, never siblings. |
| `authorities[].pathPrefix` | Identify the evidence location; do not confuse it with the governed subject root. |
| `purpose` | Use `behavioralDesign`, `implementation`, `cliHelp`, or `schema`. |
| `documentationScope` | Use `external` or `internal`. |
| `subjectScopeIds` | Name the governed subject scopes. Unknown IDs are rejected. |
| `sourceRoles` | Restrict structural source roles. An empty array accepts every indexed role under that path; unknown or zero-match rules are rejected. |
| `admissible` | State whether the authority can govern the tested perspective and scope. |
| `unresolved` | Preserve unresolved audience, authority, visibility, or applicability questions instead of settling them per assertion. |

The closed `sourceRoles` vocabulary is `markdownDocumentation`, `markdownExample`, `rustExample`, `rustItemDoc`, `rustModuleDoc`, `rustPrivateModuleDoc`, `rustPublicExample`, `rustPublicItemDoc`, `rustReachabilityUnresolvedDoc`, `rustTraitDoc`, and `sourceLine`. Use `sourceLine` for machine-readable JSON, YAML, or TOML schema authority. Do not treat a public example or structural role as authority by itself.

Name the intended audience, supported `entryPoints`, explicit
`internalSurfaces`, and admissible and non-authoritative source categories in
the profile. The policy applies to every batch; do not reverse-engineer it
separately for each assertion.

An implementation rule is admissible for an internal pair within its project
scope. It cannot govern an external pair. External authorities can govern
internal and external pairs when their subject and operation scopes match.

## Conservative Rust reachability

- Infer a crate root only from conventional `src/lib.rs` or `src/main.rs`, with an ancestor manifest available for a nested crate.
- Preserve `rustModuleDoc` or `rustPublicItemDoc` for known public prose, `rustPrivateModuleDoc` or `rustItemDoc` for known private prose, and `rustReachabilityUnresolvedDoc` for uncertain module reachability.
- Keep an out-of-line module with `#[path]` or a path-bearing `cfg_attr(...)` argument unresolved. A condition or feature name that merely contains `path` is not a path override.
- Track conservative direct public modules, named re-exports, public fields and variants, and exact inherent impl receivers. Do not infer public reachability from a matching name.
- Treat feature-gated public re-exports as public for the supported feature even when the backing module is private.
- Reconcile profile `entryPoints` and `internalSurfaces` with resolved re-exports, feature conditions, and document purpose. A private design/implementation companion can govern an internal test but not an external caller.
- Keep unsupported or contradictory reachability in `unresolved`; never promote uncertain out-of-line documentation to external authority.

## CLI help provenance

CLI `--help` is a public help-surface contract only when bound to the audited snapshot. Prefer an agent-reviewed capture with exact command, build provenance, and limitations. A checked-in declaration can replace the capture only with equivalent provenance.

Never execute the audited CLI automatically to gather help. Use `claimScope: "helpSurface"` for displayed options and wording. Use separate behavioral authority and `claimScope: "runtimeBehavior"` for parser acceptance, side effects, or runtime output.

# Perspectives and shared assertions

Derive `internal`, `external`, or `unresolved` from the tested operation, caller ownership, manifests, targets, dependencies, and supported boundary. A name or directory such as `unit`, `tests`, or `integration` is only context.

Every `testPerspectives` record contains `testId`, `subjectScopeId`, and `perspective`. Declare every tested subject from the operation and project ownership; hints do not define the subject set. When `testPerspectiveHintsTruncated` is true, inspect the complete exported `subjectScopes` rather than relying on the bounded hints.

A shared assertion receives one row, but each effective caller–subject pair keeps independent eligibility:

- External pairs require admissible external-scope evidence.
- Internal pairs can use admissible external or internal evidence.
- Callers do not inherit another caller's perspective.
- Child documents take precedence over applicable ancestors for matters they redefine.
- A `Documented` fact needs admissible evidence for every applicable pair.
- An unresolved pair makes every label on the row `Implicit` with `Ambiguous` evidence and an open clarification or undecidable `reviewReason`.

Authoritative wording is mandatory for `Documented`. Declarations, type shape,
names, conventions, fixture comments, and implementation comments can provide
context or support `Implicit`; none creates an exact promise by itself.

Search handles retain a complete bounded paragraph, list item, or source line
plus end line, owner, and structural role. Preserve qualifiers, negation, and
`cfg` conditions from that range. When `previewTruncated` is true, retrieve the
evidence handle and inspect the complete immutable range before use.

# Semantic judgment rules

## Establish the observed fact

State the weakest result the predicate proves, including subject, preconditions, observation point, and polarity. Separate facts only when the same predicate independently constrains each fact.

Treat an earlier extraction, `unwrap_err`, `expect_err`, type narrowing, setup assertion, or entry in `precedingRejectionObservations` as an established prerequisite. Start the later assertion's facts after that prerequisite. Do not add an outer label for the same nested expectation.

For generated types and constructors, investigate separately:

| Question | Evidence |
| --- | --- |
| Is the generated member structurally available? | Locked source or reproducible bounded expansion. Unknown remains unknown, not promised. |
| Where did the fixture value originate? | Source, expansion, or fixture provenance. A private constructor cannot establish production construction. |
| What does the public operation mean for that value? | Normative operation wording bound to the perspective and scope. |

A private fixture does not disqualify an observation of public getter behavior, but the fixture must establish the supplied meaning before the getter can prove it.

For bounded structural macro evidence, use an explicitly pinned offline
toolchain only in a trusted workspace. Preserve the command, revision,
configuration, and generated snippet as provenance. Never treat expansion output
as a contract or rescan it to create assertions.

## Select the authority

Read the caller-owned operation wording. A caller that delegates internally to a callee inherits no callee postcondition without public wording that binds the caller to it. A supported public delegation remains valid when its governing wording is explicit.

Distinguish producer-state guarantees from observer queries and permission (`may`) from obligation (`must`). Account for later registration, cleanup, and observation state. An example is illustrative unless an authority rule explicitly establishes broader semantics.

For trait bounds, identify downstream or public reachability. A bound on an exported type can support an `Implicit` public expectation despite missing prose; a bound on a private helper has no public use without a supported path. Missing documentation alone does not convert a downstream-observable public bound to `Incidental`.

For a visibility schedule, evaluate writer identity, write point, intervening operations, reader identity, reader region, and exact observation point separately at every endpoint and materially different loop iteration. A join or placement at one point does not prove a later visibility relationship.

For address and storage checks, name the public relationship represented by the predicate. A callback-local address does not by itself prove region residency or cross-call persistence. A proxy is partial evidence unless the contract requires the proxy itself.

For a private-layer predicate, name the public operation or result represented and give a concrete contract-conforming alternative that preserves that public result while making the private predicate fail. Internal feeding or platform placement is not an equivalence argument.

## Apply the label

For every non-documented label, list the profile rules actually inspected in `inspectedAuthorityRuleIds` and state the absent public wording in `missingPremise`. A missing premise is not a citation handle.

For `Documented`, quote the required authoritative wording in `decisiveClause`. The primary citation must establish that clause. A non-authoritative or contextual citation may remain when it does not contain the primary `decisiveClause`, but it cannot become the authority for the label. When several authoritative citations use different wording, preserve `citationDecisiveClauses` in citation order. For weak `substring`, `presence`, or `other` checks, record a concrete `passingCounterexample` that satisfies the predicate without proving the claimed relationship.

`IntentionalIncidental` requires an exact nearby source comment that explicitly records dependence on private mechanics. Cite the comment; do not infer author intent.

Use `Confirmed` only when the cited source establishes the label's
relationship. Use `Ambiguous` for `Implicit` and genuine uncertainty. A
non-authoritative citation may remain contextual evidence, but it cannot become
a fabricated authority to remove uncertainty.

# Calibration examples

| Predicate and contract context | Classification |
| --- | --- |
| `emit(values) == "0-3"` while the public contract permits any parseable nonempty spelling | `Incidental`. Passing entails validity, but the predicate independently checks only the chosen literal. |
| `parse(emit(values)) == values` with a promised round trip | `Documented`. |
| `parse(emit(values)) == values && emit(values) == "0-3"` | `Documented` for the round trip plus `Incidental` for the unspecified spelling. |
| `emit([]) == ""` when the contract explicitly requires the empty result | `Documented`. |
| A hand-constructed error reaches a getter | Judge downstream constructibility, fixture-value origin, and getter return separately. A getter promise cannot prove production construction. |
| A caller's wording says it fits or moves `T`, while a callee promises an exact byte length | Require caller-owned wording; internal delegation does not inherit the length promise. |
| An unsafe API's `Safety` precondition rejects misuse and the test expects a panic | The precondition constrains the caller, not the callee's panic behavior; use `Incidental` without separate public panic authority. |
| A whole-argument sequence comparison | Add a label for every independently constrained observed fact. This can include a documented argument presence and a private or incidental ordering when the predicate independently constrains both. |
| `unwrap_err()` followed by a subtype query | Assign rejection at the extraction and subtype at the later query; do not repeat generic rejection. |
| A singleton range | Find the syntax or constructor rule determining the sole semantic value; range semantics do not promise a lexical spelling. |
| A stepped or equal-endpoint range | Apply a documented general domain and stepping rule. Keep `Implicit` when the rule is inferred or a critical input precondition is absent. |

# Clarification and grouping policy

`Documentation clarification: ...` asks about an actionable public or maintainer-facing decision. Never request that private mechanics become public guarantees. `Undecidable with available evidence: ...` records bounded evidence uncertainty and remains ungrouped. `Documentation alignment: ...` records a resolved wording note and remains ungrouped.

Group a clarification by the governing public decision one answer can resolve, not by token similarity. A group title must remain true for every member while each site preserves its concrete source operation and original request.

- Missing required package configuration and a malformed manifest can share a group if one answer governs invalid manifest state.
- Keep unreadable, vanished, or absent manifests separate when availability or read timing could require another answer.
- Keep an unresolvable path separate from a target outside the workspace.
- Reuse the exact `id`, `question`, and `rationale` under `registered clarification groups:` across batches. A different question or rationale requires a different ID.
- Apply a response to the group only when it resolves every member. Keep a partial group open and record site-specific overrides for resolved members.
- A read-only [clarification-group-overlay.schema.json](schemas/clarification-group-overlay.schema.json) can present grouping for eligible compatible ungrouped requests. It changes presentation, not audit state or semantic evidence.

The manual clarification queue does not change classification counts. After an answer, update substantive judgment and remove the request; retain `Documentation alignment: ...` only for remaining wording work.

The viewer reports one group response separately from original request counts.
Its compact export contains only answered requests and preserves every original
file and line reference. Site overrides export as separate answered entries;
they do not imply that every group member shares the response.

# Compact submission and reuse rules

A fresh row supplies the assertion ID, actual outcome, `judgmentBasis: "predicateEvidence"`, labels, and `testPerspectives`. Each label supplies classification, a distinct observed fact, rationale, exact citations, observation strength, and applicable reasons. Native code derives evidence status from classification. Add `claimScope: "helpSurface"` for CLI help and `runtimeBehavior` for behavioral authority.

For `IntentionalIncidental`, include the exact comment evidence handle. For active uncertain control-flow or fallible candidates, set `candidateRole: "observation"`; native code derives `candidateDisposition: "included"`. Move fixtures, injected faults, and cleanup to initialization corrections.

Omit `callingTestIds` for a directly owned assertion. Add it only for a genuinely shared assertion with source-backed or agent-confirmed indirect callers. Use `unresolvedCallerReason` for a possible additional caller that still needs inspection. Provide `unlinkedReason` only when no caller is established.

To reuse an accepted row, include `reuseFrom` and one replacement per source label. The field itself explicitly confirms reuse. Repeat the classification and `observedFact`, replace `citationHandles` with nonempty current handles, and omit inherited semantic text. Provide caller attribution and `unlinkedReason` explicitly when the reused row needs them, with `unlinkedReason` only if no caller is established. Native validation rejects empty citation replacement.

When a source label has positional `citationDecisiveClauses` and all replacement citations share its single `decisiveClause`, pass `citationDecisiveClauses: []`. This directs validation to the label's common `decisiveClause`; omitting the field rejects changed citations.

Every handle must come from the active audit. Native code binds the submission
to the exact batch path supplied to `submit`. Multiple citations are separate
array entries, and citation-specific decisive wording must remain in citation
order.

`judgmentBasis: "predicateEvidence"` is mandatory. A worker may transport an
accepted semantic judgment, but path prediction, template interpolation, and
directory-wide classification never qualify as semantic review.

---
name: ss-test-audit
description: Audits test assertion sites against applicable internal or external contracts and emits a provenance-backed trace, scoped test inventory, and module-level evidence rates for a repository, path scope, or pull-request diff.
---

# ss-test-audit

Audit repository tests and distinguish what each assertion proves from what its applicable contract promises. `ss-ai` owns deterministic snapshot selection, inventory, evidence transport, batching, and validation. The agent selects evidence and classifies assertions.

The native workflow never assigns labels, copies labels between unlike predicates, or derives `Implicit` or `Incidental` from paths.

Treat native output as inventory and validation evidence, not semantic
authority. Read the tested source, owner, operation, and targeted contract
wording before classifying.

# Continuation gate

Check the latest transition receipt before ending a turn or emitting any final response:

1. If `finalResponseAllowed: true` and `nextAction: "complete"` came from the final `report`, emit the Stage 5 summary.
2. If an unrecoverable blocker requires user action, preserve durable state and report the failed operation and exact diagnostic as incomplete. Blockers include a concrete command, assertion, field, evidence, or environment error; stale state; conflicting accepted classification; confirmed missing test or `mockPredicateCrossCheck` mismatch; and explicit platform interruption.
3. Otherwise, immediately execute `nextAction` according to [Follow the current directive](#follow-the-current-directive). A saved checkpoint, corrected transient or agent error, audit size, candidate count, progress count, or user turn boundary is not a blocker.

Continue without stopping through:
`initialize` → bounded `review-candidates` pages → Stage 2 discovery reconciliation and optional `reinitialize` → `next-batch` → `submit` → `report` → `complete`.

Even when a pre-batch transition returns `nextAction: "report"` because no assertions remain, complete Stage 2 discovery reconciliation or record an unavailable-runner limitation before `report`. Retry the same compact submission only after diagnosing a submission failure. Resume the loop immediately after the retry succeeds.

# Scope

- Resolve one or more exact repository-relative `--scope-path` values from the requested crate, package, path, or module. They limit test and assertion inventory. The evidence index remains repository-wide plus explicitly selected sources, while `scopePaths` reports assertion coverage separately from indexed totals.
- Treat a local branch, base/head refs, or exact commits as the same immutable Git-diff mode. The head need not be checked out; local refs require no network. `--scope-path` is an additive filter.
- A GitHub or Azure DevOps pull-request URL is a shortcut to provider base/head inputs. Never use the provider merge commit. Native initialization keeps immutable head content, exact edited-line test selection, repository-wide head evidence, and deleted-test provenance. Production-only edits and pure renames produce an authoritative empty selection.
- A pinned comparison selects complete tests touched by exact edited lines. It
  does not widen the live inventory to untouched neighboring tests.
- Use a new empty state directory outside the repository. Reuse it only for the same audit. Reject incompatible utility schemas without migrating, editing, or interpreting their state.

# Evidence and classification contract

## Evidence boundary

Determine perspective and tested subjects from the tested operation, manifests and targets, project ownership, and supported entry points. Test directory names and diff-pruned caller lists are context, never classification rules.

| Perspective | Meaning | Admissible authority scope |
| --- | --- | --- |
| `internal` | Maintain an enclosed project or implementation boundary. | Admissible `external` or `internal` `behavioralDesign`, `implementation`, `cliHelp`, or `schema` evidence. |
| `external` | Exercise a supported external boundary. | Admissible `external` evidence only. Private implementation guides and internal schemas cannot govern it. |
| `unresolved` | The operation and authority evidence cannot establish perspective. | Use `Implicit` + `Ambiguous` for every label on the row, retain an open clarification or undecidable `reviewReason`, and do not infer a perspective. |

- Apply the narrowest applicable child document first, then ancestor-project guidance. Never apply sibling or unrelated project documents merely because search finds them.
- Give a shared assertion one row. Validate decisive evidence independently for every effective caller–subject pair and keep evidence eligible for another pair.
- `Documented` requires authoritative wording for the tested operation and scope. Declarations, names, conventions, Rustdoc examples, public examples, and private comments do not independently promise exact behavior.
- Search handles bind bounded source ranges and structural roles. If `previewTruncated` is true, use `evidence` and inspect the full range before citing it.
- The contract profile uniformly governs every batch through `subjectScopes` and `authorities[]`. Each authority repeats the top-level `interface` exactly and declares `documentationScope`, `purpose`, `sourceRoles`, subject scopes, applicability, and `unresolved` questions.

## Classification

Use one row per assertion site, with a nonempty deduplicated `labels` array. Add one label for each fact the predicate independently constrains; logical entailment never adds another label.

| Label | Use |
| --- | --- |
| `Documented` | Exact applicable authoritative wording governs the independently observed fact for every caller–subject pair. |
| `Implicit` | The applicable API, format, name, or convention plausibly guarantees the fact, but authoritative wording does not promise it. |
| `Incidental` | The row observes private mechanics, fixture state, or a permitted alternative for which no governing promise applies. |
| `IntentionalIncidental` | An exact nearby comment explicitly declares the private implementation dependency; cite the comment. The viewer renders this as `Incidental (intentional)`. |

Use `Confirmed` only when cited evidence establishes the relationship and `Ambiguous` for `Implicit` or genuine uncertainty. Never invent citations. Every fresh row uses `judgmentBasis: "predicateEvidence"`; path prediction, template interpolation, and directory-wide classification are blockers.

| `reviewReason` prefix | Requirement |
| --- | --- |
| `Documentation clarification: ...` | State an actionable wording, scope, perspective, or authority gap. Use it for `Implicit` rows unless undecidable and for rows that depend on profile `unresolved` items. Group repeated governing decisions with the matching registered `clarificationGroup`. |
| `Undecidable with available evidence: ...` | State the bounded evidence or profile uncertainty, preserve the provisional best-evidence label, and do not group the request. |
| `Documentation alignment: ...` | Record a post-answer wording note on a resolved non-`Implicit` row only; do not group it. |

On a shared row, whenever a caller's perspective or document scope prevents eligibility, name that caller in `reviewReason`.

Before authoring the contract profile in Stage 1 or classifying assertions in Stage 3, read [evidence-and-classification.md](evidence-and-classification.md).

# Stage 1: initialize an immutable audit

Use the absolute state directory. When resuming, retain that exact path and skip initialization only after verifying its `auditId`, repository, and snapshot summary.

Preserve literal PowerShell backslashes, `$`, and spaces with single-quoted
placeholders. Double every apostrophe inside substituted single-quoted text.

For Git diffs, preserve `selection.selectedTests[].reason` as denominator provenance and `selection.deletedTests[].reason` as deleted-test provenance only. Pass `--head-ref` directly. Add `--base-ref` when the integration base is known. Omit it only for one reliable configured non-mirror upstream or one distinct ancestor. Ask on ambiguous ancestors; never guess `main`, a mirror, or a stacked parent.

Use `--comparison merge-base` for refs and provider OIDs. Use `--comparison exact` for an explicit base-to-head range; full OIDs default to `exact`. Local `git` is required only for Git working trees.

For a pull-request URL, run [Resolve a pull request](commands.md#resolve-a-pull-request) once and retain its JSON across resumptions. Pass its `baseCommit` and `headCommit` with `--comparison merge-base`.

Author the strict contract profile using [contract profile and authority rules](evidence-and-classification.md#contract-profile-and-authority-rules). Run [Initialize](commands.md#initialize) with `--contract-profile-path` and every resolved `--scope-path`. Retain unsupported-language and parse-fallback diagnostics as coverage limits. Record `auditId`, source and contract-profile digests, counts including `candidateCount`, correction count, state paths, and diagnostics, then follow `nextAction`.

Persisted audit and inventory state use schema version 16, rubric version 5, contract profile version 3, candidate review version 2, submission version 4, report version 10, and comparison version 7. Use one utility version throughout an audit.

When `nextAction: "review-candidates"`, paginate [Review inventory candidates and corrections](commands.md#review-inventory-candidates-and-corrections) from `--offset 0`, advancing by `nextOffset` until `remaining == 0`. Review fallible, control-flow, and test-trait callback candidates. For confirmed `fixtureSetup`, `faultInjection`, or `cleanup` exclusions, write strict [inventory-corrections.schema.json](schemas/inventory-corrections.schema.json) and run `reinitialize` into a new state directory. Corrections are exclusion-only: never add missing tests or hide fixtures as `Incidental`. `reinitialize` replays only source-identical accepted work and returns another directive.

On a detected miscount or incompatible schema, preserve the old state. Run fresh `initialize` into a new empty state directory at the same immutable revision, select evidence again, and reclassify. Never copy old audit IDs, digests, handles, citations, or batches.

Initialization corrections apply only to exact scanner expressions at the
audited revision. Retain source, line range, `candidateRole`, excluded
disposition, stable ID, source digest, and reason in provenance.

A proven fixture false positive follows the correction path. A confirmed missing
test cannot use a correction: preserve state, stop the audit, and wait for a
scanner fix.

# Stage 2: inspect inventory and cross-check discovery

Never raw-dump `inventory.json` or `search-index.jsonl`. Use `next-batch`, `context`, and `search`.

Run an independent repository runner list operation in the audited checkout and manifest when available. Use [Rust discovery](commands.md#cross-check-rust-discovery) or [Cross-check Pester 5 discovery](commands.md#cross-check-pester-5-discovery), as applicable. Match the platform, including WSL for a Linux scope from Windows. If the matching runner or environment is unavailable, record a discovery limitation; do not install tools or execute arbitrary suites.

For a pinned diff, reconcile only `selection.selectedTests` and changed shared helpers without live selected callers. Keep `selection.deletedTests` as provenance. Ignore untouched neighboring runner rows and filter Rustdoc doctests out of the ordinary inventory comparison.

Stop before classification or reporting when a confirmed ordinary runner-only test lacks a native row, or when `mockPredicateCrossCheck` reports a source-marker versus inventoried-predicate mismatch. Preserve state and the exact diagnostic. Record a source-keyed revalidation list with `path:start-end:expression`, old ID, and disposition: `missing test`, `phantom test`, `phantom assertion`, `fixture correction`, or `mock predicate`. A fixed scanner requires fresh `initialize` in a new empty state directory and fresh evidence selection.

Continue after non-blocking `conditionalAssertion`, parse-fallback, unsupported-language, or nested-symlink diagnostics, retaining them as coverage metadata.

Count shared helpers, callbacks, and destructors once at definition. Preserve native caller links. Add `callingTestIds` only for semantically confirmed indirect callers. Provide `unlinkedReason` only when no caller is established. Do not attribute a production assertion merely because tests call a same-named method.

Treat Rustdoc inline examples as searchable documentation, never assertion
sites. Treat an intentional exclusion as valid only when the scanner supplies
an explicit diagnostic or a runner/platform rule explains it.

Reconcile any source-marker diagnostic before semantic work. A nonmatching test
list and an exact mock predicate count are separate checks; a clean runner list
cannot override a `mockPredicateCrossCheck` mismatch.

Read [discovery-reconciliation.md](discovery-reconciliation.md) for scanner rules, traversal behavior, candidate dispositions, and discrepancy recovery.

# Stage 3: classify assertions in batches

When delegating bounded evidence or classification work, use
`ss-test-audit-worker` and a coordinator-written file-backed assignment.
Materialize the assignment under the active audit state and pass only its
bounded bootstrap identity and path in the runtime prompt. The assignment must
follow [audit-assignment.schema.json](schemas/audit-assignment.schema.json) and
use `schemaVersion: 1`, `stateDir` (absolute state-directory path), `auditId`,
`batchPath` (immutable native `Batch` export), `batchFingerprint`,
`displayPath`, `contractProfilePath`, `submissionOutputPath`, `skillRoot`,
`executable`, and `authority` (the bounded role designation):

- `evidenceOnly`: the worker may gather and return evidence, but must not classify
  assertions or author a semantic submission.
- `semanticClassification`: the worker is explicitly authorized to classify
  the assigned immutable batch and write the contract-shaped submission.

Validate the completed assignment with [Validate an audit assignment](commands.md#validate-an-audit-assignment)
before dispatch, retain its SHA-256 digest, and pass only the assignment path,
that `assignmentSha256`, expected `auditId`, expected `batchFingerprint`, expected
`workerAuthority`, and the authoritative paths needed to validate it in the
minimal runtime bootstrap prompt. The worker independently verifies schema
validity and an exact digest match on the same bytes, then verifies that the
assignment's audit ID, batch fingerprint, and authority exactly match the
trusted bootstrap before reading any named input or writing
`submissionOutputPath`. A failed producer or consumer validation is an
input-contract blocker; do not reinterpret the envelope or fall back to inline
values.

A complete v1 assignment has this shape:

```json
{
  "schemaVersion": 1,
  "stateDir": "C:\\session\\audit-state",
  "auditId": "0123456789abcdef01234567",
  "batchPath": "C:\\session\\audit-state\\batch-0001.json",
  "batchFingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "displayPath": "C:\\session\\audit-state\\batch-0001.md",
  "contractProfilePath": "C:\\session\\audit-state\\contract-profile.json",
  "submissionOutputPath": "C:\\session\\audit-state\\submission-0001.json",
  "skillRoot": "C:\\skills\\ss-test-audit",
  "executable": "C:\\tools\\ss-ai.exe",
  "authority": "semanticClassification"
}
```

Preserve explicit `model`, `reasoning_effort`, and `context_tier` spawn
overrides on every primary or replacement `ss-test-audit-worker` dispatch. Never
put assertion sites, contract clauses, correction entries, evidence handles, or
classification lists inline in a dispatch prompt. The worker reads those
variable-sized values from the validated file-backed assignment and its named
artifacts. Retain `batchPath` unchanged; never reproject or replace it with an
inline excerpt.

For source-keyed revalidation, discrepancy follow-up, or an evidence-only
subset, write an immutable file-backed selection before delegation. Bind that
selection to the audit revision and exact audit selection identity, enumerate
the bounded source keys or batch subset there, and pass its path plus scalar
role identifiers to the worker. Do not enumerate assertion or contract lists in
the prompt. When a coordinator uses a native `revalidation-selection` contract,
validate its file with the [revalidation selection recipe](commands.md#validate-a-revalidation-selection)
before dispatch; otherwise use the audit's strict file-backed selection
artifact and validate its audit identity and source fingerprint before use.

Supply the authoritative absolute skill root, resolved absolute `ss-ai`
executable path, absolute state directory, and absolute skill-root paths to
every required guide, recipe, and schema, including
`evidence-and-classification.md`, `commands.md`, and
`schemas/compact-submission.schema.json`; do not send bare relative filenames.

Run [Export the next assertion batch](commands.md#export-the-next-assertion-batch), keeping count 25. Read `displayPath` with `view` or `view_range`. Retain `batchPath` unchanged; never project or reinterpret it with PowerShell scripts.

Read the exported contract profile and classify representative counterexamples before scaling: the same public fact in different directories, private detail beside a public fact, CLI help versus runtime behavior, and a genuinely undocumented outcome. Do not impose quotas or relabel by path or distribution.

For each assertion:

1. Confirm denominator membership. Exclude setup, fault injection, and cleanup through a correction plus `reinitialize`, not through `Incidental`.
2. State the weakest demonstrated outcome: subject, preconditions, observation point, and polarity.
3. Split independently constrained facts. Start after prerequisites established by setup, earlier extraction, `precedingRejectionObservations`, or earlier rejection/type-narrowing assertions. Do not double-count nested expectations.
4. Identify the tested operation, subjects, effective callers, `testPerspectives`, and applicable hierarchical document scopes. Inspect full `subjectScopes`, especially when `testPerspectiveHintsTruncated`.
5. Find a verbatim `decisiveClause` in admissible normative authority bound to the tested operation. Examples, unbound callees, and illustrative comments cannot replace it.
6. Ask whether a contract-conforming implementation can fail the predicate. For weak `substring`, `presence`, or `other` `Documented` observations, provide a concrete `passingCounterexample`.
7. Assign labels, `observationStrength`, `claimScope`, `inspectedAuthorityRuleIds`, `missingPremise`, `reviewReason`, and any `clarificationGroup`. Group against `registered clarification groups:` in `displayPath`.
8. Verify citations, pair eligibility, caller attribution, unresolved-caller reasoning, and review/group consistency. Omit `callingTestIds` for directly owned assertions.

Use [Search evidence](commands.md#search-evidence) for independent lookups in one call with repeated `--query`; terms within a query are AND terms. Use `context` for owner and timing and `evidence` for complete truncated ranges.

Search for the tested operation, governing declarations, trait implementations,
and inherited contracts. A missing result after reasonable targeted queries can
support a non-documented explanation, but one empty query does not prove that no
promise exists.

Keep uncertainty attached to each label. One label's `Confirmed` status does
not make another label certain, and an inherited external convention is not a
citation until its exact source appears in the evidence index.

Use whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file) to write [compact-submission.schema.json](schemas/compact-submission.schema.json). Copy the exact `batchFingerprint` and `evidenceHandle` values. For reuse, supply explicit `reuseFrom`, `equivalenceConfirmed: true`, and nonempty replacement `citationHandles`. Add `unlinkedReason` only when no caller is established. Submit with [Submit a compact row batch](commands.md#submit-a-compact-row-batch), then immediately read `nextBatch.displayPath` after `continue`.

`advance`, `record-batch`, and repeated `next-batch` are recovery or inspection operations, not the normal submission loop.

## Follow the current directive

After `submit`, report progress as `Classified C of T assertions; R remain. The batch completed N sites.`

| `nextAction` | Execute immediately |
| --- | --- |
| `review-candidates` | Review the next bounded page at the returned offset until `remaining == 0`; collect confirmed exclusions. |
| `next-batch` | Finish candidate review and discovery reconciliation. If a reviewed exclusion requires `reinitialize`, run it and follow the receipt's `nextAction`; otherwise export the assertion batch. |
| `continue` | Read the returned or top-level `displayPath`, retain its `batchPath`, and classify it in the same invocation. After recovery-only `record-batch`, call `next-batch` instead. |
| `report` | Run Stage 4. First finish Stage 2 when a zero-assertion pre-batch transition caused this directive. |
| `reviewCounterexamples` | Review every `counterexampleReviewSample` assertion, write the semantic review, and rerun `report --semantic-review-path`. |
| `reinitialize` | When `report` returns this directive for `pathPredictedJudgment` or `templatedJudgment`, or semantic judgments need revision, run a fresh `initialize` in a new empty state directory and freshly select semantic evidence instead. When a reviewed exclusion-only inventory correction applies, run `reinitialize` into a new empty state directory and follow the returned `nextAction` rather than assuming a batch remains. |
| `complete` | Emit the completed summary only when final `report` set `finalResponseAllowed: true`. |

## Recover from failure

Correct diagnosed row defects before retry. Stop without overwriting state on stale state or conflicting accepted classification. If export failed after journal insertion, replay the identical compact submission with the original machine batch; insertion is idempotent.

Only a continuation-gate blocker authorizes an incomplete response. Preserve the failed operation, exact diagnostic, durable state, last successful directive, and corresponding batch for resumption.

# Stage 4: validate and emit reports

Run [Emit final reports](commands.md#emit-final-reports). `nextAction: "reviewCounterexamples"` is not complete.

Resolve every high-priority `consistencyDiagnostics`, including `missingClarificationRequests`. Treat medium and low diagnostics as calibration prompts. A repeated short rationale still needs a discriminating premise. Never edit a completed journal or report: revise judgments with a fresh `initialize` in a new empty state directory and freshly selected evidence.

Investigate broad citation reuse, one rationale used for unlike predicates, and
analogous predicates with different labels. Revise only after selecting fresh
evidence against the immutable snapshot.

For `counterexampleReviewSample`, write [semantic-review.schema.json](schemas/semantic-review.schema.json) with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file). Copy `auditId`, snapshot, and `judgmentJournalSha256`; cover every sampled assertion and rerun `report --semantic-review-path`. Fresh `initialize` in a new empty state directory is required when an alternative invalidates a judgment or for `pathPredictedJudgment` and `templatedJudgment`; semantic review cannot waive that reselection.

Review `manualClarificationReview` independently of label agreement. Never relabel solely to close the queue.

Treat `missingClarificationRequests` as high priority when `Implicit`
assertions or nonempty profile `unresolved` items produce no open
`Documentation clarification:` or `Undecidable with available evidence:`
requests.

The report delivers:

| Artifact | Content |
| --- | --- |
| `summary.md` | Human-readable module totals, rates, no-assertion tests, incidental-only tests, and scan diagnostics. |
| `summary.json` | Machine-readable [summary.schema.json](schemas/summary.schema.json) aggregate. |
| `details.md` | Human-readable assertion trace, inventory, and diagnostics. |
| `details.json` | Machine-readable trace, inventory, and diagnostics. |
| `index.html` | Self-contained offline `file://` Explore/Clarify viewer with local-only clarification export. The complete UI behavior is in [docs/design.md](docs/design.md#offline-viewer-behavior). |

Keep these rate labels exact:

- `No explicitly documented promise = no Documented label`
- `No applicable contract check = only Incidental or IntentionalIncidental labels`

Always show numerators and denominators. Label totals overlap and may exceed the assertion total. Never call these rates quality scores. Quote `noCountedAssertionTests` from the receipt or use `details.json` when truncated.

Read per-module rate counters only from the generated `summary.json`; the
report receipt counters aggregate different denominators.

# Stage 5: summarize the execution

Use the successful report receipt for paths; never infer report paths under the state root.

Emit the summary in this order: audit identity; repository, scope, and revision; coverage totals; classification totals; rates; inventory gaps; diagnostics; and artifact paths including `viewerPath`.

Include checkout-independent content and index digests, tool and rubric versions, test and assertion totals, classification totals, module rates, corrections, consistency diagnostics, discovery cross-check, language coverage, and every material scan diagnostic or unsupported form.

Quote these receipt counters directly: `noCountedAssertionCount`, `unlinkedAssertionCount`, `fallibleValueCheckCount`, `clarificationRequestCount`, `clarificationGroupCount`, `undecidableReviewCount`, `conditionalAssertionCount`, `diagnosticCount`, and `incidentalOnlyCount`. Read `noApplicableContractCheckCount` and `noApplicableContractCheckRate` from `summaryJsonPath` per `modules[]`; do not confuse them with receipt-wide counters. Do not open the full trace unless detailed validation requires it.

Check `$LASTEXITCODE` at each direct native process boundary. In rare PowerShell recovery, normalize arrays with `@(...)` and use `.Contains()` for literal checks when Rust backticks are present. Never omit smoke tests, unlinked shared assertions, parse fallbacks, or unsupported forms to make coverage appear complete.

Use the same field set as `summary.json` in the conversational summary. Treat
`details.md` and `details.json` as the trace, inventory, and diagnostics, not
as the aggregate summary.

# Comparing completed audits

Run [Compare completed audits](commands.md#compare-completed-audits) only on complete states. Report content, index, tool, and rubric identities plus the transition matrix. Never choose a winner from net percentages.

Review prioritized differences in this order: contract profile mismatch; denominator and correction membership; authority-policy transitions; unmatched sites and evidence sufficiency; observed fact, decisive clause, and observation strength; candidate roles; caller-set drift; test-gap drift; and `testPerspectiveDifferences`. Verify the tested operation and each effective authority rule against its cited passage on both sides before interpreting label or rate changes. Inspect sampled agreements as well as differences. Group private-layer differences by the claimed public operation, not repeated rationale.

Resolve receiver types and fixture preconditions before comparing a policy
difference. A changed profile digest alone is not a policy diagnosis.

Follow [docs/evaluation.md](docs/evaluation.md) only when changing scanner behavior, schemas, or the rubric. Ordinary completed-audit comparisons do not require the evaluation procedure.

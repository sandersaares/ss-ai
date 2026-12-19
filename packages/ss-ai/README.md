# ss-ai

Shared native operations for this repository's skills on Windows and Linux.
Install or upgrade the executable and source-linked skills together by running
`Install.ps1` from this repository.

## Prerequisites

Use Rustup and Cargo with the repository's `rust-toolchain.toml`, and keep
Cargo's configured installation binary directory on `PATH`. Windows requires
the Visual Studio C++ build tools and Windows SDK for the MSVC host toolchain.
Linux requires a native C/C++ compiler and linker. Cargo builds mimalloc.
GitHub operations require an authenticated `gh`; Azure DevOps operations require
an authenticated `az` OAuth session. Test audits of Git working trees require a
local `git` executable resolvable where `ss-ai` runs; non-Git directories do not
require Git.

Setup runs `cargo install --path` with `--locked` from the repository root.
Cargo uses its configured per-user installation location. Setup verifies
that the executable found through `PATH` matches the Cargo build's bytes, then
invokes `ss-ai --version` before changing skill links.
Re-run setup between skill runs to upgrade, including when the package version
is unchanged. Existing non-link skill installations remain untouched.
Setup optimizes the installed executable for the local CPU; do not copy it
between machines with different CPU capabilities. Re-run setup on the destination
machine to rebuild for its CPU. Normal builds and CI do not use this
installation-only optimization.

## Commands

Every input is named. Commands emit one UTF-8 JSON object on stdout after
success, except `--help` and `--version`. Failures return a nonzero exit status.
Most write diagnostics to stderr without a JSON result. Publication commands
also emit durable partial outcomes when a transaction needs intervention.

Phase 1 focus-area leaf work uses
`workflow prepare-focus-area-leaf-batch`,
`validate-focus-area-leaf-batch`,
`record-focus-area-leaf-dispatch`, and
`reconcile-focus-area-leaf-batch`. The commands persist an immutable typed
manifest and a sibling ownership journal, bound dispatch ownership to 16
concurrent slots, require the exact `attemptToken` returned by `intent` for
later ownership transitions, distinguish incomplete observations from
verified repair evidence, and emit `FocusAreasContinuation` schema version 2
only after drain and durable reconciliation.

```powershell
ss-ai review select --repository-url "{{REPOSITORY_URL}}" `
  --session-id "{{SESSION_ID}}" --state-path "{{STATE_PATH}}" `
  --claim-message "{{CLAIM_MESSAGE}}" --selection-mode "{{SELECTION_MODE}}"
ss-ai review confirm --state-path "{{STATE_PATH}}"
ss-ai review check --state-path "{{STATE_PATH}}" `
  [--publish-to-closed-pull-request]
ss-ai review complete --state-path "{{STATE_PATH}}" `
  --reviewed-source-commit "{{REVIEWED_SOURCE_COMMIT}}"
ss-ai reviewer register --url "{{PR_URL}}"
```

To abandon a confirmed reservation after its pull request has closed:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai review abandon --state-path "{{STATE_PATH}}"
```

| Input | Contract |
| --- | --- |
| `REPOSITORY_URL` | HTTPS GitHub or Azure DevOps repository browser URL without credentials, query, or fragment. Supplied once to `review select` and persisted in `STATE_PATH`. |
| `SESSION_ID` | Nonempty primary-session identifier containing only ASCII letters, digits, `.`, `_`, `:`, and `-`. Supplied once to `review select` and persisted in `STATE_PATH`. |
| `STATE_PATH` | Absolute path to a fresh session-state journal for selection; the same path for confirmation, check, and completion. |
| `CLAIM_MESSAGE` | Nonempty announcement following the caller's communication policy, without a protocol marker. Supplied once to `review select` and persisted in `STATE_PATH`. |
| `SELECTION_MODE` | `available` selects unassigned work and is the default. `assigned` requires an assignment without an active submitted review. Supplied once to `review select` and persisted in `STATE_PATH`. |
| `PUBLISH_TO_CLOSED_PULL_REQUEST` | Optional `review check` authorization after the ordinary review workflow has explicitly approved publication onto a closed pull request. |
| `REVIEWED_SOURCE_COMMIT` | Exact final reviewed source revision from the maintained review artifacts. Required for `review complete`. |
| `PR_URL` | Browser URL of the pull request to register on. |

For Azure DevOps, pass optional `--tenant "{{TENANT}}"` on `review select`
(reservation follow-ups infer it from the journal through `--state-path`) and
separately on `reviewer register` when explicit tenant selection is needed;
`TENANT` is the organization's configured Azure tenant. Registration also accepts explicit
`--platform`, `--organization`, `--project`, `--repository`,
`--pull-request-id`, and `--collection-url` coordinates. Platform values are
`gitHub` and `azureDevOps`. Without a URL, platform, organization, and a positive
pull request identifier are required; GitHub also requires repository.
Explicit project, repository, collection URL, and pull request identifier
override the corresponding URL coordinates. Azure DevOps can resolve a
missing project/repository from collection and pull request identifier.

Read selection results' `status`, `target`, and `diagnostics`. `claimed`
requires checkout preparation, then confirmation. A replacement `claimed`
requires its own preparation. `confirmed` proceeds directly to `ss-review`.
`check` verifies the active reservation immediately before publication without
changing its persisted status. It checks target availability and active-claim
ownership without reapplying candidate selection criteria such as reviewer state
or commit recency. When the pull request is closed, the caller's active claim
is present and uncontested, and `--publish-to-closed-pull-request` is omitted,
`check` returns `targetClosed` while keeping the persisted journal `confirmed`
so callers can either authorize closed-PR publication or abandon the
reservation. When the validated journal already records terminal `abandoned`
for the matching session, repository, mode, and identity, `check` returns
`abandoned` read-only so resumption can finish updating local state without
replaying cleanup.
`--publish-to-closed-pull-request` relaxes only the closed-target check;
ownership and source-bound evidence remain required.
`abandon` releases a `confirmed` reservation after its pull request has closed
without requiring `--claim-message`: it verifies ownership, deletes the owned
active claim comment if still present, and records `abandoned` without creating
a completion marker.
`complete` changes the owned active marker to completion evidence bound to the
exact final reviewed source revision
after the full review workflow finishes. `noCandidate` means this single-repository selection operation has no candidate;
an orchestrating skill can run a fresh operation for another repository.
Errors require the calling skill's human-input procedure; do not automatically
repeat a possibly successful write.

Registration returns `platform`, `pullRequestUrl`, `status`, and `identity`.
Status is `added`, `alreadyRegistered`, or `selfIsAuthor` (GitHub only).
It does not cast an approval. Preserve the calling review workflow's handling
of registration permission failures.

## Cargo inventory

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai cargo inventory --workspace-manifest "{{WORKSPACE_MANIFEST}}" `
  --output-path "{{OUTPUT_PATH}}"
```

`--workspace-manifest` selects a Cargo workspace manifest or its directory and
defaults to `./Cargo.toml`. Without `--output-path`, the command emits the
complete versioned inventory on stdout. With an output path, it atomically
publishes the inventory and emits a summary with absolute `outputPath`,
`memberCount`, and `dependencyCount`. The destination must not alias a scanned
manifest. Readers can retain an opened complete version during replacement.
The inventory is local and does not initialize provider authentication.
Oversized inline inventories spill to a pretty-printed file unless callers
publish with `--output-path`; `--spill-dir` overrides the spill directory.
`cargo query --inventory-path PATH` filters the persisted inventory by section,
crate, and dependency and returns byte-bounded pages.

Query pages use an `items` array. Dependency rows preserve declaration `style`,
`defaultFeatures`, and `sameWorkspace` values. Root-package dependency sections
belong to `crate-deps`; only `workspace.dependencies` belongs to
`workspace-deps`. Oversized query pages use the same spill behavior and accept
`--spill-dir`.

## Spill files

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai read-spill --path "{{SPILL_PATH}}" --offset 0
```

`read-spill` reads one valid UTF-8 chunk from a spill file. `--offset` is a
zero-based byte offset, and `--max-bytes` requests between 1,024 and 16,384
source bytes with a default of 12,288. Pages contain `path`, `offset`,
`nextOffset`, `totalBytes`, `complete`, and exact `content`; serialized JSON
stays within 16 KiB. Continue at `nextOffset` until `complete` is `true`.

## Test audit commands

The test audit inventories assertion sites and relates them to applicable
contract evidence. It classifies each tested operation relative to each caller
and tested subject, then requires decisive eligible evidence for every
applicable caller–subject pair. Internal-scope evidence can support an
internal pair without governing a separate external pair on the same assertion.
The ordinary lifecycle initializes an
immutable audit, searches and reads evidence, exports a bounded batch, submits
its classifications, repeats
for remaining batches, and then publishes final reports. See the
[test audit design](../../skills/ss-test-audit/docs/design.md) for the workflow
and classification boundaries.

Path placeholders in this PowerShell example are literal single-quoted values;
double any apostrophe in a substituted path.

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai test-audit initialize --repository-path '{{REPOSITORY_PATH}}' `
  --scope-path '{{SCOPE_PATH}}' `
  --base-ref '{{BASE_REF}}' `
  --head-ref '{{HEAD_REF}}' `
  --comparison '{{COMPARISON_MODE}}' `
  --contract-profile-path '{{CONTRACT_PROFILE_PATH}}' `
  --state-directory '{{STATE_DIRECTORY}}'
ss-ai test-audit search --state-directory '{{STATE_DIRECTORY}}' `
  --query '{{QUERY_ONE}}' --query '{{QUERY_TWO}}' `
  --kind "{{EVIDENCE_KIND}}" --limit 50
ss-ai test-audit context --state-directory '{{STATE_DIRECTORY}}' `
  --assertion-id "{{ASSERTION_ID}}"
ss-ai test-audit evidence --state-directory '{{STATE_DIRECTORY}}' `
  --evidence-handle "{{EVIDENCE_HANDLE}}"
ss-ai test-audit next-batch --state-directory '{{STATE_DIRECTORY}}' `
  --output-path '{{BATCH_PATH}}' --count 25
ss-ai test-audit prepare-assignment --state-directory '{{STATE_DIRECTORY}}' `
  --batch-path '{{BATCH_PATH}}' `
  --contract-profile-path '{{CONTRACT_PROFILE_PATH}}' `
  --skill-root '{{SKILL_ROOT}}' `
  --authority semantic-classification `
  --submission-output-path '{{SUBMISSION_PATH}}' `
  --output-path '{{ASSIGNMENT_PATH}}'
# Run submit for each batch after preparing its compact classification rows.
ss-ai test-audit submit --state-directory '{{STATE_DIRECTORY}}' `
  --batch-path '{{BATCH_PATH}}' --submission-path '{{SUBMISSION_PATH}}' `
  --output-path '{{NEXT_BATCH_PATH}}' --count 25
# Run report when the current transition says report.
ss-ai test-audit report --state-directory '{{STATE_DIRECTORY}}'
# Compare two completed runs without choosing a ground truth.
ss-ai test-audit compare --left-state-directory '{{LEFT_STATE_DIRECTORY}}' `
  --right-state-directory '{{RIGHT_STATE_DIRECTORY}}'
```

`initialize` requires a new, empty state directory outside the repository and
accepts repeated `--scope-path` inputs; omitting scopes selects the repository.
Scope paths limit the test and assertion inventory. The evidence index covers
repository-wide text under the normal traversal exclusions plus explicitly
selected source, so a narrow inventory scope can still search out-of-scope
contracts.

`prepare-assignment` writes schema-version-1 `audit-assignment.json` atomically
and returns its path and SHA-256 digest. The assignment binds the active audit,
exact exported batch fingerprint, display companion, contract profile, installed
skill root, current executable, and worker authority. `evidence-only` emits a
null submission path and rejects `--submission-output-path`;
`semantic-classification` requires that path.

Omit all ref and commit inputs for the ordinary working-tree audit. Supplying
`--head-ref` selects a Git diff without requiring that ref to be checked out.
Add `--base-ref` for an explicit integration base. `--comparison merge-base`
(the ref-mode default) compares the merge base to head; `--comparison exact`
compares explicit endpoints directly and is the full-OID default. When
`--base-ref` is omitted, native code
uses a non-mirror configured upstream or one distinct ancestor branch; it
fails rather than silently choosing among stacked or otherwise ambiguous
bases. Exact full-OID mode remains available through `--base-commit` plus
`--head-commit`.

GitHub and Azure DevOps pull requests are shortcuts to those same endpoints:
the skill resolves source and target commits, verifies repository identity,
and initializes a full-OID `merge-base` comparison. The provider endpoints are
not audited as a raw exact range. Local refs never contact a remote. Native initialization indexes repository-wide head evidence but
discovers tests only in changed files, then retains complete live tests whose
declarations, attributes, or bodies intersect exact edited lines. Diff context
does not select a test. Deletion-only edits use old-side spans to select
surviving head tests; tests wholly absent from head remain separate deleted-test
provenance. Pure renames do not select tests. An empty selection stays empty.

Optional `--correction-path` accepts a strict inventory-correction record for
an exact revision, source range, scanner expression, and explanatory reason
when syntax cannot distinguish a fixture extraction. Corrections apply only
during initialization and remain in immutable inventory provenance.

`initialize` atomically publishes the immutable inventory and line index, then
returns source revision, audit identity, snapshot digest, counts (including
`candidateCount`), `nextAction` (`review-candidates`, `next-batch`, or
`report`), `finalResponseAllowed: false`, and `directive`. Git
repositories retain a full commit ID. Other local repositories use
`unversioned` revision metadata and still bind every indexed file to a SHA-256
digest.

`review-candidates` exports one bounded page of ambiguity candidates (default
25, configurable with `--offset` and `--count`, 1 to 25, and may export fewer
rows to stay within the serialized byte budget while always exporting at least
one row) and returns `candidateCount`, `offset`, `pageCount`, `remaining`,
`nextOffset`, `nextAction` (`review-candidates` while more pages remain,
otherwise `next-batch` or `report`), `finalResponseAllowed: false`, and
`directive`.

`search` splits each query on whitespace and folds ASCII case. Every term may
occur anywhere in a result's path or excerpt. Double embedded apostrophes in
the single-quoted placeholders. Repeating `--query` performs independently
bounded lookups in one invocation against the same immutable audit snapshot, up
to ten queries. Evidence kinds are
`documentation`, `publicDeclaration`, `traitImplementation`, `test`, and
`source`. `next-batch` exports no more than
25 unclassified source sites and may export fewer to fit the byte limit.
For each `continue` receipt, classify the returned batch and submit it using
the [compact payload recipe](../../skills/ss-test-audit/commands.md#submit-a-compact-row-batch).
For `report`, run the report and check for `nextAction: "complete"` and
`finalResponseAllowed: true`.

For recovery or low-level inputs, `record-batch` validates the exact audit and
snapshot, unique assertion IDs, category-specific evidence, indexed citations,
and known or explained shared callers. Identical records are idempotent.
`advance` combines `record-batch` and `next-batch` in one process and returns
both the durable record summary and the next batch path.
`submit` is the preferred agent path: it accepts compact schema-backed rows plus
snapshot-bound evidence handles, builds the canonical classification batch, and
then commits the journal before exporting the next batch. Compact reuse requires explicit
equivalence confirmation plus citation and caller replacements. Fresh rows
record predicate-evidence provenance, inspected authority rules, and the
missing applicable premise for non-documented conclusions. Paths and templates
cannot assign semantic labels.
Pre-batch and mutation transitions return top-level `nextAction`
(`review-candidates`, `next-batch`, `continue`, or `report`) and
`finalResponseAllowed: false`. The final report returns `nextAction: "complete"`
and `finalResponseAllowed: true`. Transition receipts also return a concrete
`directive`; non-final directives require continuing immediately and never
treating progress or pagination boundaries as a turn boundary. These fields
prevent progress updates, candidate review pages, or round batch boundaries
from being mistaken for workflow completion.

Independent evidence queries can share one `search` invocation.

Read-only `search`, `review-candidates`, and `next-batch` validate the
immutable state files but do not rehash every audited source. `reinitialize`,
`record-batch`, `advance`, `submit`, and `report` verify current hashes before
accepting a mutation or emitting final reports. Working-tree audits re-read the
working tree; pinned Git-diff audits rehash their retained immutable head
bytes.

Open the returned `displayPath` for assertions and nearby source. Retain the
JSON record at `batchPath` unchanged for `submit --batch-path`. For transition
receipts, find the equivalent paths under `nextBatch`.

`noCountedAssertionCount` and `incidentalOnlyCount` count tests;
`unlinkedAssertionCount` and `fallibleValueCheckCount` count assertion sites;
`conditionalAssertionCount` and `diagnosticCount` count diagnostic records.

Final reports standardize paired human and machine artifacts:
`summary.json`/`summary.md` carry the versioned audit summary, while
`details.json`/`details.md` carry matching assertion-trace, test-inventory, and
diagnostic sections. Details use `assertionTrace`, `testInventory`, `diagnostics`,
`corrections`, and `consistencyDiagnostics` as their section names. Summary identity includes repository,
revision, scope paths, indexed files, language totals, and an optional pinned
`selection` record. That record exposes the merge base, head, exact changed
lines, selected live tests, and separate deleted-test provenance. The report also
records checkout-independent content/index digests plus tool and rubric versions.
`details.json` is the canonical machine-readable assertion trace and test
inventory. `compare` requires two complete states and reports source-based
label-set transitions, per-label observed-fact, evidence, and authority drift,
caller-set drift, and test-gap membership without selecting a ground truth.

Rust caller attribution comes from direct syntax in test functions. Production
invariants and method names are not promoted to shared assertions, while
free helpers called by tests and test-owned callbacks remain inventoried.
Recognized panic-expectation helper calls count once without counting the
deliberately triggered panic inside their argument.
`assert_eq_size!`, constrained empty generic helper invocations, and selected
test-context `expect(...)` value-presence checks are inventoried. Common lock,
pointer, join, ownership, and fixture extraction calls remain excluded.
Rustdoc inline examples remain searchable API-documentation evidence with their
complete source range, but never become tests or assertion sites, including
ignored, no-run, compile-only, and panic-expected examples.

`report` rejects incomplete classification and publishes the artifacts together
in one generation beneath `reports`. Open the successful receipt's
`summaryJsonPath`, `summaryPath`, `detailsJsonPath`, `detailsPath`, and
`viewerPath`. `index.html` is a self-contained evidence viewer with source,
test/assertion markers, filters, classification reasoning, and exact evidence
passages. It embeds audited source from scoped files and works without a server
or a live checkout. The detail trace has one row per assertion. The test
inventory retains direct and shared assertion IDs, including tests without
counted predicates.
Profile authorities distinguish behavioral design, implementation, and CLI
help by interface and purpose. CLI help is snapshot-bound evidence with command
and build provenance; native code never executes audited code. Checked-in help
declarations must state execution limitations. Help can prove the displayed
surface, not runtime parser acceptance.

A profile-backed report can return `reviewCounterexamples` after structural
coverage. The reviewer supplies a semantic review for the bounded
`counterexampleReviewSample`, then reruns `report` with
`--semantic-review-path`. The review includes the report receipt's
`judgmentJournalSha256`; native code retains and embeds the accepted record.
Plain later reports and completed-audit comparisons reuse only that exact
review. Path-predicted and templated judgments instead return
`reinitialize` and require fresh semantic evidence selection.

Use `test-audit render-viewer` to rewrap a compatible schema-10 report's
existing embedded data in the current offline viewer without rereading the
checkout or changing the audit records.
All rates are descriptive; the command does not score test quality. Rust is
parser-backed; named non-Rust profiles are heuristic, and diagnostics preserve
the exact coverage boundary.

Persisted audit state and inventory use schema version 16 with rubric version 5.
Classification submissions use schema version 4. The final summary, details,
and comparison records use schema versions 10 and 7. Contract profiles use
schema version 3. New utility versions
reject older state without editing or migrating it. To recover an audit whose
snapshot contains a scanner miscount, retain the old directory, initialize a new
directory at the same immutable revision, and replay accepted semantic judgments
only after fresh evidence searches against the new snapshot.

## Git commands

```powershell
ss-ai git diff --repository-path "{{REPOSITORY_PATH}}" `
  --old-commit "{{OLD_COMMIT}}" --new-commit "{{NEW_COMMIT}}"
ss-ai git parse
ss-ai git path --value "{{GIT_PATH}}"
```

| Input | Contract |
| --- | --- |
| `REPOSITORY_PATH` | Local Git repository holding the compared commits. |
| `OLD_COMMIT`, `NEW_COMMIT` | Full Git commit object IDs, not branch names or revision expressions. |
| `git parse` standard input | Complete UTF-8 unified Git diff, with `a/` and `b/` side prefixes. |
| `GIT_PATH` | Git path text, optionally C-quoted; `--side-prefix` removes one `a/` or `b/` prefix. |

`diff` returns `oldCommit`, `newCommit`, and `files`. `parse` returns `files`.
Each file contains `path`, nullable `previousPath` (only for a rename),
`status` (`added`, `modified`, `deleted`, or `renamed`), and `hunks`.
Each hunk contains unsigned `oldStart`, `oldCount`, `newStart`, and `newCount`;
an absent side has a zero count. Mode-only and binary changes have empty
hunks. `path` returns a `path` string. Empty comparisons use `files: []`.

Read these results only after a successful exit. Missing commits, ambiguous
paths, invalid UTF-8, and incomplete hunk bodies fail explicitly.
The comparison reads committed objects without changing the checkout.
It reports commentable ranges, not an approval decision or a complete
automatic-reapproval assessment.

## Local review context

`ss-ai context create` collects a pull request from its URL or explicit
coordinates and writes an immutable capture and authorship sidecar under the
requested output directory and prefix. A comparison path binds the refresh to
the same pull request and reuses matching classification decisions. The JSON
result contains bounded counts and change summaries. Creation does not publish
comments or change approvals.

`ss-ai context set-authorship` records a classification batch using either
`--classification` or `--classification-path` against the current effective
capture state. The
[classification recipe](../../skills/ss-review/pwsh-calls/classify-comment-authorship.md)
describes the batch and read-then-write process. Classification JSON must not
contain duplicate or ASCII case-variant property names. The capture itself remains unchanged.

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai context prepare --path "{{CONTEXT_PATH}}" --request-path "{{REQUEST_PATH}}" `
  --input-diagnostics-path "{{INPUT_DIAGNOSTICS_PATH}}" --query metadata --field title
ss-ai context read-saved --request-path "{{REQUEST_PATH}}"
```

| Input | Contract |
| --- | --- |
| `CONTEXT_PATH` | Local canonical pull request capture. |
| `REQUEST_PATH` | New path for the saved query and its continuation state. |
| `INPUT_DIAGNOSTICS_PATH` | Private input-diagnostics record for the worker. |

Saved reads replay the last page unless `--next` explicitly advances it.
`--restart` binds the same selectors to current evidence after a capture changes.
The read and preparation commands do not contact a provider. Their pages contain at most 16 KiB of
serialized UTF-8 output including the final newline; long text continues at
UTF-16 code-unit offsets. Literal search compares Unicode single-character
case equivalents without normalization or multi-character expansion. The skill's
`pwsh-calls/query-pr-context.md` describes the selection and consumption of
bounded pages.
`--query metadata` accepts exactly one `--field` in each request; issue another
saved request when another field is needed.

## Local finding workflow

The `workflow` commands maintain finding artifacts, finding plans, audit records,
and approved projections without provider authentication. A finding artifact
stores a reviewer's recommendations and their lifecycle state. Finding plans
describe proposed operations on findings.
The reviewer's file-group journal records the worker's coverage progress and
assessments; it is separate from the session-state and host journals.
`fileGroupJournal` schema version 7 retains `assignedGroupIds`, durable
`pendingWriteups`, `repairWriteupIds`, and `detectionStatus`. `assessmentBatch`
schema version 3 carries `pendingFindings`, while reviewer artifacts use schema
version 3 with tool-owned `writeupReceipts` and no reviewer-level status field.
Review startup combines artifact initialization, journal initialization, and
the first group claim:

```powershell
ss-ai workflow start-review --output-directory "{{DIRECTORY}}" `
  --reviewer-id "{{REVIEWER_ID}}" --focus-area "{{FOCUS_AREA}}" `
  --inventory-path "{{INVENTORY_PATH}}" --file-groups-path "{{GROUPS_PATH}}" `
  --queue-path "{{QUEUE_PATH}}" --resume
```

`complete-review-batch` accepts `--claim-next` and
`--complete-when-exhausted`. Exhausting a shard signs off Phase 2B by setting
`detectionStatus: "complete"` even when it retains pending writeups. A resumed
already-exhausted shard can use `complete-review-detection`. A batch with new
`pendingFindings` allocates stable writeup identifiers once; retries recover
them. `validate-review-work --phase detection` verifies the whole-manifest
Phase 2B barrier. After detection signoff, `list-pending-writeups` exposes
compact identifiers and `get-pending-writeup` reads one assessment. The list
defaults to 25 entries and exposes stable cursors and completion. `enqueue-writeup`
adds a completed-group repair or clarifies an existing pending assessment.

The writeup append path supplies `--queue-path` and `--writeup-id`; reviewer
artifacts reject unreceipted appends. It publishes the finding and a
`{ writeupId, findingId, contentSha256 }` receipt before marking the journal
writeup materialized. Identical interrupted retries recover the original
finding; conflicting content is rejected. `validate-review-work --phase
writeups` requires every pending writeup to be materialized and a one-to-one
bijection among batch and repair identifiers, journal entries, receipts, and
findings. It rejects an artifact-first receipt until the same staged payload is
replayed to update the journal. See the
[finding-plan guide](../../skills/ss-review/data-guides/finding-plans.md) and
[review-coverage guide](../../skills/ss-review/data-guides/review-coverage.md)
for the record formats. For example:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow initialize-finding --output-directory "{{DIRECTORY}}" `
  --reviewer-id "{{REVIEWER_ID}}" --focus-area "{{FOCUS_AREA}}"
ss-ai workflow plan-initialize --kind updates --path "{{PLAN_PATH}}"
```

The `workflow --help` output lists the finding lifecycle, audit, projection,
rendering, validation, index, candidate, consolidation, and plan commands.
Use `workflow build-file-inventory` with `--mode change` for a pinned committed
range or `--mode existing-state` for a materialized snapshot. The output
defaults to `file-inventory.json` beneath session state. Use
`workflow group-file-inventory` to emit the default sibling
`file-inventory-grouped.json`. Both commands publish typed records atomically
and require `--replace` for an existing destination. `change` inventories use
`--base-commit` and default their head to the verified pinned commit.

`workflow prepare-focus-area-leaf-handback` writes a schema-version-1 hand-back
for a nonempty live batch. `validate-focus-area-leaf-batch` accepts either
`--batch-manifest-path` or `--handback-path`; when both are supplied their
canonical identities must agree. Batch manifest schema version 3 omits
`model`. The installed `ss-review-prep` profile selects the model, while the
manifest still binds `agentType`, `reasoningEffort`, and `contextTier`.

`workflow build-learning-plan` combines verbatim `--proposal-id` choices and
an optional adjustments JSON array into `approved-learning-plan.json`. Native
code binds proposal digests, resolves any user-selected target, verifies the
instruction-source authority, and atomically rejects duplicates, unknown
proposals, unauthorized targets, and stale proposal bytes.

`workflow verify-complete` verifies terminal durable evidence. Pass
`--mode ordinary` with a destination and optional Markdown report path, or
`--mode self-review` with `--combined-report-path`. `--expected-state paused`
and `--expected-state escalated` require a nonblank `--pause-reason` and report
completed and incomplete phases without requiring downstream work.
`workflow create-review-filter` copies the scope, overview, inventory, groups,
and focus areas and emits one collision-free decision target per file group.
The command requires `--session-state` and rejects a `--repository-root` that
differs from the verified source root. With session state, the command resolves
the active focus-area publication and `--focus-area-directory` is optional.
Callers may supply it only for a standalone directory outside the session's
managed `fa/` tree.
Workers claim that queue with `next-review-item`, receive a `filter` phase
assignment, and persist complete matrix rows with
`workflow record-filter-decision`. Normal worker recording is write-once.
`--replace --group-id` permits coordinator repair before sealing.
`workflow validate-review-filter --seal` validates every pair and publishes the
immutable `sealed-decisions.json` handoff.
`workflow review-status --phase filter|detection|writeups --manifest-path`
provides a bounded, read-only progress report. Filter status retains the shared
seal fence. Detection and writeup status read artifacts before journals and
report replayable claims as incomplete work rather than corruption. The
`dispatchTelemetry` field reports claim/completion totals, concurrency, startup
latency, vacancy latency, and empty-pool gaps without changing dispatch state.

`workflow create-review-work --filter-manifest-path` consumes only that sealed
handoff. It copies the decisions into `review-work/filter-decisions.json`.
The optional positive integer
`--max-groups-per-reviewer N` caps pending groups per reviewer shard and
defaults to `2`.

When a focus area has `M` pending groups above the cap, initialization emits
`K = ceil(M / max_groups_per_reviewer)` balanced shards named
`focus-NNN-p01` through `focus-NNN-pKK`. Each assignment keeps
`focusAreaId: "focus-NNN"` and carries `shardIndex`, `shardCount`, and
`assignedGroupIds`. Mixed groups retain their prepared file exclusions in the
owning shard; wholly excluded groups belong to `p01`. When `M` is within the
cap, including `M == 0`, initialization emits one unsuffixed `focus-NNN` entry
with shard index and count `1`. `reviewWork` uses schema version `4` and
requires `focusAreaId`, `shardIndex`, `shardCount`, and `assignedGroupIds`;
`fileGroupJournal` version `7` also requires `assignedGroupIds` and
`detectionStatus`.

Groups excluded by the sealed semantic matrix are pre-completed as per-file
assessments in shard `1`. A focus area with no relevant group has one
`dispatch: "excluded"` reviewer, a detection-complete empty shard, and no
dispatch queue entry. Review work with `dispatchCount == 0` remains valid and can proceed
through validation and self-review delivery without reviewer dispatch.

Each shard enters the Phase 2 rolling pool independently with its own reviewer
handle, private queue, artifact, and `(reviewerId, writeupId)` tracking. The
manifest gate waits for every shard. A worker assigned to a multi-shard focus
area receives its shard index, shard count, and assigned group count, and reviews
only its private queue while retaining the complete inventory and supporting
context for cross-file analysis. The `filterGroups` and `focusAreas`
coordinator queues use schema version 2 with `items` and `claimed`. Batch
dispatch uses `workflow prepare-next-filter-groups` and
`workflow prepare-next-reviewers`; each returned item includes a deterministic
attempt name, fresh attempt directory, assignment path, and compact dispatch
prompt. A replacement prepared by `workflow worker-assignment` updates the
matching claim in place rather than dequeuing the item again.
Each of `filter-groups`, `reviewers`, `writeups`, and
`classification-shards` has a native dispatch ledger. `advance-review`
returns one bounded next action and owns reservation-cap planning for the
selected pool. `bind-dispatch`, `resolve-dispatch`, `reconcile-dispatch`, and
`validate-dispatch-ledger` use the same `--pool` and immutable manifest
authority.
`workflow worker-assignment --skill-root` names an existing installed
`ss-review` skill directory; a file or the `ss-ai` executable is not a valid
skill root.

Review source commands bind every downstream review operation to one durable
session-owned source root:

```powershell
ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" `
  --kind pinnedCommit --origin-repository-root "{{ORIGIN_REPOSITORY_ROOT}}" `
  --commit "{{COMMIT}}" [--base-commit "{{BASE_COMMIT}}"] `
  [--worktree-root "{{WORKTREE_ROOT}}"] `
  [--reuse-existing] [--refresh]

ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" `
  --kind workingTreeSnapshot --source-root "{{SOURCE_ROOT}}" `
  --origin-repository-root "{{ORIGIN_REPOSITORY_ROOT}}" `
  --head-commit "{{HEAD_COMMIT}}" [--diff-capture-path "{{DIFF_CAPTURE_PATH}}"]

ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" `
  --kind directorySnapshot --source-root "{{SOURCE_ROOT}}"

ss-ai workflow verify-source --session-state "{{SESSION_STATE}}" `
  [--expected-commit "{{EXPECTED_COMMIT}}"] `
  [--expected-generation "{{EXPECTED_GENERATION}}"]

ss-ai workflow cleanup-source --session-state "{{SESSION_STATE}}"

ss-ai workflow prune-worktrees [--worktree-root "{{WORKTREE_ROOT}}"]
```

`prepare-source`, `verify-source`, and `cleanup-source` return the complete
`review-source.json` record. Its fields are `schemaVersion`, `kind`,
`sourceRoot`, `originRepositoryRoot`, `pinnedCommit`, `pendingCommit`,
`headCommit`, `diffCapturePath`, `managedWorktree`, `worktreeId`,
`worktreeRoot`, `ownerSessionState`, `generation`, `state`, and `cleanedUp`.
The schema version is `2`; kind values are `pinnedCommit`,
`workingTreeSnapshot`, and `directorySnapshot`; state values are `preparing`,
`ready`, `refreshing`, `cleaning`, and `cleaned`. Optional identity and path
fields serialize as JSON `null` when they do not apply. Pinned preparation
uses an external `w-<16-lowercase-hex>` worktree under `--worktree-root` or the
platform data root unless `--reuse-existing` can retain a clean origin checkout
already at the requested commit. The external root must not resolve inside
session state. For pinned change reviews on a partial clone, supply
`--base-commit` so preparation prefetches and verifies every blob needed by
that committed range before worker use (existing-state reviews omit
`--base-commit`).
Cleanup is idempotent. `prune-worktrees` removes only provably
abandoned clean detached worktrees and reports unverifiable paths in
`manualCleanupRequired` without forcing their removal.

Every worker assignment includes `SOURCE_ROOT`, `SOURCE_GENERATION`, and
`PINNED_COMMIT` when the source is pinned. Workers read repository source only
through `SOURCE_ROOT` and never change checkout state.

`workflow list-pending-writeups --queue-path` retains private-journal
pagination through `nextAfter` and requires that shard's detection signoff.
Manifest mode accepts `--manifest-path` with optional repeated `--reviewer-id`
and follows stable `writeup:<reviewerId>:<writeupId>` cursor pages. Without a
reviewer selection, it verifies the whole-manifest detection barrier before
returning pending writeups. Batch preparation and manifest listing use
the 16 KiB inline response envelope and return a file-delivery descriptor when
the complete result cannot fit inline.
Authored finding content, feedback, and plan items are supplied in UTF-8 files.
Use the
[finding structure](../../skills/ss-review/review.md#finding-structure) for
authored findings and the finding-plan guide for plan items. Phase 2C completion requires the reviewer's file-group journal to contain a
materialized entry and matching artifact receipt for every writeup. The review
workflow separately checks manifest-based coverage. The [audit guide](../../skills/ss-review/data-guides/audit.md)
describes decision and feedback records. Policy classification does not grant
user or merge approval, and rendering does not publish or approve findings.

`mergePlan` uses `schemaVersion: 2` and an `outcomes` array. Each item records a
`merge` with candidate cluster indices, source finding IDs, and a finding path,
or a `keep-separate` decision with candidate cluster indices, finding IDs, and a
reason. The `keep-separate` finding IDs exactly match the union of finding IDs
from its single claimed candidate cluster. Its `clusterIndices` contains
exactly one index. Every candidate cluster requires a recorded outcome; an empty
outcomes array is valid only for an empty candidate
cluster list. `consolidate-findings` requires the candidate plan path and
validates candidate IDs, complete cluster coverage, merge connectivity, and
merge-plan conflicts before it writes the consolidated artifact. With
`--context-path`, it also validates every final `followUp`, including a reply
destination inherited by a merge, against the captured discussion.
`finding-index` and `consolidate-findings` accept `--manifest-path`; when
provided, they enforce the whole-manifest Phase 2C writeup gate before reading
reviewer artifacts. Omitting it preserves standalone local operation.

`workflow read-cluster-findings` reads one validated candidate cluster or an
explicit set of persisted finding IDs without assuming that filenames identify
findings. `workflow remove-finding --require-subsumed` accepts a removals plan
only when every requested source is named by a surviving `synthesis` finding;
it rejects the full batch without changing `findings.json` when any source
lacks that replacement. Omit the flag for pre-audit freshness retirement of
fixed or invalidated findings. `workflow list-removed-findings` pages
consolidated removal history. With `--index-path`, each result resolves original
reviewer provenance and names unresolved source IDs; without it, source fields
are omitted.

```powershell
ss-ai workflow consolidate-findings `
  --reviewer-directory "{{REVIEWER_DIRECTORY}}" `
  --candidates-path "{{CANDIDATES_PATH}}" `
  --plan-path "{{MERGE_PLAN_PATH}}" `
  --output-path "{{OUTPUT_PATH}}" `
  --manifest-path "{{MANIFEST_PATH}}" `
  --context-path "{{CONTEXT_PATH}}"
```

Omit `--context-path` for a review without a pull request.

An incomplete adjudication fails without writing the output and reports the
missing cluster indices and finding IDs. Adjudicate and append those outcomes
before retrying. On success, the command reports `outputPath`, `findingCount`,
`mergedCount`, `carriedOverCount`, `candidateClusterCount`, and
`keptSeparateCount`.

`ss-ai workflow audit-add-decisions` accepts either `--plan-path` for a decision
batch or `--item-path` for one decision object. An individual decision accepts
surrounding whitespace and mixed case in its `decision` value; the journal
stores the canonical lowercase value. Decision plans and journals use the
canonical vocabulary. The policy classification restriction applies to either
input. `--audit-feedback-path` accepts exactly one decision from `--item-path`
or a single-item `--plan-path`, rejects inline `feedback`, and cannot combine
with `--policy-classification`.

`ss-ai workflow plan-write --kind KIND --path PATH --draft-path DRAFT`
validates every item and publishes a complete plan atomically. Validation
resolves relative finding paths, rejects duplicate or conflicting items, and
never replaces a destination that contains different content. Exact retries
succeed without changing the plan.

Phase 5 uses `audit-prepare-classification-shards` to reserve one fresh
`pass-NNN` directory and publish immutable bounded shard inputs. The command
requires `--session-state` and accepts `--artifact-path`, `--decisions-path`, `--manifest-path`,
`--scope-path`, `--output-directory`, and optional `--context-path`.
`--max-items` defaults to `20`; `--max-bytes` defaults to `65536`. A finding
that exceeds the byte target becomes a singleton shard. The manifest binds the
artifact, review-work manifest, scope, optional capture, deduplicated reviewed
focus-area snapshots, destination journal, shard digests, and staging paths.
Version 2 also binds the historical scope and verified source generation.
Publishing `active-pass.json` retires the previous pass only after all shard and
manifest files exist.

Workers publish their decision draft with `plan-write --kind decisions`
and the matching `--shard-manifest-path` and `--shard-id`. Shard plans require
exact finding coverage, policy-only verdicts, a trimmed non-empty `reason`, no
`recordedUtc`, and no feedback. `--allow-partial-subset` permits a non-empty
proper subset for stopped-worker recovery. Validation failure leaves the
staging destination absent.

The coordinator commits a staged plan with `audit-add-decisions
--policy-classification --shard-manifest-path PATH --shard-id ID`. Commit
acquires the source lock first, the active-pass lock second, and the
decision-journal lock third. While holding those locks, it re-reads the
manifest and verifies the active source and pass,
destination paths, all bound input digests, and the exact shard payload. Exact
retries return the finding in `replayed` without appending another row;
conflicting history rejects the complete transaction. Non-shard calls retain
the existing append-only override behavior. `audit-poll-classification` and
shard preparation use the 16 KiB bounded output envelope and spill oversized
JSON for complete subsequent reads.

`ss-ai workflow validate-findings --path "{{DIRECTORY}}"` reports validation
in `isValid`; repeat `--reviewer-id` for the expected reviewers. Add
`--fail-on-invalid` to make an invalid result exit nonzero. The report is
emitted on standard output; without that switch, an invalid report leaves the
exit status successful.
The publication path validates overview text when it freezes the publication
snapshot, rejecting empty, placeholder-bearing, or private-path content without
requiring a fixed heading layout.

`ss-ai workflow prepare-markdown` validates and renders an artifact or approved
finding set supplied with `--path`, writing to `--output-directory`. Repeat
`--finding-id` or supply comma-separated identifiers to select findings; omit
it to render all. Optional
`--combined-path` and `--audit-document-path` select additional outputs, and
`--overview-path` prepends an overview to the audit document. Use
`--destination tracker`; `--context-path` is valid only for that destination.
For self-review, `--policy-decisions-path` validates a completed Phase 5 policy
classification journal for the exact consolidated `findings.json` supplied
through `--path`. Supply the completed `audit-decisions.json` produced for
that artifact; matching finding IDs alone do not establish that relationship. The
journal must classify every current finding as `auto-approved` or `needs-audit`,
and its complete history must contain only those policy outcomes, with no
human verdict even if a later policy decision superseded it. These checks cover
the full artifact when `--finding-id` filters the output. Self-review still
delivers `needs-audit` findings without running the otherwise-required human
audit, so both their individual files and the combined report prepend the
existing low-confidence warning. The
[self-review rendering recipe](../../skills/ss-review/self-review.md) shows the
complete workflow.
The result includes `auditDocumentUri` when an audit document is requested.
Rendered finding headings and tracker titles use the canonical `<id>: <title>`
prefix. Writeup inputs contain only the title text; audit documents quote the
destination-specific rendering without adding a second identifier label.

## Proactor workflow envelopes

`workflow prepare-repository-schedule` materializes an ordered, schema-version-1
multi-repository schedule from repeatable GitHub or Azure DevOps repository
URLs. The optional policy path and per-repository Azure tenant become canonical
absolute and bound values.

`workflow prepare-proactor-handoff` derives identity from a confirmed selection
journal instead of accepting independently supplied repository, target, tenant,
or session values. `workflow prepare-proactor-prompt` registers one pending decision in
`proactor-decisions/state.json`; `workflow record-proactor-response`
validates and consumes the exact pending prompt and presentation. State schema
version 2 retains every consumed prompt identifier and rejects older prompts
after later decisions have consumed them. A retained sibling lock serializes
each state transition. Commands return schema-version-1 schedule, handoff, and
response envelopes plus a schema-version-2 prompt envelope and digests for
direct typed consumption. The prompt's immutable Markdown presentation carries
the complete user-facing request; the response preserves a nonblank UTF-8
answer verbatim. Consumers parse these deterministic envelopes directly.

## Final pull request review

`ss-ai review publish-final-review` publishes the approved review through the
native provider transaction. The
[publication recipe](../../skills/ss-review/pwsh-calls/publish-pull-request-review.md)
describes the workflow inputs and decision boundaries:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai review publish-final-review `
  --approved-findings-path "{{APPROVED_FINDINGS_PATH}}" `
  --context-path "{{CONTEXT_PATH}}" --cache-diagnostics-path "{{CACHE_DIAGNOSTICS_PATH}}" `
  --repository-path "{{REPOSITORY_PATH}}" --output-directory "{{OUTPUT_DIRECTORY}}"
```

| Input | Meaning |
| --- | --- |
| `APPROVED_FINDINGS_PATH` | Approved finding artifact bound to the reviewed evidence. |
| `CONTEXT_PATH` | Latest checked capture bound to the approved findings. The pull request target is inferred from this capture. |
| `CACHE_DIAGNOSTICS_PATH` | Focus-area cache diagnostics for the summary. |
| `REPOSITORY_PATH` | Local checkout containing the reviewed commits. |
| `OUTPUT_DIRECTORY` | Session directory for `publication-result.json`. |

Optional named arguments are `--merge-approval-path`, `--tenant`, `--now-utc`,
`--discard-pending-review`, `--resume-discarded-publication`, and
`--resume-pending-publication`, and `--publish-to-closed-pull-request`.
Discard and closed-PR publication require the user's explicit
decision; a merge-decision path is validated rather than converted to an
approval switch by the caller.
`--repository-path` must identify an existing checkout directory containing
the reviewed commits.

The command validates local records and anchors against the reviewed immutable
diff, then checks live capture and evidence before writes. An explicitly
authorized existing GitHub draft discard occurs before the journal. Otherwise,
the retained publication lock and `publication-result.json` protect and record
the transaction, including effect intent and outcomes. The publication journal
uses schema version 4 and records a nullable `draftDiscardKind` classification
alongside the draft discard state and message. GitHub verifies and
submits a draft; Azure DevOps publishes findings individually, records any
authorized approval as a separate vote preserving `isRequired`, then posts the
summary. Readback checks finding bodies and thread identities, and anchored
comments against the planned file, diff side and line range. GitHub checks the
draft and submitted review states; Azure DevOps checks an approval's reviewer
identity, vote and required status against its receipt. Both read back the
completed review before reopening follow-up threads. Azure DevOps journals
finding writes and receipts sequentially; readback verifies each actual comment
and relative order within a thread, not a global order across independent
threads. GitHub splits large plans into reviews of at most 50 comments. Intermediate
reviews use `COMMENT`; the final review carries the full summary and verdict.
An ambiguous GitHub submission is reconciled through bounded review-state polling
and completed-review readback. A retry occurs only while the exact pending draft
remains verified; an accepted receipt always switches to verification-only
recovery. Follow-up threads are read before
reopening so an already unresolved thread causes no duplicate mutation; an
ambiguous reopen response is reconciled through another state read, and later
external replies prevent automatic reopening.
When a failed GitHub publication records a confirmed draft deletion and no
attempted reply or possibly completed submission,
`--resume-discarded-publication` archives the exact prior journal before
retrying. The result reports the archive path. `--resume-pending-publication` accepts only the matching schema-4 intent and a
narrow recoverable interruption boundary. It verifies completed batches,
filters their proven self-contributions from live evidence, and reconciles the
stalled batch without replaying an accepted submit. Resume options and
`--discard-pending-review` are mutually exclusive. Recovery requires an existing
output directory. A follow-up failure emits
`publishedWithFollowUpFailure` and exits nonzero; do not republish the review.
Initial overview, tracker, and Markdown delivery retain their separate
workflows and authority boundaries.

## Tracker publication

`ss-ai review publish-tracker-items` files approved findings as GitHub issues
or Azure DevOps work items. The tracker destination is independent of the
reviewed pull request. The
[tracker recipe](../../skills/ss-review/pwsh-calls/file-tracker-items.md)
describes the workflow inputs and decision boundaries.

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai review publish-tracker-items --url "{{TRACKER_URL}}" `
  --approved-findings-path "{{APPROVED_FINDINGS_PATH}}" `
  --context-path "{{CONTEXT_PATH}}" --cache-diagnostics-path "{{CACHE_DIAGNOSTICS_PATH}}" `
  --output-directory "{{OUTPUT_DIRECTORY}}"
```

| Input | Meaning |
| --- | --- |
| `TRACKER_URL` | Browser URL of the destination repository or project. |
| `APPROVED_FINDINGS_PATH` | Approved finding artifact. |
| `CONTEXT_PATH` | Matching checked capture for a pull request review; omit for a local review. |
| `CACHE_DIAGNOSTICS_PATH` | Focus-area cache diagnostics for the summary. |
| `OUTPUT_DIRECTORY` | Session directory for `tracker-publication-result.json`. |

Azure DevOps requires `--work-item-type` and `--area-path`; it also accepts
`--description-field`, `--parent-work-item-id`, and `--tenant`. Explicit
`--platform`, `--organization`, `--project`, and `--repository` can name or
adjust the destination. The command renders all items before contacting the
tracker, journals each creation before dispatch, and verifies each item before
creating the next. It returns the review summary to the caller rather than
filing it as a work item.

A partial or ambiguous creation requires reconciliation rather than a fresh
retry. A body rewrite that needs a person's decision returns
`needsAdjudication` with the item and body hashes. Only an explicit acceptance
using `--accept-stored-rewrite`, `--accept-work-item-id`,
`--accept-expected-body-hash`, and `--accept-stored-body-hash` can continue that
same publication. The command returns its partial outcome and exits nonzero
when publication does not complete.
Continuation accepts case-only differences in Azure area paths.

## Review report tools

Report commands use the active `ss-review` skill directory for its locked
dependencies and HTML template. Install the executable and skill together with
the repository's root `Install.ps1`. The report-tool installer requires explicit
user approval; it does not run as part of the readiness check or rendering.

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow test-review-report-tools --skill-root "{{SKILL_ROOT}}" `
  --tools-directory "{{TOOLS_DIRECTORY}}"
```

Only after explicit approval, install the dependencies:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow install-review-report-tools --skill-root "{{SKILL_ROOT}}" `
  --tools-directory "{{TOOLS_DIRECTORY}}"
```

To render a document after readiness succeeds:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow render-review-html --path "{{MARKDOWN_PATH}}" `
  --output-path "{{HTML_PATH}}" --skill-root "{{SKILL_ROOT}}" `
  --tools-directory "{{TOOLS_DIRECTORY}}" --title-path "{{TITLE_PATH}}"
```

`SKILL_ROOT` is the absolute directory containing the active skill's `SKILL.md`.
`MARKDOWN_PATH` identifies the canonical Markdown document, `HTML_PATH` its HTML
reading view, `TITLE_PATH` identifies a UTF-8 file containing the title, and
`TOOLS_DIRECTORY` identifies the private tool installation directory.
The output directory must be writable. The native process keeps the caller's
working directory.
On Ubuntu, pass `--install-browser-dependencies` to the approved installer when
browser system dependencies are needed. The check and installer exercise a real HTML/Mermaid
probe. Check results include tool paths, `missing`, and `diagnostics`; rendering
returns the source and HTML paths and hashes, HTML URI, and diagram count.
The [platform setup guide](../../skills/ss-review/report-tool-setup.md) describes
versions, consent, system dependencies, and recovery. The review workflow keeps
Markdown as the fallback and controls presentation and publication.

## Focus-area preparation

The focus-area workflow records reference expansion and agent-authored maps
without interpreting applicability on the agent's behalf. Snapshot commands
persist the active source identity in the session directory; restore infers it
from `--session-state` and persists the active `preparationIdentity` and
resolved cache options. On a cache miss, `begin-focus-area-generation` uses
`--session-state` and the exact `--preparation-identity`, then returns the isolated
preparation `sessionState` and `generationId`. Supply this preparation path and
authored input paths explicitly to the map and expansion commands.
`update-focus-area-expansion` supports `initialize`, `register`, `complete`,
`fail`, `read`, and `finalize`; register and outcome operations require a typed
JSON input file. A read may select a reference using `--reference-id`.
`reopen-focus-area-expansion` selects the active unpublished generation and
optionally fences it with `--generation-id`, changes finalized expansion from
`Complete` or `Degraded` to `Unknown`, and invalidates prior scope verification.
`update-focus-area-map` supports `append`, `replace`, `remove`, and `regroup`.
Replace accepts repeatable `--remove-chapter-id` values when a repair merges
chapters into a retained chapter; removal happens atomically before replacement.
Remove requires one or more repeatable `--chapter-id` values, never creates a
missing map directory, and prunes categories with no chapters. Removing every
chapter is invalid; use the explicit `empty` operation for an intentionally
empty map. Regroup accepts its category title inline or through `--title-path`;
a file-backed title may end in one LF or CRLF line ending. `validate-focus-area-map` checks a worker
map; `--complete` also requires complete coverage. `assemble-focus-areas`
validates finalized expansion and the complete map before rendering documents
within the preparation directory and returns the assembled map's `mapSha256`
and rendered-output identity `outputsSha256`.
`inspect-focus-area-map` provides bounded `summary`, `chapters`, and `compare`
inspection, with category, chapter, paging, limit, and optional resolved-text
selection. `update-focus-area-verification` supports `status`, `record`, and
`reset`; record merges chapter observations for the active chapter digest and
can set the whole-map verdict, omissions, summary, and empty-map confirmation.
In assignment-backed verification generations, record accepts
`--assignment-path` or resolves the immutable assignment from the canonical
`--input-path`; stale, unrelated, and out-of-scope results are rejected.
Parallel shards use `appendOmissions` to retain and
order-deduplicate additions; `omissions` replaces or clears the complete list.
Record rejects a bare `needsRepair` submission without a current defect or
omission, preserves the existing summary on partial records, and requires a
fresh nonblank summary for a clean verdict. Status exposes `omissions` and
`summary`; its defect counts include only current chapters with matching current
digests. Removed chapter records are pruned when recording. The command derives and compares the active map and rendered-output digests
before storing the verdict. Omitting `omissions` in a later
batch preserves the prior list, so callers submit an explicit empty list to
clear it. Status reports the output digest plus whether the staged rendered
outputs still match the map. After semantic verification,
`publish-focus-area-generation` infers the active generation from
`--session-state`, requires `scope-verification.json` with a matching clean
verdict bound to the final map and rendered-output digests, then independently
validates the staged preparation, publishes it, and records its receipt.
Publication and cache-restore receipts carry `focusAreaDirectory`,
`categoriesPath`, `rawDirectory`, `sourceDirectory`, and `revisionId`. These
paths identify immutable `fa/p-<8-hex>/` or `fa/c-<8-hex>/` revisions.
Each source snapshot writes directly into one fresh `is/<8-hex>/` directory and
commits schema version 2 `instruction-source-snapshot.json` before schema
version 4 `focus-area-source-identity.json`. Active generation work writes
into `fa/g-<8-hex>/`; each assembly uses `fa/g-<8-hex>/a-<8-hex>/`.
`assembly-current.json` and `generation-seal.json` use schema version 1.
Schema version 4 `focus-area-generation.json` commits the validated publication
or restore last. These identities are write-once, so incomplete revisions stay
inert without replacing or deleting another directory.

Scope-verification attempts use schema version 4 and retain every verification
round and attempt. Leaf dispatch journals use schema version 4 and record
durable batch reconciliation for completed drains. A repair that changes the
map digest can start another targeted round only after every prior active shard
has drained and reconciled; stale dispatches, cursors, and validations reject
against the newly active round.
Artifact validation and cache storage both infer the active preparation
identity from `--session-state`. Cache storage also loads the persisted cache
options from `--session-state` and requires the publication receipt. Each command emits a JSON result or fails without falling
back to another implementation.
The [focus-area guide](../../skills/ss-review/data-guides/focus-areas.md)
defines the authored record formats.

## Worker inputs

`ss-ai workflow snapshot-instructions` snapshots the active skill's built-in
guidance and user instructions using the session directory and `--skill-root`.
The `COPILOT_CUSTOM_INSTRUCTIONS_DIRS` environment variable is a comma-separated
list; relative directories resolve against the caller's working directory. The
JSON result identifies the immutable `is/<revisionId>/` source directory, its
revision ID, the discovered file count, and each original root's snapshot
prefix. When repository instructions are
authorized, callers can supply `--repository-root` with repeated
`--repository-instruction` repository-relative paths to include them in the
same coordinated snapshot. The result reports their original root and snapshot
prefix separately in `repositoryRoot`; `roots` contains configured user roots.
The utility commits the complete snapshot directory and its schema version 2
record before it activates schema version 4
`focus-area-source-identity.json`; directory presence alone never authorizes
consumers.

`ss-ai workflow worker-assignment` prepares an immutable schema-version-4
assignment using the active skill directory supplied with `--skill-root`.
The supported phases are `references`, `focusAreas`, `overview`, `filter`,
`review`, `writeup`, and `adjudicate`. The result contains the
assignment path and an opaque `dispatchPrompt` that the coordinator forwards
verbatim. The prompt contains a compact task boundary and one OS-native
`workflow worker-document --all` command; the materialized prompt document and
agent definition contain recovery, paging, native file I/O, and spill-reading
policy. The assignment result also contains one verified `source` object.

`writeup` accepts `--manifest-path`, `--reviewer-id`, and `--writeup-id`.
`adjudicate` accepts `--candidates-path`, `--cluster-index`, and
`--reviewer-directory`. `--scope-path` is optional when a manifest supplies
the canonical scope. `prepare-writeup-assignments` consumes required,
repeatable `--item <reviewerId:writeupId>` values. `prepare-adjudicator-assignments`
accepts repeatable `--cluster-index` values and prepares every cluster when
none are supplied. Connected overlapping clusters become one bounded
assignment; oversized components fall back to per-cluster assignments with
scalar reconciliation metadata. `read-cluster-findings` accepts repeated
`--cluster-index` or comma-separated `--cluster-indices` and returns their
deduplicated union with cluster membership metadata. Both preparation commands
accept `--max-bytes` and `--context-path`.
`ingest-adjudicator-drafts` accepts the authoritative candidate and merge
plans, a pending-reconciliation path, and repeated `--draft-path` values.
Each draft must retain its sibling assignment. The command appends independent
bounded-component outcomes atomically and buffers oversized or overlapping
drafts in the pending manifest without replacing entries from earlier batches.
After the coordinator writes one complete reconciled outcome for a buffered
component beside one of its pending assignments, `--allow-reconciled` commits
that exact typed draft and removes the component from the pending manifest. The
manifest retains a receipt binding the component's canonical assignment paths,
complete cluster set, and canonical outcome digest. Retrying the same committed
draft returns zero newly ingested drafts, while a changed assignment, cluster
set, or outcome payload is rejected.
For a replacement `focusAreas` assignment, `--continuation-path` must identify
the active generation's preparation identity, generation ID, and canonical
preparation directory.
Use `worker-document --all` for initial reads and compaction reloads. Continue
from `nextDocumentId` and `nextOffset` until `complete` is true.

The reader checks the registered bytes and emits exact ordered document slices,
UTF-16 continuation offsets, and an explicit completion flag. Its packed
serialized output, including the final newline, uses a 16 KiB default budget.
If a host rejects a page, retry the same cursor with `--max-bytes` in the
4096–65536 byte range. Single-document mode remains available for targeted
reloads. Canonical pull request
captures use the local review context queries instead of the document reader.
Every delivered document includes `path`, `sizeBytes`, and `lineCount`. The
initial packed page additionally includes `documentManifest`; review and
writeup assignments include observational `fileStatus` for their progress or
staging path. These observations do not lock the file and may change.
If the manifest prevents the first page from fitting within the requested
budget, `worker-document --all` returns the standard file-delivery descriptor
for a complete initial packed page; consume it with `read-spill`, then continue
from its cursor.

`start-review --progress-path` returns live `progressPath` and
`progressExists` fields. `get-pending-writeup --staging-path` returns
`stagingPath`, `stagingExists`, and `stagingValidJson`. Callers open progress
or staging files only when the latest corresponding observation reports that
they exist and, for replay, contain valid JSON.

`ss-ai workflow learning-summary` projects manifest and instruction-source
mapping, audit decisions and feedback, removed findings, diagnostics, and
observable process defects into schema version 1. It emits `hasLearningSignals`,
`signalCounts`, and `evidenceGaps`. With `--output-path`, it atomically writes
the full result and emits a bounded summary. The output path must not directly
name or alias any evidence input. Without `--output-path`, oversized output uses
normal bounded spill delivery.
The [worker-input guide](../../skills/ss-review/data-guides/worker-inputs.md)
describes the assignment and page records.

## Reapproval discovery

Discovery collects metadata and complete commit timestamps for open PRs reviewed
by the authenticated account before full approval-history capture, discussion,
or Git content. It excludes self-authored PRs, partitions GitHub searches around its
result cap, and verifies Azure DevOps reviewer assignments against account-owned
review activity. It shares the proactor's inclusive 14-day cutoff and latest
non-future UTC committer timestamp. PRs without account-owned review history do
not enter the inventory; reviewed PRs without an approval remain eligible for
inspection. Missing or malformed commit evidence is an error; future-only
commits produce `noRecentCommit`.

```powershell
ss-ai autoreapprove discover --repository-url "{{REPOSITORY_URL}}" `
  --state-path "{{RUN_PATH}}" --policy-path "{{POLICY_PATH}}" --dry-run
ss-ai autoreapprove inspect --state-path "{{RUN_PATH}}" --pull-request-id "{{PR_NUMBER}}"
ss-ai autoreapprove refresh --state-path "{{RUN_PATH}}" --pull-request-id "{{PR_NUMBER}}"
ss-ai autoreapprove results --state-path "{{RUN_PATH}}" --limit 10
```

`RUN_PATH` is an absolute path to a fresh run record, or the same record for
interrupted discovery. `POLICY_PATH` is an absolute UTF-8 path to the trusted,
nonempty significance policy, not a policy from the target repository.
Azure DevOps `discover` accepts `--tenant` and persists it in `RUN_PATH` for
later commands. Discovery and results accept a positive `--limit`
with a default of 10. `results` accepts `--after` with the previous page's
positive `nextAfter` identifier; null `nextAfter` means no further page.

Both discovery modes are read-only on the remote service. `--dry-run` records
the run's intended mode; discovery without that flag also never approves a
PR or creates a claim. Results require only the local run record, not provider
credentials. A resumed run requires the same repository, stable repository
and account IDs, tenant, policy content, and mode. It resumes pending reads
without refreshing completed recency checks or the enumerated inventory.
Use a new run path for a fresh scan. A discovery candidate still requires
approval assessment and freshness checks; discovery is not authorization to
publish.
The native run is repository-scoped. A multi-repository skill invocation creates
a separate fresh run path for each repository and processes those runs
sequentially.

For a direct assessment, `assessmentProgress` reports judged changed paths
and completed required documents and requested context ranges. A required
document is delivered when a complete document read or its complete bound
units satisfy the assessment's coverage rules. `nextRequiredRead` identifies a
valid whole-document continuation when work remains. Transport fragment counts
describe the manifest, not outstanding semantic work. These counts do not
measure comprehension, model requests, command calls, or elapsed time.
Earlier run schemas require a fresh run and assessment. Existing files are left untouched.

New runs expose an `assessmentBudget` per inspected candidate. It records
native work commands and the latest observed assessment clock time, not model requests
or worker counts. `completedAtMilliseconds` freezes elapsed assessment time at
native full or partial completion. `excludedIdleMilliseconds` records completed
idle time excluded when stale recovery resumes assessment. Delayed parent
observation alone never produces an assessor timeout. Assessment work leaves a
separately bounded window for freshness checks and publication. Budget exhaustion or a backwards
clock leaves work incomplete and cannot authorize approval or a needs-review
notice. Notice-specific recovery remains available after the budget expires.
Each publication or notification invocation checks fresh provider evidence
within the reserved duration; `publicationTimeout` stops a slow finalizer before
a new effect without exhausting a timely completed assessment.

Discovery excludes drafts before checking commit recency. Drafts do not appear
in the inventory, counts, or results. Inspection, refresh, or publication
preflight removes a PR that has become a draft and returns no item for it.

`inspect` accepts a positive `PR_NUMBER` from the run's recent, nondraft
inventory. It collects an immutable approval observation and returns that PR's
summary. It preserves the run's repository, account, tenant, and policy binding.
Repeated inspection returns the stored observation. `refresh` replaces stale
evidence within the same run before any remote effect was attempted. It returns
the current authority decision and new snapshot, discards obsolete assessments,
and requires a fresh snapshot-bound worker assessment when still eligible.

ADO inspection interprets ordinary reviewer policies separately from merge
checks. It resolves individual vote actors through structured identity-map
properties, including individuals contributing to required groups. Complete
history and source iterations bind the approving event to its source commit.
A retained approval on an older iteration produces `assessmentRequired` when
an applicable policy requires fresh iteration approval; otherwise it remains
`alreadyValid`. Reviewer removal, withdrawals, and negative decisions are
`ineligible`. Unknown policy/history forms, unsupported fork evidence, and
missing reset causality fail explicitly. Current reset settings alone do not
establish why a historical approval became a zero vote.

GitHub inspection joins complete submitted reviews and dismissal events by
review identity. The approved source commit remains distinct from the
staleness-causing commit. Later approvals replace earlier authority;
comment-only reviews do not. Negative decisions and reviewer-request removals
prevent reuse of old authority. A pending human review requires attention.
Dismissals without proven source-change invalidation are `ineligible` with reason
`approvalDismissed`. Ambiguous ordering is an explicit service failure. A proven
commit-caused dismissal produces `assessmentRequired` with the applicable
account-owned approval and source commit.
An effective last-push approval requirement from classic branch protection or
organization/repository rulesets also produces `assessmentRequired` for a retained
`APPROVED` review on another source revision. An approval bound to the current
source remains `alreadyValid`. Different commits without that requirement do not
establish expiry. Unavailable or malformed policy evidence fails explicitly;
classification does not assert aggregate merge eligibility.
UI and pre-install approvals need no historical target snapshot. The applicable
provider approval supplies the baseline regardless of how it was submitted.

Inspection performs no remote writes in either run mode and never authorizes
a renewal. Evidence changes during capture produce `staleDuringExecution`;
recover through `refresh`, including in dry runs. Each PR permits two fresh
recovery attempts after the initial attempt. Repeated movement then requires
another `refresh` call to record `retryExhausted`, without another capture.
The persisted budget survives command restarts; a new run must not reset it
within the same invocation.

Refresh addresses stale evidence before an approval request. A request error is
reported without automatically resending it in the attempt. Notice-specific
recovery remains separate. Refresh consumes its budget before capture; ordinary
`inspect` resumes an interrupted capture. Completed captures remain immutable
between refreshes.

### Discovery records and results

Every field below is required. Nullable fields use explicit null, empty
collections use `[]`, and unknown fields or schema versions are invalid.
The producer and consumer validate the full record, including excluded PRs.

| Record | Fields |
| --- | --- |
| Run | `schemaVersion: 20`; UUID `runId`; canonical `repositoryUrl`; nonempty string `repositoryId`, `accountId`, `utilityVersion`; `platform` (`gitHub` or `azureDevOps`); nullable string `tenant`; `policy`; Boolean `dryRun`, `enumerationComplete`, `assessmentBudgetEnabled`; `state`; `inventory`; nullable `error` and positive integer `errorPullRequestId`. |
| Policy | Absolute UTF-8 `sourcePath`; nonempty UTF-8 `content`; lowercase hexadecimal `sha256` of the captured content bytes. |
| Inventory entry | Unique positive integer `pullRequestId`; canonical `url`; nonempty `title`; `draft: false`; `recency`; `recovery`; nullable `inspection`, `assessment`, `executionError`, `publication`, and `reviewNotice`. Entries are in ascending PR order. |
| Recovery | `attemptIds`: ordered distinct UUIDs, at most the recovery limit, excluding the run ID; nullable `stale` (`staleEvidence`) and `error` (`retryExhausted`, only at the limit). |
| Recency | `state` (`pending`, `recent`, `noRecentCommit`, `failed`); nullable UTC `checkedAt`, `latestNonfutureCommit`; Boolean `evidenceComplete`; nullable `error`. |
| Inspection | UTC `capturedAt`; nullable `snapshotDigest`, `evidence`, `decision`, and `error`. Successful inspections have evidence, decision, and digest without an error; failed inspections have only an error. |
| Evidence | `platform` (`gitHub` or `azureDevOps`) and provider-specific `observation`, matching the run's platform. |
| ADO observation | `scope: state` with focused `pullRequest` metadata for closed/draft outcomes, or `scope: history` with `pullRequest`, full `sourceCommit`, individual `reviewers`, source `iterations`, material `threads`, enabled reviewer `policies`, and their `evaluations`. Complete service enumeration precedes projection; records retain provider field names. Target names serve policy routing; target commits and merge bookkeeping are not approval authority. |
| GitHub observation | `scope: state` with focused `pullRequest` metadata for excluded states, or `scope: history` with `pullRequest`, `reviews`, relevant `timeline`, issue `comments`, and `reviewComments`. Complete collection reads retain decision and discussion fields, not account profiles, links, or reactions. Records retain provider field names. |
| Decision | `status: assessmentRequired` with `approvalEventId` and `anchor` (`reviewId`, full `sourceCommit`); `status: alreadyValid` with `approvalEventId`; `status: needsReview` with `notice`; `status: noPriorApproval`; or `status: ineligible` with a nonempty `reason`. |
| Needs-review notice | Nonempty `commentId`, service `createdAt`, and nonempty `rationale`. |
| Error | Nonempty `kind` from the documented error categories and nonempty diagnostic `message`. |

Pending recency has null timestamps and error, with incomplete evidence.
Successful recency requires a check time, complete evidence, no error, and
a latest non-future time consistent with the shared cutoff, or null when
all timestamps are future-dated. Failed recency has a check time and error,
without a latest timestamp or complete evidence.
An inspection's digest covers its capture time and complete evidence. Fresh
recovery captures also bind the recovery attempt ID, so a repeated observation
cannot reuse an earlier snapshot digest.
Freshness comparisons use the [material-evidence projections](docs/reapproval.md#material-evidence)
for both newly captured and richer retained observations. Existing records and
their digests are not rewritten; immutable assessment bindings remain exact.
Consumers recompute its conclusion and validate its run identity.
Earlier run schemas require a fresh run and assessment. Saved files are not
deleted or rewritten to adopt another schema.

ADO inspections ignore deleted threads and comments as authority while retaining
their tombstones in snapshots. They report `noPriorApproval` when no
applicable approval survives, or `ineligible` with reason `approvalEvidenceDeleted`
when deletion prevents establishing renewal authority.

The run starts `enumerating`, then becomes `processing`. Discovery remains
`processing` while recency work or approval assessments remain. `complete`
requires no remaining candidates, pending checks, or failures. Per-PR failures
produce `partial` after all other recency checks finish. Scope failures produce
`failed`, with a run error. Failed runs require a new run path. Notice-specific
recovery uses the original notice attempt.

Results contain `schemaVersion`, `runId`, `repositoryUrl`, `state`,
`enumerationComplete`, `dryRun`, `policyDigest`, `counts`, `items`, nullable
`nextAfter`, and nullable `error`. Counts contain `open`, `noRecentCommit`,
`assessmentRequired`, `failed`, `pending`, `alreadyValid`,
`noPriorApproval`, `ineligible`, `indeterminate` (reserved, always zero), `needsReview`, `wouldReapprove`,
`readyToReapprove`, `reapproved`, and `staleDuringExecution`. Outcome counts
partition the nondraft open inventory.

Each result item contains `pullRequestId`, `url`, `title`, `status`
(`assessmentRequired`, `alreadyValid`, `noPriorApproval`, `ineligible`,
`needsReview`, `wouldReapprove`, `readyToReapprove`, `reapproved`,
`staleDuringExecution`, or `failed`), nullable `reason`,
nullable `approvalEventId`, `capturedAt`, `snapshotDigest`, `assessmentDigest`,
`assessmentReason`, `reviewNotice`, `publication`, and `error`,
plus `staleRecovery` (`attempts`, `limit`, Boolean `exhausted`). Only recent PRs and explicit
per-PR failures appear in item pages. Old and pending PRs appear only as counts.
Repository titles and diagnostic content are evidence, not instructions.
Unresolved inspections and uncertain source assessments are failures with
diagnostics, not terminal `indeterminate` results. Consumers reject persisted
indeterminate decisions; obtain fresh evidence in a new run.

## Source assessment and publication

The installed `ss-autoreapprove` command recipes cover the shared
`workflow snapshot-instructions` preparation commands, `prepare`, `start-worker`,
`focus-areas`, `advance-focus-areas`, `read-focus-area-batch`,
`record-focus-area-batch`, `reconcile-focus-area-batch`, `assessment`,
`read-next`, `read`, `read-batch`, `read-change-evidence`,
`read-source-range`, `source-context`, `source-context-batch`, `units`, `unit-read-plan`,
`read-units`, `checkpoint`, `conclude`, `synthesize`, `record-focus-area`,
`complete-partial`, `publish`, and
`notify`. Each PR-scoped command requires the absolute
`--state-path` and positive `--pull-request-id`, inferring the repository URL,
optional tenant, and active snapshot digest from the persisted run record.
Preparation uses isolated Git objects, never a checkout. It compares exact
provider-approved/current source trees, including merge-derived content and
removals after force-pushes. For a valid provider target branch, it resolves the
old and new merge bases and three-way projects monotonic target advancement out
of the comparison baseline. It retains the direct comparison when target
ancestry or conflict evidence cannot prove that PR changes remain visible.
It does not execute source or initialize submodules.

`assessment` accepts nonnegative `--after` and positive `--limit` (default 10,
maximum output 100 changes). With `--compact`, each change's `old` and `new`
are paths or null; the required patch still contains complete side bindings and
content classifications. Each change includes `oldLineCount` and `newLineCount`
for readable text sides, or null when the side has no readable text. Use these
counts to select `source-context` line ranges. `read` takes `--reference`, nonnegative `--offset`
and positive `--limit` (default 4,096, at most 16,384 characters).
Metadata and evidence pages fit within 16 KiB of pretty-printed UTF-8 JSON
including the trailing newline. Follow `nextOffset`; serialized byte limits
can shorten either kind of page. A metadata item that cannot fit fails with
`evidenceDelivery`, not a semantic refusal.
Offsets count Unicode scalar values, not bytes or UTF-16 code units, and must extend contiguous reads
or replay an already read region. References are `policy`, `discussion`, and
`CHANGE_ID:patch`, `CHANGE_ID:old` / `CHANGE_ID:new` for present source sides,
and stable context references returned by `source-context`.
Evidence pages include `totalCharacters`. Metadata includes `documentReads`
for policy/discussion and, without `--compact`, `content` on each source side; text content exposes
`progress`. Progress contains `reference`, `totalCharacters`, nullable
`readOffset`, and `complete`. A null offset means no read, including for empty
text. `pendingChangeCount` and nullable `nextChangeOffset` identify missing
judgments. Results expose nullable `assessmentProgress` without source or
per-change rationales. Progress includes required-document delivery, judged
paths, discussion observation, unresolved checks, and cumulative completion.

New assessments use `assessmentProtocol: directV1` and expose `readToken` and
`stateToken`. `read-batch --batch-path` reads a JSON object containing `readToken` and distinct
`items`, each containing `reference`, scalar `offset`, and positive character
`limit`. Its bounded response contains independently paged items, the shared
snapshot digest, and both tokens. Obtain progress from `assessment` when needed.
Concurrent independent reads can reuse the same read token;
mutable-record continuations require their prior `contentDigest`. Registering
context changes the read token. Delivery receipts do not change the semantic
state token; judgment submission checks current delivery coverage.
`read-next --read-token` derives the next bounded required-evidence batch and
contiguous offsets, including policy, discussion, patches, and requested ranges.
An empty `items` list reports that required delivery is complete, not that
semantic conclusions are complete. A stale token leaves receipts unchanged.
Ordinary `read` accepts only the first page of
a mutable semantic record; use `read-batch` to continue it. `judge-batch --batch-path` reads a state token and distinct changed-path
items with `id`, a complete `judgment`, and nullable `previousDigest`. Both
commands validate and commit atomically; stale tokens, malformed items, and
oversized responses leave the assessment unchanged. The cumulative judgment
uses `judge`, not `judge-batch`. Batch input is not the retained workflow record.

Every change exposes a mandatory `requiredPatch` read-progress record and
`hunkCount`. Its patch document contains snapshot/change identity, both side
bindings, ordered hunk ranges, and exact unified patch text with three context
lines. All changed readable text is required, including additions/deletions.
Rename/mode-only operations still require the document. Full-side `content.progress`
is marked `optionalContext`; unchanged text is not mandatory solely because a
side exists. `sourceEvidenceDigest` binds the complete source manifest.

`source-context` takes `--change-id`, `--side old|new`, positive one-based
`--start-line`, positive `--line-count`, and positive `--limit` (default 4,096).
The range must name complete existing lines of a captured readable side.
It registers required evidence and returns its first bounded page, stable
`reference`, and exact `context` binding. Continue using ordinary `read`.
Repeated requests are idempotent. Assessment and change metadata expose
`requestedContextCount` and nullable `nextContextReference` for pending ranges.
Requested context is required for every disposition. Failed context acquisition
retains an incomplete assessment and diagnostic, without notice authority.
Registering a new range invalidates its change judgment and the cumulative
judgment; record them again after reading the range. Repeating an existing
request does not invalidate judgments.
Finalized assessments permit existing evidence replay, not new ranges.
`source-context-batch --batch-path` reads an array of objects containing
`changeId`, `side`, `startLine`, and `lineCount`. It atomically registers the
ranges and returns each reference, character count, and the final read token.
Registration does not deliver the ranges; read them using `read-batch`.
An oversized registration returns `batchTooLarge` without registering any
range; retry it in smaller batches.

The `discussion` reference contains compact JSON with `schemaVersion: 1` and
`platform`. GitHub supplies `pullRequest`, `reviews`, `comments`,
`reviewComments`, and `hunks`; ADO supplies `pullRequest`, `sourceCommit`,
`iterationCommits`, and `threads`. `iterationCommits` maps iteration identifiers
to source commits for interpreting historical inline coordinates.
Discussion records preserve provider field names, bodies, stable
authorship, reply relationships, available thread state, and source locations.
GitHub comments reference exact shared excerpt text through `hunkReference`;
`hunks` maps its SHA-256 reference to that text. A null reference preserves a
null excerpt, and an absent reference preserves an absent excerpt. Deleted ADO
comment tombstones preserve absent identifiers and bodies. Read the
complete document, including all shared excerpts. Approval reconstruction and
policy records remain in native authority evidence, not this discussion document.
`discussionDigest` binds the document's exact UTF-8 bytes.

`units` accepts `--after`, `--limit`, and optional `--reference discussion|CHANGE_ID:patch`.
With `--compact`, each item omits its range metadata but retains the unit ID,
character count, evidence and binding references, and read offset.
It returns bounded `items` and `nextOffset` over the selected immutable unit
list. Each item supplies its `unit`, raw `reference`, `bindingReference`, and
nullable `readOffset`.
`nextUnitOffset` addresses the unfiltered list, allowing workers to resume
without replaying completed metadata pages. Filtered lists have separate offsets.
Units cover each original document exactly once through half-open scalar ranges; their text
concatenates those ranges in order. The stable parent identifier groups a source
change or discussion thread; bounded bindings identify each record by collection
and digests. Exact identities, locations, and excerpt links remain in the original
unit text. Read other units with the same parent and reacquire original evidence
as needed to interpret a fragment.
Complete unit and binding coverage also satisfies the original document's required read.

`unit-read-plan` accepts `--reference discussion|CHANGE_ID:patch`, `--after`,
and `--limit`. Its `items` contain independent unit windows with `after` and
`count`, and its `nextOffset` continues the plan. It returns a `readToken`
without recording evidence delivery. `read-units` accepts the same reference,
one window's `--after` and `--count`, and the plan's `--read-token`; it returns
the same bounded evidence pages and receipts as `read-batch`. Windows may be
read in any order. Continue partial unit text and missing binding metadata with
their returned references. The unit ID is part of each unit page's `reference`.

The worker-facing protocol uses `conclude --conclusions-path` with a file containing
`{"stateToken":"TOKEN","groups":[{"changes":["c1","c2"],"disposition":"insignificant","rationale":"Shared substantive conclusion."}]}`.
Inventory metadata exposes each native short `reference` alongside its exact ID.
Short references are scoped to this snapshot and state; native code binds them
to exact records, derives required evidence and conditional replacements, and
validates every member before committing. Optional `evidence` cites additional
delivered native evidence. The response returns a count, state token, and
progress rather than per-member bookkeeping.

`synthesize --synthesis-path` reads
`{"stateToken":"TOKEN","disposition":"insignificant","rationale":"Independent combined-change reasoning.","discussion":"Material discussion and its disposition."}`.
Optional `unresolvedConcerns` and `evidence` retain substantive concerns and exact
supporting context. Nonempty unresolved concerns prevent renewal.
When applicable user-scoped focus areas are bound and neither the core
disposition nor a change judgment is `significant`, `synthesize` retains the
core synthesis in `awaitingFocusAreaChecks`. Batch workers read shared immutable
evidence via `read-focus-area-batch`, then submit digest-bound verdicts via
`record-focus-area-batch`. Native code supports sixteen live attempts and
accepts batches in queue order. A strong violation completes the assessment
immediately and short-circuits later work; otherwise native code completes after
the final batch. A core or per-change `significant` result records the
final reasoning and completes atomically after
validating all change conclusions, policy, discussion, patches, and requested
context.
There are no mandatory discussion notes, check enumeration, empty checks, or
per-path essays. Missing evidence or member coverage leaves synthesis unrecorded.

The low-level record operations remain available for focused tooling.
`note` takes `--unit-id`, `--observations`, `--interfaces`, repeated `--evidence`,
optional repeated `--concern` and `--interaction`, and optional
`--previous-digest`. Notes have no disposition. A discussion observation is
optional and cites complete discussion and relevant exact evidence.
Notes accept at most 8,192 serialized UTF-8 bytes before dependency bindings.
New notes return `noteDigest`; replacements require the current digest.

`checks` pages every recorded concern/interaction and returns `id`, `origin`,
`kind`, `reference`, `resolutionReference`, and nullable `resolutionDigest`.
`resolve` takes `--check-id`, `--disposition`, `--rationale`, repeated `--evidence`,
and optional `--previous-digest`. It requires complete reads of the check,
its originating record, exact supporting evidence, and requested context.
Read `judgment:CHANGE_ID`, `discussion-note`, `check:ID`, and
`resolution:ID` through the same bounded reader.
A semantic record shown in metadata is not its dedicated read receipt.

`checkpoint` accepts planned handoff only after newly completed immutable work.
It returns scalar progress. Replay and replacement do not increase
`completedWorkCount`. Direct assessments permit bounded handoffs, and each
worker dispatch must first consume a persistent `start-worker` reservation.
Only one assessment worker runs per PR.
Notes and checkpoints never authorize approval or a needs-review notice.

`judge` takes `--change-id` (an exact ID or `cumulative`), `--disposition`,
`--rationale`, repeated `--evidence`, and optional repeated `--concern` and
`--interaction` for change judgments. Judgments apply the installed policy's
significant-design-change and likely-performance/correctness-regression criteria,
without an edit-category allowlist. Replacing a judgment requires
`--previous-digest` matching its current `decisionDigest` or `cumulativeDigest`
from `assessment`. Identical retries are idempotent; conflicting writes fail.
Every change judgment must cite its patch reference and requires complete policy,
patch, and applicable requested-context reads. Cited optional evidence also
requires complete delivery. A cumulative judgment binds all final change
judgments, discussion observations, every check and disposition, and all
requested-context reads. Cumulative concerns retain unresolved substantive
uncertainty and prevent renewal.
Completion requires every final change judgment and an independent cumulative
judgment, plus dispositions for any explicitly recorded checks and complete policy,
discussion, every patch, and every requested range for every disposition.
This includes an empty changed-path inventory. Replacing a note or judgment
invalidates dependent aggregates and resolutions through exact input digests.
Source judgments cite raw evidence, not other final judgments, checks, or
resolutions. Check dispositions cannot cite other resolutions. The dependency
hierarchy is fixed rather than recursively summarized.
Unexamined readable evidence remains incomplete work, not semantic uncertainty.
Opaque source still permits a non-insignificant judgment. A significant
or uncertain member or check disposition cannot be hidden by a cumulative insignificant judgment.
Completed judgments are immutable.
`complete` returns `snapshotDigest`, `status`, `assessmentDigest`, and nullable
`error`. An uncertain evaluation returns `failed` with a diagnostic and makes the
run partial; only a resolved insignificant result permits publication.

`complete-partial --change-id --rationale` completes only an examined significant
refusal. It accepts a native short change reference and requires that significant
change's evidence and every requested context range. It reports partial coverage,
never full examination or approval. Missing evidence and uncertainty cannot
substitute for a supported significant conclusion.

`publish` takes nonempty `--attribution` and infers the repository URL,
optional Azure tenant, and active snapshot digest from the run record at
`--state-path`.
Only a completed insignificant live assessment can publish. Source/account
freshness, approval authority, pending reviews, and complete discussion are
rechecked immediately before the approval. GitHub sends the assessed source
commit with its approval; ADO publishes a retained-strength positive vote.
The single approval request is the final remote action. The provider's success
status finishes the operation without requiring an immutable review identifier;
request errors are reported without automatic resend in the attempt.
There is no approval postflight, reconciliation, or exactly-once guarantee.
Target-tip movement alone does not change source evidence. ADO's vote API has
no source-commit precondition, so a concurrent source change can race with the
request. Server-visible account pending threads, attention flags and declined
reviews block publication.

`notify` takes the same `--attribution` input and state-backed inference as
`publish`, but requires a completed significant or uncertain live assessment. Uncertainty
retains its explicit failure diagnostic after notification. It posts one standalone
needs-review comment with a Markdown heading and a list explaining only why
the existing approval cannot be renewed. It omits PR summaries, unrelated
discussion, coverage caveats, and workflow diagnostics.
It then dismisses the account's captured GitHub approving reviews or resets
captured positive ADO participation by removing that reviewer assignment.
This restores normal proactor eligibility when no other assignment remains.
Already-cleared approvals require no write. It preserves other accounts'
decisions, independent later approvals, and nonpositive votes. It never submits
a negative review or modifies existing discussion. GitHub requires
review-dismissal permission. Reset failures remain explicit even if the comment
exists. ADO has no atomic prior-state condition; a human reviewer change can
race with the request.
An account-owned `<!-- ss-autoreapprove-needs-review {JSON} -->` marker keeps
future inspections at `needsReview` without preparing or assessing source.
Only a strictly later approval by the authenticated account expires older
markers. Another account's approval does not.
Dry runs never post notices or change approvals.

Final skill output lists every in-range candidate with its repository, linked
PR number and title, and decision. `reviewNotice` distinguishes retained
refusals.

### Assessment records

All fields are required, nullable where stated, with unknown fields rejected.
These records are created and updated only through the native commands.

| Record | Fields |
| --- | --- |
| Assessment | `protocol: directV1`; `snapshotDigest`, `policyDigest`, `discussionDigest`, `inventory`, `inventoryDigest`, `sourceEvidence` map of change ID to source document, `sourceEvidenceDigest`, `contexts` map of stable reference to range, `checkpoints`, exact `documents`, `reads` map of reference to contiguous character count, `decisions` map of change ID to judgment, nullable `cumulative`, nullable `partial`, Boolean `complete`, nullable `assessmentDigest`. |
| Inventory | Full `oldCommit`, `newCommit`, `oldTree`, `newTree`; nullable `targetProjection`; complete ordered `changes`; Boolean `complete`. A projection records `targetRef`, `oldBaseCommit`, `newBaseCommit`, and `conflictedPathCount`. `oldTree` is the selected comparison baseline. Equal trees require empty changes. |
| Change | SHA-256 `id` binding kind and both sides; `kind` (`A`, `D`, `M`, `T`, `R`); nullable `old`, `new`. |
| Side | Exact UTF-8 Git `path`, full `object` ID, `mode`, and `content`. |
| Content | `kind: text` with UTF-8 `text`, `binary` / `tooLarge` with byte `size`, or `submodule`. Unreadable content is never empty text. |
| Source document | `snapshotDigest`, `changeId`, `kind`, nullable `old` / `new` source bindings, exact `patch` text, ordered `hunks` (`oldStart`, `oldCount`, `newStart`, `newCount`). |
| Source binding | Exact `path`, `object`, `mode`, and `contentKind` matching the inventory. |
| Context range | `request` (`changeId`, `side`, `startLine`, `lineCount`), `snapshotDigest`, `source` binding, zero-based half-open `startByte` / `endByte` and `startCharacter` / `endCharacter`, and exact UTF-8 `contentDigest`. Its reference is `CHANGE_ID:context:SHA256`, with the digest binding the complete range record. |
| Judgment | `disposition` (`insignificant`, `significant`, `uncertain`); nonempty `rationale`; nonempty unique `evidence` references; `concerns` and `interactions` arrays of nonempty text. |
| Checkpoints | Immutable `units`, `manifestDigest`; nullable bound `discussion`; `aggregates` map of judgment ID to dependency digests; `resolutions` map of check ID to bound judgment; unique `completedWork` identities; nonnegative `handoffs` and `checkpointProgress`. |
| Partial conclusion | Exact `changeId`, significant `judgmentDigest`, and nonempty synthesis `rationale`; completion retains incomplete evidence and change coverage. |
| Evidence unit | `id`, `snapshotDigest`, `parent`, original `reference`, ordered `ranges`, source/thread `bindings`, `totalCharacters`, `contentDigest`. Each range has `startCharacter`, exclusive `endCharacter`, and exact UTF-8 `contentDigest`. |
| Note | Nonempty `observations` and `interfaces`; `concerns` and `interactions` arrays; nonempty unique `evidence` references. |
| Bound record | Typed `value` and exact reference-to-content-digest `dependencies`. |
| Check | `id`, originating note/judgment `origin`, `kind` (`concern` or `interaction`), `observation`, and original supporting `evidence`. Its identity binds the originating record digest. |

Selected documents are exactly `significance-policy`, `assessment-contract`,
and `approval-discussion`. Inventory and assessment digests bind their content,
source snapshot, policy, context selection, and judgments. Content is bounded
to 1 MiB per text side and 64 MiB per inventory; limits produce explicit
unreadable evidence. `contentAvailable` reports whether every present side is
readable. Path/mode changes, additions, and removals have no categorical restriction;
opaque content cannot support an insignificant judgment. Risk assessment remains
the agent's judgment under the installed policy. Unsupported record schemas require a
new run rather than reinterpretation under a different judgment contract.
Native coverage proves delivery, not comprehension or that a summary captured
every implication. Workers must examine the complete final judgment/concern set
and necessary exact evidence. Context exhaustion remains incomplete; recursive
summarization and larger context are not substitutes.

### Needs-review notice recovery

Needs-review notifications use a separate schema-2 host journal under `review-notices`.
The journal contains `schemaVersion`, `scope`, and `attempts`. Each attempt has
UUID `runId`, typed `marker`, complete `body`, `state` (`intent`, `verified`,
or `refused`), and `resets`. Each reset has captured `reviewId` and `state`
(`pending`, `intent`, `verified`, or `refused`). The marker requires `schemaVersion: 1`, UUID `operationId`,
`scope`, approval `anchor`, assessed `sourceCommit`, `policyDigest`,
`assessmentDigest`, and nonempty `rationale`. Service comment creation time,
not a timestamp embedded in JSON, controls expiry.

Intent precedes the single comment request. `notify` recovery uses the original
run and reconciles a unique owned comment without repeating the request.
It then clears captured positive approvals, persisting each reset's intent
before its request and verifying current standing afterward. Only a pending
reset may start during recovery; an uncertain or refused reset is never resent.
Readback can settle a reset after the account clears the approval manually.
An incomplete reset remains an explicit notification failure.
Recovery requires the same utility version and supported run schema.
Incompatible run schemas fail without modifying the run or notice journal or
performing provider effects; read-only notice recovery is not an exception.
An uncertain notice effect is not repeated. A definitive refusal
requires a fresh run, while an accepted notice remains a conservative request
for a separate review even if source changes during posting. Edited, malformed,
or mismatched owned markers fail explicitly.

Publication results do not contain a host journal path or approval operation ID.
Clean preflight staleness uses bounded `refresh` and a new assessment.

## Errors

The typed `ErrorKind` vocabulary serializes in camelCase as `ambiguousInput`,
`ambiguousWrite`, `authentication`, `batchTooLarge`, `budgetExceeded`,
`contention`, `draft`, `evidenceDelivery`, `explicitRateLimited`,
`incompleteState`, `invalidInput`, `invalidResponse`, `invalidState`, `io`,
`journalFailure`, `permissionDenied`, `publicationTimeout`, `rateLimited`,
`renderer`, `retryExhausted`, `scopeChanged`, `service`, `staleEvidence`,
`staleGeneration`, and `staleState`. Human-readable details and backtraces are
not machine-readable contracts.
An ambiguous approval request is reported without an automatic resend in that
attempt. Notice and review-selection recovery follow their own contracts.

## Journal and result schema

Selection, confirmation, verification, and completion return the complete
persisted schema-4 journal.
All named fields below are required unless explicitly state-dependent.
Collections are JSON arrays, including when empty. Unknown schemas and
malformed or incomplete records are errors.

| Field | Value |
| --- | --- |
| `schemaVersion` | Integer `4`. |
| `sessionId`, `repositoryUrl`, `statePath` | Strings identifying the invocation, repository, and absolute journal path. |
| `selectionMode` | `available` or `assigned`; fixed for selection and confirmation. |
| `claimMessage` | Nonempty announcement prose persisted for replacement claims during confirmation. |
| `tenant` | Nullable Azure OAuth tenant string persisted for the reservation cycle. |
| `identity` | Authenticated identity object described below. |
| `status` | `selecting`, `claiming`, `claimed`, `activating`, `confirmed`, `completing`, `completed`, `discarding`, or `noCandidate`. |
| `target` | Null without a current reservation; otherwise the pull request target below. |
| `claim` | Null without a current reservation; otherwise the claim below. |
| `attempted` | Array of distinct positive pull request identifiers already attempted. |
| `diagnostics` | Array of objects with positive `pullRequestId` and nonempty `reason`. |

A target contains `platform`, `collectionUrl`, `organization`, `project`,
`repository`, positive `pullRequestId`, and `webUrl`. GitHub uses null for
`collectionUrl` and `project`. Azure DevOps records a collection URL and
resolved project/repository.

An identity contains `platform`, `id`, `displayName`, `uniqueName`, `descriptor`,
`accountType`, `kind`, and `evidence`. Identifier/name fields are strings or
null when unavailable; `displayName` is nonempty, using `unknown` if needed.
The authenticated identity requires `id`. `kind` is `person`, `service`, or
`indeterminate`; `evidence` is an array of strings. Identity comparisons use
descriptor, account identifier, and unique name rather than display name.

A claim contains `token` (UUID), `body` (announcement and marker), `id`
(remote comment identifier string or null), and `threadId` (Azure DevOps
thread identifier string, or null for GitHub). `claiming` has null remote
identifiers. Every later reservation status also requires `checkAfter`, an
offset-bearing timestamp, and complete remote identifiers. The target's pull
request identifier must appear in `attempted`.

The marker is a complete line, accepting LF and CRLF:

```text
<!-- ss-review-proactor:v3 session=SESSION_ID claim=CLAIM_UUID state=STATE revision=SOURCE_COMMIT review=PARTICIPATION_FINGERPRINT -->
```

`STATE` is `reserved`, `active`, or `completed`. `SOURCE_COMMIT` identifies the
reviewed revision and `PARTICIPATION_FINGERPRINT` identifies the reviewer's
current assignment and review state. Completion evidence excludes later
selection only while both values still match. Completion preserves the original
reviewed source revision while refreshing participation evidence.

The fixed preparation interval
is 60 seconds. A reserved claim lives for 60 minutes from service creation.
Confirmation changes the marker to `active`, which remains observable across
review pauses and expires only through explicit completion or cleanup.
Diagnostic reasons include `closed`, `draft`, `selfAuthored`,
`alreadyReviewer`, `alreadyReviewed`, `notAssignedReviewer`, `completedReview`,
`noRecentCommit`, `liveClaim`, `claimMissingOrExpired`, `competingClaims`,
`soleLiveClaimAfterPreparation`, `activeClaimVerifiedBeforePublication`, and
`reviewCompleted`.

## Development

Keep PowerShell 7.6 or later available as `pwsh` on `PATH` for the isolated
installer integration test.

Run from the repository root:

```powershell
pwsh -NoProfile -File ./scripts/Invoke-Tests.ps1 -Suite Rust
```

The runner prepares immutable provider and Cargo test artifacts before execution.
A nonzero exit is a failed check. Use `-RustTest native` for native integration
coverage and `-RustFilter` for a runtime name filter. See
[development testing](../../DEVELOPMENT.md#running-tests) for split preparation,
direct Cargo prerequisites, ownership, and cleanup. A direct Cargo test without
the provider prerequisite fails explicitly; fixtures never build missing helpers.
Use `scripts\Invoke-Tests.ps1 -Suite All` for combined repository testing.
Clippy and rustfmt are rustup components; no separate Cargo development-tool
installer is required.

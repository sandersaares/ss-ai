---
name: ss-test-audit
description: Audits test assertion sites against applicable internal or external contracts and emits a provenance-backed trace, scoped test inventory, and module-level evidence rates for a repository, path scope, or pull-request diff.
---

# ss-test-audit

Audit the tests in a repository or explicit scope and distinguish what each assertion proves from what its applicable contract promises. The workflow keeps deterministic inventory and evidence operations in `ss-ai`; the agent owns evidence selection and semantic classification.

The native workflow automates snapshot selection, evidence transport, batching,
and validation. It does not assign semantic labels, copy labels between unlike
predicates, or derive `Implicit` and `Incidental` from an assertion path.

# Continuation gate

Before ending a turn or emitting a final response (including after writing a
checkpoint or progress update), check the latest transition receipt's
`finalResponseAllowed` and `nextAction`:

1. `finalResponseAllowed: true` and `nextAction: "complete"` (the final
   `report` receipt): emit the Stage 5 summary.
2. Unrecoverable blocker (a concrete command, assertion, field, evidence, or
   environment diagnostic that requires user action; stale state or a
   conflicting accepted classification; a confirmed inventory omission such as
   a confirmed missing test row or `mockPredicateCrossCheck` mismatch from
   Stage 2; or an explicit platform interruption): preserve durable state and
   report the failed operation and exact diagnostic as incomplete.
3. Otherwise (`finalResponseAllowed: false`, with no unrecoverable blocker): do
   not end the turn or return an incomplete summary; immediately execute the
   receipt's `nextAction` according to
   [Follow the current directive](#follow-the-current-directive). A saved
   checkpoint, a corrected transient or agent error, audit size, candidate
   count, progress count, or user turn boundary is not a blocker.

Every pre-batch and batch transition (`initialize`, `review-candidates`,
`reinitialize`, `next-batch`, `submit`, `advance`, and `record-batch`) returns
`finalResponseAllowed: false` and a `nextAction` directive. The normal audit
progression runs continuously through:
`initialize` -> bounded `review-candidates` pages (when `candidateCount > 0`)
-> Stage 2 discovery reconciliation and optional `reinitialize` -> first
`next-batch` -> `submit` until `nextAction: "report"` -> `report` until
`nextAction: "complete"` and `finalResponseAllowed: true`. Even when
`initialize`, `review-candidates`, or pre-batch `reinitialize` returns
`nextAction: "report"` because zero assertions remain in scope, complete Stage 2
discovery reconciliation (or record the unavailable-runner discovery limitation)
before running `report` so a scanner omission is never published as an empty
audit. Retry the same compact submission only for a diagnosed submission
failure; after a retry succeeds, resume the loop immediately.

# Scope

Resolve the repository path from the invocation. If the user names a crate, package, path, or module, translate it to one or more exact repository-relative scope paths. Those paths control test and assertion inventory. The evidence index covers the repository-wide text snapshot under the normal traversal exclusions, plus explicitly selected source outside that walk, so public declarations and documentation outside a narrow assertion scope remain citable. `scopePaths` reports assertion coverage; indexed file and language totals report evidence coverage. Without a scope, audit assertions and evidence across the complete current repository.

Git comparison is the primary scope mode. A local branch name, explicit base
and head refs, or exact base and head commits all select the same immutable
Git diff workflow. The head ref need not be checked out and local refs require
no remote or network access. Use `--scope-path` only as an additional
file-or-directory filter.

A pull-request URL is a provider shortcut for obtaining the same base and head
inputs. Support GitHub and Azure DevOps browser URLs; never treat the provider's
generated merge commit as either endpoint. Native initialization audits
immutable head content, selects complete tests touched by exact edited lines,
keeps repository-wide head evidence, and preserves deleted-test provenance
without adding it to the live test inventory. Production-only edits and a pure
file rename produce an empty selection, and that empty selection remains
authoritative.

Use a new, empty state directory outside the repository, even for an audit limited by `--scope-path`. Reuse that directory only to resume the same audit. State created by another utility schema version is incompatible and must be rejected rather than migrated or interpreted.

# Evidence boundary

Determine each test's perspective before selecting governing evidence. An
**internal test** validates behavior for maintainers of a project or enclosed
implementation boundary. It may rely on private API documentation,
implementation guides, internal formats and schemas, and externally facing
documentation. An **external test** validates behavior available through a
supported external boundary. It may rely only on externally facing
documentation; private API documentation, implementation guides, internal
formats and schemas, and other private material cannot govern it.

Derive `internal`, `external`, or `unresolved` from platform conventions plus
the repository and project context. Unit-test ownership and compile visibility
usually indicate an internal perspective, while an integration target usually
indicates an external perspective. Names and directories such as `unit`,
`tests`, and `integration` are evidence, not classification rules. Determine
the applicable subject from the tested operation and project ownership, not
from the test directory. Test-target ownership, manifests, dependencies,
package boundaries, and the actual supported surface take precedence. A
diff-pruned caller set does not establish that the operation is internal or
that unlisted production callers are irrelevant.

Tests and documents each have scope. A document governs the project that owns
it and any child project whose hierarchy makes the document applicable. Prefer
the narrowest applicable child document, then use applicable ancestor-project
guidance for matters the child document does not redefine. Do not apply
sibling-project or unrelated repository documentation merely because it is
searchable. A private document owned by an internal boundary can govern an
internal test in that boundary but cannot govern an external test.

Shared assertions receive one classification row. Classify the tested
operation separately relative to each caller and semantically tested subject.
Validate decisive evidence for every applicable caller–subject pair. Internal-
scope evidence can support an internal pair even when another pair on the same
row requires separate external-scope evidence. Do not discard eligible
evidence for one pair solely because it cannot govern another pair. For any
ambiguous caller, perspective, scope, or document boundary, use the existing
clarification feature and preserve the best-evidence provisional judgment
rather than silently inferring eligibility.

An applicable promise must be authoritative wording for the test perspective
and scope. Declarations, type shape, naming, conventions, and comments can
guide `Implicit` or locate evidence; none alone promises an undocumented exact
behavior.

Before initialization, derive one contract profile for the audited
product/interface. Name its intended audience, supported entry points, explicitly
internal surfaces, admissible behavioral sources, non-authoritative sources,
and unresolved authority questions. Describe the authority's external or
internal documentation scope and its applicable project root. Every authority rule names the interface
and purpose it governs: `behavioralDesign`, `implementation`, `cliHelp`, or
`schema`. A `schema` authority governs exact machine-readable JSON, YAML, or
TOML format requirements through `sourceLine` evidence; use it for internal
format/schema promises rather than describing schema text as an implementation
guide.
Every rule in `authorities[]` must set `interface` to the exact top-level
profile `interface` string; distinguish sub-areas (such as packages, skills, or
documents) using `pathPrefix` and `scope`, not per-rule `interface` values.
Initialization rejects any authority rule whose `interface` differs from the
top-level `interface`.
An implementation rule is not globally inadmissible: it can govern an internal
test when the documentation scope and project applicability permit it, but it
cannot govern an external test. External authorities may govern both internal
and external tests. Authority follows the interface, purpose, documentation
scope, and test perspective, not the directory containing the assertion.
Include package README and design documents when they govern the audited
external interface, and private API, implementation, format, and schema
documentation when they govern internal tests. A profile decision applies to
every batch in that audit; do not reverse-engineer a policy separately for each
assertion.
Contract profiles use `subjectScopes` to declare each governed project or subject
root. Each subject scope has an `id` and `pathPrefix`; an ancestor subject scope
applies to child subject paths. Each authority declares
`documentationScope: "external" | "internal"` and `subjectScopeIds` so evidence
scope stays separate from the authority's own evidence path. Each
classification declares its semantically tested subjects directly in each
`testPerspectives` record. Every effective calling test must have an explicit
record for each tested subject, using its `testId`, `subjectScopeId`, and
`perspective: "internal" | "external" | "unresolved"`. Use `unresolved` when
the available operation and authority evidence cannot establish a perspective.
Use the batch's native `testPerspectiveHints` and their `basis` as optional
decision context. The batch generates hints for profile subject and caller
combinations, but bounded generation clears the entire hint list and sets
`testPerspectiveHintsTruncated` when it would exceed the limit. Hints neither
define the tested subject set nor make a test directory authoritative.
Determine every tested subject from the tested operation and project ownership,
inspect the full exported `subjectScopes`, and add required records even when
the batch has no matching hints. Callers do not inherit another caller's
perspective on a shared assertion.

Every citation receives the exact matching profile rule through native handle
resolution. For each independently documented fact, evidence must be eligible
for every caller–subject pair to which that fact applies. A `Documented` label
is eligible only when every external perspective has admissible external-scope
evidence for its subject. Internal perspectives may use admissible external-
or internal-scope evidence. Each
`Documented` label still requires at least one admissible rule, while
a non-authoritative citation may remain as contextual evidence. A citation from
an unresolved source remains a review limitation, not a silent promise. If any
caller–subject perspective on an assertion row is unresolved, use `Implicit`
with `Ambiguous` evidence for every label on that row and retain the existing
clarification or undecidable `reviewReason`. Do not resolve the perspective by
inference.

For a CLI, `--help` is a public help-surface contract. Record its evidence only
when the text is bound to the audited snapshot: prefer an agent-reviewed capture
that records the exact command and build provenance. A checked-in declaration
can be the fallback and must declare the same provenance plus limitations.
The native workflow never executes the audited CLI automatically. CLI-help
authority proves displayed options and help wording; it does not prove parser
acceptance, side effects, output at runtime, or other behavior. Keep separate
behavioral authorities for those claims.

Treat tool output as inventory evidence, not semantic authority. Do not classify an assertion with a keyword rule. Read the assertion's source, containing test, called API, and only the targeted contract evidence needed to explain its outcome.

Search handles bind a complete bounded documentation paragraph, list item, or
source line and identify its end line, owner, and structural source role. Use
those fields to preserve qualifiers, negation, cfg conditions, and context.
The source role is provenance, not authority; an excerpt in a public example or
authoritative design can still require independent wording before generalizing
it. A Rustdoc inline example illustrates that scenario and is not independent
proof of a broader promise. Rustdoc examples remain searchable as
`rustPublicExample` or `rustExample`; they are never assertion sites. Private
implementation, fixture, and test comments explain mechanics but do not become
applicable promises; authoritative private documents, unlike incidental
comments, may govern an internal test.

Search previews are bounded. When `previewTruncated` is true, run the
`evidence` recipe for the exact handle and inspect the complete source range
before using it. Never treat a truncated preview as complete contract evidence.

# Classification contract

Use one classification row with a nonempty, deduplicated `labels` array for
every assertion site. A label record carries the distinct observed fact it
supports, so do not attach two labels to the same undifferentiated fact.

- `Documented`: exact authoritative wording applicable to every caller–subject
  pair governs the tested outcome for that pair.
- `Implicit`: the applicable API, internal format, name, or convention makes
  the outcome a plausible guarantee from this test's perspective, but no
  authoritative wording promises that exact behavior.
- `Incidental`: the assertion observes private mechanics, private fixture
  state, or behavior the applicable contract permits but does not require.
  Explain why no governing promise applies. Internal evidence that governs an
  internal test remains ineligible for an external caller.
- `IntentionalIncidental`: the test contains an exact nearby comment that
  explicitly declares its private implementation dependency. Native validation
  requires the source-line citation for that comment. The viewer labels this
  as `Incidental (intentional)`.

One assertion can carry multiple labels when its source predicate independently
constrains separate facts. For example, one exact comparison may be
`Documented` for a promised round trip and `Incidental` for a separately
constrained undocumented spelling. Never create a label from logical
entailment that the predicate does not independently observe.

Use `Confirmed` only when the label's cited evidence establishes that label's
relationship. Use `Ambiguous` for `Implicit` or other genuinely uncertain
evidence. Do not invent citations to remove ambiguity.

External observability alone does not create an external promise. A private
implementation comment alone does not create authority. Authoritative private
documentation can govern internal tests within its scope, but cannot govern
external callers.

Every fresh row records `judgmentBasis: "predicateEvidence"`. Path prediction,
template interpolation, and directory-wide classification are not semantic
review and remain explicit blockers even when their transport is valid.

# Stage 1: initialize an immutable audit

Use the absolute state directory path. If resuming, retain its exact path and skip initialization after verifying the retained `auditId`, repository, and snapshot summary from the last session.

Single-quoted command placeholders preserve literal backslashes, `$`, and
spaces. Double every apostrophe inside substituted single-quoted PowerShell
text. For free-text searches and paths that can contain apostrophes, follow the
same rule rather than changing the surrounding quote style.

For a Git-diff audit, `selection.selectedTests[].reason` explains why each live
test entered the denominator, while `selection.deletedTests[].reason` explains
why an old declaration is provenance only and has no live test or assertion
row. Preserve both fields in handoff and reporting; do not reinterpret a deleted
reason as a selected denominator entry.

For a branch audit, pass `--head-ref` directly. Add `--base-ref` whenever the
intended integration base is known. Omit the base only when native inference
can use one reliable configured non-mirror upstream or one distinct ancestor
branch. Git does not persist branch creation parentage. A same-name remote
tracking branch is a mirror, not an integration base. More than one distinct
ancestor branch is ambiguous: retain the native error and ask for `--base-ref`;
do not choose `main`, an upstream mirror, or a stacked parent silently.

`--comparison merge-base` compares the resolved merge base to the head and is
the default for ref input. `--comparison exact` compares the supplied base
directly to the head and requires an explicit base ref. Full-OID input defaults
to `exact`; GitHub and Azure DevOps shortcuts explicitly select `merge-base`.
This affects only comparison endpoints;
inventory selection and evidence rules remain identical.

For a pull-request URL, run the provider shortcut exactly once and retain its
output for the whole run:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$pullRequest = & '{{SKILL_ROOT}}\scripts\Resolve-PullRequest.ps1' `
  -Url '{{PULL_REQUEST_URL}}' `
  -RepositoryPath '{{REPOSITORY_PATH}}' |
  ConvertFrom-Json
foreach ($commit in @($pullRequest.baseCommit, $pullRequest.headCommit)) {
    $previousNativePreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        git --no-pager -C '{{REPOSITORY_PATH}}' cat-file -e "$commit^{commit}"
        $exists = $LASTEXITCODE -eq 0
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativePreference
    }
    if (-not $exists) {
        git --no-pager -C '{{REPOSITORY_PATH}}' fetch --no-tags `
          $pullRequest.remoteName $commit
        git --no-pager -C '{{REPOSITORY_PATH}}' cat-file -e "$commit^{commit}"
    }
}
if (-not $pullRequest) {
    throw 'Pull-request resolution did not return one provider-neutral comparison.'
}
```

| Placeholder | Description |
| --- | --- |
| `SKILL_ROOT` | Installed `ss-test-audit` skill root. |
| `PULL_REQUEST_URL` | GitHub or Azure DevOps pull-request browser URL supplied by the user. |
| `REPOSITORY_PATH` | Absolute local repository path whose Git remotes must identify the PR repository. |

The shortcut maps GitHub `baseRefOid/headRefOid` and Azure DevOps
`lastMergeTargetCommit/lastMergeSourceCommit` to the same comparison. It verifies
the provider repository against local Git remotes and rejects ADO's
`lastMergeCommit`. Retain the JSON locally and do not call the provider again
while resuming. If either object is absent locally, fetch it from the verified
matching remote without changing refs or the checkout, then retry the
object check. Pass the retained `baseCommit`, `headCommit`, and
`merge-base` comparison to initialization. The provider source and target
commits are never used as a raw exact range; native code derives the merge base.

Audits of Git working trees require a local `git` executable in the environment
that runs `ss-ai`. Non-Git directories do not require Git; if Git is missing,
report the prerequisite instead of changing the checkout classification.

Create the strict contract profile before initialization and run `ss-ai test-audit
initialize` using the first recipe in [commands.md](commands.md#initialize).
Pass `--contract-profile-path` and pass `--scope-path` once for each resolved
scope. If initialization reports an unsupported-language or parse-fallback
diagnostic, retain that diagnostic as a coverage limit; do not describe the
later inventory as exhaustive.

Record the returned `auditId`, `snapshotSha256`, `contentSha256`,
`contractProfileSha256`, counts (including `candidateCount`), correction count,
state paths, and diagnostics count in the session checkpoint, then follow the
returned `nextAction` under [the continuation gate](#continuation-gate).

When `initialize` returns `nextAction: "review-candidates"`, run the paginated
`review-candidates` recipe from
[commands.md](commands.md#review-inventory-candidates-and-corrections) starting
at `--offset 0` with `--count 25`, advancing by `nextOffset` until `remaining`
is `0`. Review every fallible, control-flow, and test-trait callback candidate
page while the journal is empty. For confirmed exclusions, create one strict
correction record and run `reinitialize` into a new state directory. A
successful `reinitialize` replays only source-identical accepted work, reports
excluded accepted rows, and returns `nextAction` (`"next-batch"` or
`"report"`) with `finalResponseAllowed: false`. Review that receipt and
immediately follow its `nextAction`; do not copy a row whose source key or
caller identity cannot be resolved.

Persisted audit state and inventory use schema version 16 with judgment rubric
version 5. The perspective-aware contract profile interface uses schema version
3. Candidate review pages use
schema version 2. Semantic submissions use schema version 4; final reports use
schema version 10 and comparisons use schema version 7. Use the same utility
version throughout one audit. A reader rejects state from another schema version
without changing it. Do not edit, migrate, or reinterpret an old inventory.

Contract profile `sourceRoles` use the native evidence-index vocabulary:
`markdownDocumentation`, `markdownExample`, `rustExample`, `rustItemDoc`,
`rustModuleDoc`, `rustPrivateModuleDoc`, `rustPublicExample`,
`rustPublicItemDoc`, `rustReachabilityUnresolvedDoc`, `rustTraitDoc`, and
`sourceLine`. Rust public module and item prose use `rustModuleDoc` and
`rustPublicItemDoc`; private module and item prose use
`rustPrivateModuleDoc` and `rustItemDoc`; module prose whose reachability cannot
be established uses `rustReachabilityUnresolvedDoc`. Use those distinctions when selecting external
documentation rather than inferring visibility from a shared item-doc role.
An empty array matches every role under that rule's path. Initialization
rejects an unknown role and any authority rule that matches no indexed source;
use the returned `sourceRoles` array as the authoritative vocabulary.

For Rust visibility, use native reachability roles only within the supported
structural cases. The conservative scan may distinguish public ancestry,
attributes, conventional directly declared public modules, named re-exports,
public fields and variants, and exact inherent impl receivers, but it does not
provide comprehensive Rust module, macro, feature, or re-export resolution.
Crate-root inference accepts only conventional `src/lib.rs` or `src/main.rs`
roots, including a non-root crate only when its ancestor manifest is present.
An out-of-line module with `#[path]` or an actual path-bearing argument inside
`cfg_attr(...)` remains unresolved. Conditional path overrides prevent
conventional module promotion even when the active configuration is unknown;
feature or condition names that merely contain `path` do not count as overrides.
Treat
unresolved or unsupported module/re-export relationships as
`rustReachabilityUnresolvedDoc`, not as external authority. Do not infer public
reachability from a matching name. Known private inline module documentation is internal-normative when an
internal authority applies; it is never external evidence. Reachability-
unresolved out-of-line module documentation remains ambiguous and cannot govern
external callers. Private behavioral-design documentation is eligible only
for an internal perspective and internal documentation scope.

Before initialization, reconcile the profile's `entryPoints` and
``internalSurfaces` against resolved public re-exports, their feature conditions,
and the purpose of each cited document. A feature-gated re-export can be public
for that supported feature even when the backing module is internal. A design/implementation companion can govern internal tests when its scope is
applicable. It becomes external authority only if externally facing,
authoritative wording establishes that role. Record unresolved contradictions
in the profile instead of silently resolving them per assertion.

Use the optional initialization correction record from
[inventory-corrections.schema.json](schemas/inventory-corrections.schema.json)
only when source syntax cannot establish whether an exported candidate extracts a
test fixture. Bind every entry to the exact audited repository revision, source
path, line range, and scanner expression, and explain why the site is not an
audited predicate. The scanner applies these reviewed exclusions before it
publishes the immutable inventory and records them as provenance diagnostics.
Each correction states `candidateRole` (`fixtureSetup`, `faultInjection`, or
`cleanup`) and `candidateDisposition: "excluded"`. Pass the file with
`--correction-path`; there is no post-initialization edit.
Never classify a known fixture extraction as `Incidental` merely to finish a
batch, because that keeps it in assertion denominators.

If an existing snapshot contains a detected miscount or has an incompatible
schema, preserve that state directory as evidence. Reinitialize a new state
directory at the same immutable repository revision with the corrected utility
and any necessary initialization corrections. Reconcile prior accepted semantic
judgments against the new snapshot by rerunning evidence searches and building
fresh submissions; do not copy old audit IDs, snapshot digests, evidence handles,
or source citations blindly. Export and classify from the new state. Discard
old batch files as transition inputs; do not submit them to the corrected audit.

An initialization correction is exclusion-only. It can remove an existing
ambiguous assertion candidate but cannot insert a missing test record. Do not
use a correction to acknowledge a runner-only test or to continue with an
incomplete inventory.

Do not stop a successful `continue` loop merely because one inventory
discrepancy is ambiguous. Record unsupported or ambiguous forms as a
diagnostic/review limitation and continue classifying. For a confirmed missing
test row, preserve the state, stop the audit before semantic classification or
reporting, and wait for a corrected scanner. Reinitialize a fresh immutable
state at the same source revision; do not copy the old state or batch. Record a
source-keyed revalidation list using `path:start-end:expression`, the old test
or assertion ID, and the disposition (`missing test`, `phantom test`,
`phantom assertion`, `fixture correction`, or `mock predicate`). Re-run evidence
selection and semantic judgment for every listed source key even if its
classification survived on another audit.
For a proven fixture
false positive, preserve the current state, create a revision-bound correction
record, reinitialize a new audit, and replay only source-identical semantic work
with fresh evidence handles. A changed denominator requires a corrected report,
not an `Incidental` label or invented classification.

# Stage 2: inspect inventory and cross-check discovery

Do not raw-dump `inventory.json` or `search-index.jsonl` into the conversation. Use `next-batch` for assertions, `context` for the complete bounded enclosing test or helper, and `search` for targeted evidence.

Compare the native inventory with an independent repository test-discovery method when the repository provides one, such as a language test runner's list mode. Verify the runner is available and run it in the audited checkout in the same invocation, or explicitly select its manifest (for example, `cargo test --manifest-path "{{AUDITED_MANIFEST}}" -- --list`, where `AUDITED_MANIFEST` is the absolute manifest path for that checkout in the runner's environment). For PowerShell Pester 5 suites, use the discovery-only recipe in [commands.md](commands.md#cross-check-pester-5-discovery). For a platform-specific scope, match the audited platform; for a Linux scope from Windows, use WSL when available. If the matching environment or runner is unavailable, record a discovery limitation rather than relying on a host-only result or installing tools. Do not execute arbitrary test suites merely to invent a list.

For a pinned Git-diff audit, reconcile only tests selected by `selection.selectedTests`
and changed shared helper sites that have no live caller in that selected
inventory. A runner row for an untouched neighboring test is outside the audit
denominator and is not a scanner omission. Preserve `selection.deletedTests`
only as provenance. The selected inventory is authoritative for candidate
review, batching, classifications, gap counts, and report denominators; never
augment it from the repository-wide runner output.

Do not reconcile Rustdoc entries from Cargo's runner with the test inventory.
Rustdoc inline examples are API documentation: the scanner preserves them as
searchable evidence but deliberately excludes their code and execution flags
from test and assertion rows. When runner output includes doctests, filter those
rows out before comparing ordinary targets with the native inventory. Intentional
exclusions need an explicit scanner diagnostic or a documented runner/platform
reason. A supported ordinary runner-only row with no matching native test is a
confirmed scanner omission, not an intentional exclusion and not a correction
case.

Reconcile discrepancies before classification:

- parser-backed Rust records `#[test]`, recognized test attributes, assertions, panic expectations, test-owned `static_assertions` checks (including `assert_eq_size!`), and direct failure branches. It excludes Rustdoc inline examples from test inventory and assertion discovery while retaining their complete `rustExample` or `rustPublicExample` ranges as documentation evidence. Ungated production compile-time guards remain implementation constraints and do not create test records;
- compile-only checks count at a call site that instantiates an empty generic helper with trait bounds, rather than at the helper declaration;
- fallible value access in test code may appear as `fallibleValueCheck` sites. Judge these individually: a standalone `.expect(...)` on an extracted API value can verify presence, while lock, pointer, join, ownership, and other fixture extraction remains excluded. Do not blanket-count every `unwrap` or `expect`;
- a candidate export can distinguish an observation from fixture setup, fault injection, or cleanup. Resolve `fallibleValueCheck` and `unexpectedBranch` candidates before semantic classification. An included candidate must explicitly use `candidateRole: "observation"` and `candidateDisposition: "included"`; any other role requires a correction in a new initialization. Do not count a consumed injected fault as a second assertion;
- a discarded standalone `unwrap_err()` or `expect_err(...)` in test context is a
  fallible-error predicate. Count the statement once even when the caller
  ignores the returned error payload. A simple named binding followed
  immediately by `drop(binding)` is the same observation, including qualified
  `std::mem::drop`, and counts at the extraction call. Do not add a site when
  the extracted error is consumed by a later assertion or appears inside an
  already counted predicate;
- a test-local trait/callback implementation assertion receives an explicit
  review candidate. Inspect whether it deliberately returns an error or panics
  for the code under test to handle, or independently checks callback arguments
  or behavior; do not blanket-exclude trait implementations. If it introduces
  a failure for the code under test, exclude it through a fresh initialization
  correction and keep downstream unwind or recovery observations in the
  denominator.
- public trait method examples inherit the trait's public structural role even
  when the method signature lacks a `pub` token. Treat that role as provenance;
  separately decide whether the contract source is normative and applicable.
- an ordinary `.unwrap()` remains setup. Rustdoc example code is documentation and never contributes assertion sites, including display-only `.unwrap()` calls;
- recognized panic expectation helpers such as `assert_panics` count once, while a panic deliberately triggered inside that expectation does not count again;
- test-owned mock `.withf(...)` argument matchers contribute `mockArgumentCheck`
  sites, and explicit `.times(...)` constraints contribute separate
  `mockCallCount` sites. Unconditional return setup contributes no predicate and
  argument constraints do not imply call cardinality. Before classification,
  compare the `mockPredicateCrossCheck` source-marker and inventoried-predicate
  counts for each file; a mismatch blocks publication as an inventory omission,
  even when the runner's test list matches;
- C#, Java, JavaScript, TypeScript, Python, Go, Kotlin, and PowerShell use deliberately narrow text patterns;
- multiline synchronization access is identified from the receiver's proven
  `Mutex`, `RwLock`, or `JoinHandle` type, including fields typed in the current
  impl. Recognized lock, pointer, join, ownership, and fixture extractions leave
  the assertion denominator automatically and retain correction diagnostics;
- unsupported source language text remains searchable but receives no assertion or test inventory;
- syntax rejected by the Rust parser uses a Rust text fallback and carries a diagnostic.

`conditionalAssertion` diagnostics are coverage metadata. Continue semantic
classification; record the effective `cfg`/`cfg_attr(..., cfg(...))` context in
the judgment only when it affects the contract interpretation. Instrumentation
attributes such as `cfg_attr(coverage_nightly, coverage(off))` do not gate the
owner and do not produce this diagnostic. A diagnostic alone is not a command
failure and does not authorize stopping the batch loop or reporting an audit as
incomplete.

Ordinary traversal skips generated and tool-state directories such as `target`, `node_modules`, and build-output directories. Select these directories explicitly when they belong to the requested source scope. Git administrative data (`.git`) is not source and cannot be selected. The native tool rejects a symbolic link used as the scope and does not follow nested symbolic links; nested omissions receive a diagnostic.

Shared helpers, callbacks, and destructors count once at their definition. Production assertions and defensive branches do not become test assertions merely because tests call a same-named method. The Rust inventory links a shared assertion only from direct AST-visible free-function or qualified-path calls in a test; it does not infer callers from comments, function declarations, method calls, trait callbacks, or substring matches. Preserve every native caller link and add semantically confirmed `callingTestIds` in the classification record when static syntax cannot identify a call. Supply `unlinkedReason` rather than guessing when no calling test can be established.

Panic sites in test-owned `Drop` implementations do not count when they exist only to drive an expected unwind. Assertions in such callbacks remain countable and may require agent-owned caller confirmation.

# Stage 3: classify assertions in batches

When the host supports delegation and the task calls for a bounded worker, use
the custom agent profile `ss-test-audit-worker` while retaining any explicit
model, reasoning, and context-tier overrides from the assignment. Workers may
transport and inspect evidence, but only a worker assigned semantic judgment
may classify assertions.

Execute `next-batch` as specified in [commands.md](commands.md#export-the-next-assertion-batch). Keep the default count of 25. Read `displayPath` with `view` (use `view_range` for a large or spilled display), and retain the companion machine record at `batchPath` unchanged for `submit --batch-path`. Do not write PowerShell projection scripts to reinterpret it.

Read only the exported batch display, its local context, and targeted evidence searches. For each assertion:

Before the numbered checks, read the contract profile exported in the batch and
retain its declared audience, entry points, authority rules, authority
scopes, test perspectives, effective callers, and unresolved questions for
this judgment.
Before scaling beyond a bounded calibration sample, classify representative
counterexamples that place the same public fact in different test directories,
place private mechanics beside a public fact, distinguish CLI help presence
from runtime behavior, and leave one legitimately undocumented outcome. Compare
each result to the actual predicate and the governing clause. Do not impose a
`Documented` quota or relabel by path, repetition, or label distribution.
1. Confirm that the source site belongs in the denominator. Distinguish extracting an API result from acquiring a fixture, lock, guard, pointer, join result, or other test-owned storage. Distinguish a consumed fault stimulus, setup-only candidate, cleanup-only candidate, and an unexpected-branch observation. Setup-only and cleanup-only candidates are excluded before classification. Use the initialization correction path for a non-observation candidate; do not hide it by choosing `Incidental`.
2. State the weakest outcome the predicate actually demonstrates. Name the tested subject, preconditions, observation point, and polarity. Test names and panic messages are context, not evidence of a promise.
3. Split independently constrained facts in the reasoning, including exact
   counts, values, order, traits, and message matching. Keep one classification
   row for the source site and one label record per distinct observed fact.
   For each label, identify what this predicate newly distinguishes at its own
   source location after preceding setup has executed. Do not assign a separate
   label to a prerequisite already established by an earlier `unwrap_err`,
   extraction, type narrowing, setup assertion, or logical implication of that
   prerequisite. A following predicate only receives labels for the extra facts
   it independently distinguishes. Keep nearby setup and later site context in
   the citation/rationale, but do not move an already-proven outcome onto the
   later site.
   Treat `precedingRejectionObservations` in the batch card as a bounded
   precondition fact. Each entry identifies an earlier `unwrap_err` or
   `expect_err` line in the same owner, whether or not that extraction entered
   the counted assertion inventory. Start the later predicate's labels after
   that established rejection; do not credit the later predicate with generic
   rejection solely because the extraction lacked an inventory row.
   Do not count the same nested expectation as an additional outer predicate.
4. Identify the actual operation, semantically tested subjects, applicable
   perspectives, and candidate authority. For every effective caller and tested
   subject, determine the perspective and the document scopes applicable to
   that caller–subject pair. Prefer operation-specific externally facing
   wording for external perspectives and use applicable private documentation
   or internal formats for internal perspectives. Parent-project documentation
   applies only through an established hierarchy. Keep evidence eligible for
   each resolved pair independently; a citation that cannot govern one pair can
   still support another pair on the same row. A public API used only for setup
   and private fixture comments can explain context but cannot create a promise
   by themselves.
   For generated types and constructors, separate three evidence questions:
   structural availability, fixture provenance, and contract meaning. Record
   exact locked source or expansion evidence when it is reproducibly available
   in the audit evidence boundary; otherwise mark structural availability as
   unknown. Structural visibility is not normative contract wording. A
   private-fixture constructor does not by itself disqualify a semantic
   observation through a public getter, but the fixture must independently
   establish the meaning of supplied values before the getter can prove that
   meaning.
   When deciding whether a trait is `Implicit` or `Incidental`, first identify
   the checked type's downstream/public reachability. A bound on an exported
   type can be plausible public usage despite missing prose; a bound on a
   private helper has no public use unless the test proves its supported path.
   Missing documentation alone does not turn a downstream-observable public
   bound into `Incidental`.
5. Identify the decisive clause, not merely a nearby paragraph on the right API. State how it requires the observed predicate for this subject, perspective, scope, and precondition set. Distinguish a producer's state guarantee from an observer's query, permission (`may`) from obligation (`must`), and the first observation from later registration or cleanup states.
   Before selecting a clause for a `Documented` label, verify that it belongs to
   the public operation or declaration whose behavior the assertion observes.
   If the clause belongs to a delegated callee, another operation, or a
   different construction path, identify separate public wording that binds
   the tested operation to that postcondition. An internal call alone proves
   implementation delegation only for the current revision. A genuine public
   delegation remains valid when its governing wording is explicit.
   Submit the selected clause verbatim in `decisiveClause`; the native validator
   requires it to occur in an admissible cited range.
   Examples, including Rustdoc inline examples, are illustrative unless a
   contract-authority rule explicitly establishes broader semantics; never use
   example approval to replace the missing normative statement. A `Documented` label requires the
   decisive clause in public documentation, item/module/trait docs, or an
   independently authoritative design passage. Do not finish submission with
   an example-only decisive clause plus a review note that acknowledges the
   missing normative wording.
6. Ask whether a contract-conforming implementation may make this predicate fail for the stated subject and conditions. Decide whether the outcome is required, only permitted, or unaddressed. A missing search result does not prove absence; refine the search and preserve ambiguity.
   Reconstruct visibility schedules separately for each endpoint: writer
   identity, write point, intervening operations, reader identity, reader
   region, and the exact observation point. A thread joining or being pinned at
   one point does not prove visibility at a later point after the endpoint
   changes; apply documented same-region, cross-region, and eventual-ordering
   caveats to the actual schedule. For a loop, evaluate materially different
   iterations before assigning one site label.
   For address or storage checks, name the public relationship the predicate
   represents. A distinct callback-local address can occur without proving
   region-local residency or cross-call persistence. Treat a proxy as partial
   evidence unless the applicable contract explicitly requires the observable proxy
   itself.
   For a private-layer observation, name the public operation or result it
   represents and give a concrete contract-conforming alternative under which
   that public result remains correct while this private predicate fails. Do
   not treat “the code feeds the API” or “the code is inside a platform layer”
   as a substitute for this equivalence argument.
   For a `substring`, `presence`, or `other` observation used by a `Documented` label, record a concrete alternative result that still passes the predicate in that label's `passingCounterexample`. This separates necessary conformance from evidence that would prove the claimed relationship.
7. Use `Documented` when a distinct observed fact is explicitly required;
   use `Implicit` for a named plausible guarantee from the applicable
   perspective with stated missing wording; use `Incidental` and name the
   observed private choice, fixture state, or permitted alternative when no
   applicable promise applies. Add
   `IntentionalIncidental` instead of ordinary `Incidental` only when an exact
   nearby test comment explicitly declares that private dependency. Cite the
   comment in that label's `citationHandles`. Do not claim author intent without
   that source.
   For every `Implicit` row, populate `reviewReason` using `Documentation
   clarification: ...` for an actionable contract, documentation-scope,
   test-perspective, or authority-boundary gap, or
   `Undecidable with available evidence: ...` when bounded evidence or a
   `contract-profile.json` `unresolved` authority item prevents resolution.
   For a shared assertion, name the caller whose perspective or document scope
   prevents eligibility. Do not choose `internal` or `external` merely to
   clear the row.
   Reserve `Documentation alignment: ...` for resolved (non-`Implicit`) rows
   that still need a post-answer wording note.
   Also populate `reviewReason` on any assertion whose authority depends on an
   `unresolved` item in `contract-profile.json`. When multiple sites share the
   same maintainer-actionable `Documentation clarification:` question, attach
   `clarificationGroup` and reuse any matching `id`, `question`, and `rationale`
   listed under `registered clarification groups:` in `displayPath`.
   For every non-documented label, record `inspectedAuthorityRuleIds` for the
   profile rules actually inspected and `missingPremise` for the exact public
   wording that is absent. A citation can prove the context examined, but a
   missing premise is not a citation handle and must not be fabricated as one.
   Set `observationStrength` for every label.
   An exact equality to one permitted spelling does not automatically create
   another label.
   A logical implication such as "this literal is a valid result" or "this
   literal is parseable" does not create a separately constrained documented
   component when the predicate's only oracle is the exact literal. Add
   separate `Documented` and `Incidental` labels only when the source predicate
   independently constrains a documented fact and a distinct undocumented
   detail. Each label must name its own observed fact and evidence. Classify
   repeated copies under the
   same decision rather than counting them as separate policy discoveries.

   Calibration:
   - Exact `emit(values) == "0-3"` when public wording permits any parseable
     nonempty spelling is `Incidental`: it observes the implementation's chosen
     literal, not a promised canonical spelling. Its passing output entails
     validity, but the predicate does not separately check validity.
   - `parse(emit(values)) == values` is `Documented` when the contract promises a
     round trip.
   - `parse(emit(values)) == values && emit(values) == "0-3"` has
     `Documented` and `Incidental` labels: the first fact is required and the
     second constrains an unspecified spelling.
   - Exact `emit([]) == ""` is `Documented` when the applicable contract explicitly
     promises the empty result, and a contract-conforming alternative spelling
     does not exist.
   - For a hand-constructed error, decide separately whether downstream users
     can construct that fixture, where its supplied values originate, and what
     the getter promises to return. A getter promise cannot by itself establish
     how production code constructs the value.
   - A caller's documentation that it fits or moves `T` does not inherit a
     callee's separate promise about exact declared byte length through an
     internal call. Require caller-owned wording that binds the caller to that
     length postcondition before assigning `Documented`.
   - A `Safety` precondition states what an unsafe caller must guarantee. It
     does not promise a panic when the caller violates the precondition.
     Without separate public evidence, a defensive panic remains `Incidental`.
   - A whole-argument sequence comparison can independently distinguish
     presence, position before a forwarding delimiter, and relative order when
     the public claim separately promises or the private implementation
     constrains each of those facts. Record one label per independently
     observed fact, not one per superficial string component.
   - An `unwrap_err()` followed by a subtype query establishes rejection at the
     first site and subtype at the later site. Do not label the later query as
     also constraining generic rejection unless that predicate itself can
     distinguish a separate rejection property after extraction.
   - For a singleton range, identify the syntax/constructor rule that determines
     the sole semantic value. Do not infer a lexical spelling guarantee from
     range semantics.
   - For stepped or equal-endpoint ranges, apply the public domain and stepping
     rule as a general rule when that rule is documented, even without the
     exact literal example. Keep `Implicit` when the rule is only inferred or a
     critical input precondition is unstated. Record `reviewReason` for genuine
     ambiguity rather than deriving a package-specific result.
8. Verify exact citations, each caller–subject perspective, document scope and
   hierarchical applicability, every pair's evidence eligibility, caller
   attribution,
   `reviewReason` (required on every `Implicit` row and whenever an assertion
   relies on an `unresolved` profile authority), `clarificationGroup`
   consistency against `registered clarification groups:` in `displayPath`,
   and any explicit unlinked reason before submission. Reject an unlinked
   explanation when native or agent-confirmed effective callers already exist.

Use `unresolvedCallerReason` for a possible additional indirect caller that still
needs inspection. Each label owns its `evidenceStatus`; do not use one label's
certainty as evidence for another, or mark an assertion unlinked when effective callers
already exist.

Populate `reviewReason` on every `Implicit` row and whenever authority or
applicability remains unresolved after the bounded evidence process (including
assertions affected by `contract-profile.json` `unresolved` items). Native
validation requires every `reviewReason` to start with one of the structured
prefixes below followed by nonblank text, without inventing a citation or
changing the classification labels:

- `Documentation clarification: ...` for an actionable gap in the public or
  maintainer-facing wording;
- `Undecidable with available evidence: ...` when no bounded source can resolve
  applicability; preserve the best-evidence label but explicitly mark the
  judgment as provisional.

After a maintainer answer resolves the behavior, update the substantive
judgment and remove the clarification request. If documentation still needs a
wording change, record that as `Documentation alignment: ...` context in the
row's review note, not as another clarification question. The viewer
deliberately does not queue wording-only alignment notes as unanswered
questions.

Do not use this field to ask that private implementation detail become a public
guarantee. Final reports emit these requests in a separate manual-clarification
queue; the queue does not change classification counts.

When several sites ask the same maintainer-actionable question, keep each
site's original note and source context, then group only the repeated question
for one response. Define the group by the governing public decision one answer
would resolve, not by token similarity or wording normalization. One group
title should remain true for every member; preserve each concrete failure,
source operation, and original request separately. The same group may span
different batches or model runs.

For example, missing required package configuration and malformed package
manifests can share one question about whether invalid manifest state is an
error or an outside-package result. Keep unreadable, vanished, or absent
manifests in separate groups because availability/read timing can require a
different answer. Likewise, an unresolvable target path and a target outside
the workspace are different questions, not one "path problem" group.

An `Undecidable with available evidence` note records an environmental or
evidence-bound uncertainty; do not rewrite it into a documentation
clarification or merge it with a maintainer-actionable request. Repeated
wording does not merge distinct missing sources, preconditions, or source
operations.

For a grouped decision, apply one governing response to the group only when it
resolves every listed member. If a response applies only to some members,
retain the group as partial and record site-specific overrides or leave the
other sites open. The viewer reports answered question groups separately from
the original request count so one group answer does not imply independently
answered rows for every site. A group response applies in export only to
members without site overrides, and the export emits each override as a
separate answered entry.

Record grouping in the classification row's `clarificationGroup` object. Its
stable `id`, canonical `question`, and `rationale` explain why one answer
resolves every member without relying on keyword similarity. Reuse the exact
`id`, `question`, and `rationale` listed under `registered clarification groups:`
in `displayPath` across batches in one audit; native validation rejects a reused
ID with different question or rationale. Do not group `Undecidable with
available evidence:` or `Documentation alignment:` notes.

For a compatible report with eligible ungrouped `Documentation clarification:`
rows, a read-only
[grouping overlay](schemas/clarification-group-overlay.schema.json) can supply
exact audit, snapshot, member IDs, question, and rationale to `render-viewer`.
It is presentation metadata bound to one audit snapshot, not a replacement for
semantic evidence and not a migration of stored audit state.

When a nearby test comment explicitly documents dependence on private mechanics,
use `IntentionalIncidental` and cite that comment. This records evidence that
the dependency was deliberately described; it does not infer author intent
without a source comment.

Search API docs, design docs, public declarations, trait implementations, and inherited contracts using [commands.md](commands.md#search-evidence). Group independent evidence lookups into one `search` command by repeating `--query`; the command returns one result page per query. Supply `--kind` to narrow queries only when the target is already clear. Terms within one query are combined as an AND query.

Use `context` first when the compact card omits setup or observation timing.
Its bounded owner source, native caller evidence, unresolved candidate evidence,
and nested assertion list distinguish an API result from fixture acquisition and
show whether a predicate observes behavior before, during, or after a callback or
caught panic. For inherited external contracts that are absent from the index,
record the missing evidence source; do not silently convert a convention into a
citation.

Use whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file) to write one compact submission matching [compact-submission.schema.json](schemas/compact-submission.schema.json). Copy the current batch result's `batchFingerprint` exactly; do not recompute it or copy a fingerprint from an earlier generation. `submit` uses that fingerprint to bind the rows to the exact current `batchPath`. Each `citationHandles` entry must be an exact `evidenceHandle` returned by search. Multiple citations are independent array entries.

For a fresh row, supply assertion ID, actual outcome, and a `labels` array.
Each label supplies classification, evidence status, a distinct observed fact,
rationale, citation handles, observation strength, and applicable reasons.
Supply `judgmentBasis: "predicateEvidence"`. For a CLI-help `Documented` label,
set `claimScope: "helpSurface"`; use `runtimeBehavior` only with behavioral
authority. A worker or subagent may transport a completed semantic decision but
must not generate the decision from a path, label template, or interpolated
rationale.
A `Documented` label also carries a decisive clause. Weak documented
observations carry a passing counterexample. `IntentionalIncidental` includes
the exact nearby comment handle among its citations. Uncertain source candidates
carry candidate role and disposition at row level.

Do not transcribe a caller ID for a directly owned assertion: omit
`callingTestIds`, and native ownership supplies its enclosing test. If supplied,
an unrelated valid test ID is rejected before journal insertion. Keep explicit
caller attribution only for a genuinely shared assertion with source-backed or
confirmed indirect caller evidence.

To reuse an accepted row, supply `reuseFrom`, explicit
`equivalenceConfirmed: true`, and one `labels` replacement object per source
label. Each replacement repeats the source label's classification and supplies
new `citationHandles`; omit inherited semantic text. Include
`callingTestIds` only for a genuinely shared assertion; omit it for a directly
owned assertion. Do not reuse implicitly or infer equivalence. An empty citation
replacement is rejected rather than falling back to the prior assertion's
evidence. If the reused assertion requires an unlinked reason, provide it
explicitly.

Submit the rows and export the next assertion batch through one `submit` command using [commands.md](commands.md#submit-a-compact-row-batch). `next-batch` starts Stage 3 by exporting the first assertion batch after candidate review (and any `reinitialize`); after that, `submit` is the normal transition after every classified batch. Use `advance`, `record-batch`, or a repeated `next-batch` for an already-exported batch only while recovering or inspecting an intermediate state.

After every successful `submit` with `continue`, read the returned
`nextBatch.displayPath` immediately and start the next batch under
[the continuation gate](#continuation-gate).

## Follow the current directive

Use the latest successful transition's `nextAction` across initialization,
candidate review, reinitialization, batch classification, and reporting,
applying [the continuation gate](#continuation-gate) before ending any turn.
After `submit`, use the `record` counts to report progress (`Classified C of T
assertions; R remain. The batch completed N sites.`).

- `review-candidates`: immediately run `review-candidates` for the next bounded page (`--offset 0` after `initialize`, or `--offset <nextOffset>` after a prior candidate page) until `remaining` is `0`. Review each page and collect confirmed `fixtureSetup`, `faultInjection`, or `cleanup` exclusions.
- `next-batch`: after finishing candidate review and discovery reconciliation, if confirmed exclusions require `reinitialize`, run `reinitialize` and follow its returned `nextAction`; otherwise immediately run `next-batch` to export the assertion batch and begin Stage 3 classification.
- `continue`: immediately read the returned display and classify its assertions in this invocation. For `submit` or `advance`, use `nextBatch.displayPath` and retain `nextBatch.batchPath`; do not request the batch again. For standalone `next-batch`, including initial or resumed export, use the top-level `displayPath` and retain the top-level `batchPath`. The recovery-only `record-batch` does not export a batch, so call `next-batch` after its `continue`.
- `report`: run stage 4 immediately, regardless of which supported path reached reporting. When a pre-batch transition (`initialize`, `review-candidates`, or pre-batch `reinitialize`) returns `report` because zero assertions are in scope, complete Stage 2 discovery reconciliation (or record the unavailable-runner discovery limitation) first before running `report`.
- `reviewCounterexamples`: inspect every `counterexampleReviewSample` assertion, use whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file) to write the semantic review record, and rerun `report` with `--semantic-review-path`.
- `reinitialize`: initialize a fresh state directory at the same immutable snapshot when stage 4 or candidate exclusions require a corrected audit.
- `complete`: only a successful `report` with `nextAction: "complete"` and `finalResponseAllowed: true` authorizes a completed response.

## Recover from failure

Correct diagnosed row defects before retrying. Stop on stale state or a conflicting accepted classification; report the diagnostic without overwriting state. If export failed after the journal write succeeded, replay the identical compact submission with the original machine batch; record insertion is idempotent. Do not overwrite either input.

Only an unrecoverable blocker defined in
[the continuation gate](#continuation-gate) authorizes stopping without claiming
completion. Preserve the failed operation, exact diagnostic, and durable state,
and report the audit as incomplete. Begin resumption by reading the last
successful directive and corresponding batch.

# Stage 4: validate and emit reports

Run `ss-ai test-audit report` using [commands.md](commands.md#emit-final-reports). The command requires exactly one accepted classification row for every assertion and one inventory row for every test. Structural coverage can finish before semantic review: a receipt with
`nextAction: "reviewCounterexamples"` is not complete and does not permit a
final response.

Review `consistencyDiagnostics` before delivery. Investigate broad citation reuse,
one rationale used for different predicates, and analogous predicates with
different classifications. Handle `high` priority items before report delivery;
use `medium` and `low` items as targeted calibration prompts, not automatic
relabels. A repeated short rationale must still contain a discriminating
operation, condition, missing premise, or permitted alternative. Record any
corrected judgment by initializing a new state directory at the same source
snapshot, rerunning evidence selection, and replaying the revised judgments
with fresh handles. Never submit a changed row to an existing completed
classification journal; do not silently edit completed reports.
For a `counterexampleReviewSample`, use whichever native file-writing tool is
available (`create` or `apply_patch`, using `*** Add File` for a new file) to write one
[semantic review](schemas/semantic-review.schema.json) entry per listed
assertion and rerun `report` with `--semantic-review-path`. Each entry must name
a concrete contract-conforming alternative, copy `auditId`, snapshot,
and the report receipt's `judgmentJournalSha256` into the matching semantic
review fields, and retain the judgment only when the alternative supports each
label's contract relationship (for example, an alternative that conforms to the
applicable contract while failing a private-detail assertion supports `Incidental`,
whereas one that still passes a documented predicate tests whether the
observation is too weak). Native code retains the accepted review under
the state directory and binds later reports and comparisons to the same
accepted classification journal. If the alternative
invalidates the judgment, initialize a fresh audit and reselect evidence; never
edit the completed journal. `pathPredictedJudgment` and `templatedJudgment`
always require that fresh semantic pass and cannot be waived by a review file.
Review `manualClarificationReview` entries independently of label agreement.
Resolve or retain actionable documentation requests; do not relabel a site
merely to close that queue. Treat `missingClarificationRequests` as a `high`
priority defect: it fires when the audit contains `Implicit` assertions or
non-empty `contractProfile.unresolved` items yet records zero open clarification
requests (`Documentation clarification:` or `Undecidable with available
evidence:`).

When comparing completed runs, review the prioritized queue in order: contract
profile mismatch, denominator and correction membership, authority-policy
transitions, observed-fact, decisive-clause, and observation-strength differences, candidate
roles, caller-set drift, and test-gap drift. Agreement is not a winner signal.
Inspect sampled agreeing sites as well as disagreements.
Group private-layer differences by the public operation they claim to observe,
not by a repeated boilerplate rationale. Compare the effective authority rule
and the cited export/document passage; a different profile hash alone is not a
policy diagnosis. Resolve the receiver type and fixture preconditions before
deciding whether a promise applies.

Deliver these generated paths:

- `summary.md`: per-module totals and percentages, tests with incidental-only checks, tests with no counted assertion, and scan diagnostics.
- `summary.json`: machine-readable audit summary defined by [summary.schema.json](schemas/summary.schema.json).
- `details.md`: human-readable assertion trace, test inventory, and diagnostics.
- `details.json`: machine-readable assertion trace, test inventory, and diagnostics.
- `index.html`: self-contained scoped source and evidence viewer. Open it as a
  local `file://` document without a server. The source tree, assertion
  filters, immutable code view, recorded reasoning, caller links, and exact
  cited passages require no live checkout or network access. Files without
  tests or assertions remain hidden until `Show all files`; checked labels use
  OR matching. The pane boundaries support pointer and keyboard resizing.
  Clicking a file selects its first rendered marker, while clicking a pane
  boundary without dragging leaves its width unchanged. Recorded clarification
  requests have a prominent open/answered list. Draft responses remain local
  to the browser; compact export includes only answered requests and records
  each original question with its file/line references and response. The export
  never changes native classifications or audit state. The left pane uses
  `Explore` and `Clarify` tabs so there is only one editable clarification
  surface. Site editors mount when opened to keep the list responsive. Export
  shows `Download started`, reports when no answered request exists, and clears
  prior status after draft changes. Repeated maintainer-actionable questions
  appear as one group response while site overrides remain separate.
  Environmental uncertainty remains separate from actionable groups.

Keep the rate labels exact:

- `No explicitly documented promise = no Documented label`;
- `No applicable contract check = only Incidental or IntentionalIncidental labels`.

Always show numerators and denominators. Label totals overlap and may sum to
more than the assertion count. `No explicitly documented promise` counts sites
with no `Documented` label. `No applicable contract check` counts sites whose labels
are only `Incidental` or `IntentionalIncidental`. Never call either rate a
test-quality score.
Quote no-check test identities from the generated receipt or details rather than
reconstructing them from memory. A report receipt includes a bounded list of
test ID, name, kind, path, and line plus a truncation flag; use `details.json`
when that list is truncated.

# Stage 5: summarize the execution

Use the successful report receipt for completion and artifact paths; do not infer report paths under the state root.

Emit the final conversational summary in this fixed order: audit identity, repository/scope/revision, coverage totals, classification totals, rates, inventory gaps, diagnostics, and artifact paths. The Markdown summary and JSON summary use the same field set; `details.md` and `details.json` use `assertionTrace`, `testInventory`, and `diagnostics`. Include `viewerPath` as the browser entry point.

The report result also returns `noCountedAssertionCount` for tests plus
`unlinkedAssertionCount` and
`fallibleValueCheckCount` for assertion sites, `clarificationRequestCount`,
`clarificationGroupCount`, and `undecidableReviewCount` for clarification
review, and `conditionalAssertionCount` and `diagnosticCount` for diagnostics.
Read `noApplicableContractCheckCount` and `noApplicableContractCheckRate` from
each `modules` entry in the generated JSON at `summaryJsonPath`; these are
per-module assertion metrics with module-specific denominators, not receipt-wide
counters. Keep `incidentalOnlyCount` distinct: it counts incidental-only tests.
Report the direct receipt counters and module metrics without opening the
complete trace unless detailed validation requires it. A nonzero fallible count
means inventoried expect-style candidates required case-by-case judgment.

The summary must state the audited repository and scopes, snapshot revision,
checkout-independent content and index digests, tool and rubric versions, test
and assertion totals, classification totals, module rates, inventory corrections,
consistency diagnostics, output paths, discovery cross-check, language coverage,
and every material scan diagnostic or unresolved unsupported form.

Execute native commands through their direct process boundary and inspect `$LASTEXITCODE`; a wrapper completing successfully is not evidence that the native command succeeded. In the rare case PowerShell is used for recovery, normalize projected arrays with `@(...)` and use literal string checks such as `.Contains()` rather than `-like` when Rust backticks are present.

When comparing repeated audits, run `compare` on complete states and report the
content, index, tool, and rubric identities with the transition matrix. Do not
select a winner from net percentages; inspect changed caller edges, unmatched
sites, evidence sufficiency, test-gap membership, and `testPerspectiveDifferences`.
For each flagged caller–subject record, inspect both runs and verify that the
tested operation or authority scope justifies the subject or
internal/external difference before interpreting label or rate changes. Follow
[the evaluation procedure](docs/evaluation.md) when changing scanner behavior,
schemas, or the rubric.

Do not omit smoke tests, unlinked shared assertions, parse fallbacks, or unsupported forms to make coverage appear complete.

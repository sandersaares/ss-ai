# Native command recipes

Run these installed commands directly. Resolve `ss-ai` from `PATH` first; if it
is not on `PATH` (for example, in a non-login or non-interactive shell), check
`$CARGO_INSTALL_ROOT/bin/ss-ai`, `$CARGO_HOME/bin/ss-ai`, and
`~/.cargo/bin/ss-ai` (with `.exe` on Windows) in order and invoke that absolute
path directly. Every state write uses the same `--state-directory`. For continuation and completion, [follow the current directive](SKILL.md#follow-the-current-directive).

Run the PowerShell examples under PowerShell 7.6 with strict mode, native
command failure handling, and `$ErrorActionPreference = 'Stop'` enabled once
for the invocation; repeated shell headers are omitted below. Use `view`
(`view_range` for large or spilled files) and `grep` to inspect text. Use
whichever native file-writing tool is available (`create` or `apply_patch`,
using `*** Add File` for a new file) to write JSON batch, submission, review,
correction, and profile payloads; pass their paths to `ss-ai`. Never generate these payloads with
`Set-Content`, `Out-File`, or `ConvertTo-Json` pipelines. Path placeholders use
literal single-quoted PowerShell values.

## Validate an audit assignment

Validate a coordinator-produced worker assignment before dispatch, and
independently validate the same immutable file before consuming it:

```powershell
$assignmentPath = '{{AUDIT_ASSIGNMENT_PATH}}'
$schemaPath = Join-Path '{{SKILL_ROOT}}' 'schemas\audit-assignment.schema.json'
$assignmentBytes = [IO.File]::ReadAllBytes($assignmentPath)
$assignmentJson = [Text.Encoding]::UTF8.GetString($assignmentBytes)
$valid = Test-Json `
  -Json $assignmentJson `
  -SchemaFile $schemaPath
if (-not $valid) {
    throw "Audit assignment failed schema validation: $assignmentPath"
}
$assignmentSha256 = [Convert]::ToHexString(
  [Security.Cryptography.SHA256]::HashData($assignmentBytes)
).ToLowerInvariant()
```

The coordinator stops without dispatching unless schema validation returns
`true`. It retains the exact `$assignmentSha256` and supplies it with the
assignment path and the expected `auditId`, `batchFingerprint`, and
`workerAuthority` in the minimal bootstrap prompt.

Before consuming any path or artifact named by the assignment, the worker
repeats the validation above for the same bootstrap path and then compares the
trusted bootstrap values:

```powershell
$assignment = $assignmentJson | ConvertFrom-Json

if (-not [StringComparer]::Ordinal.Equals(
    $assignmentSha256, '{{ASSIGNMENT_SHA256}}'
  )) {
    throw "Audit assignment digest does not match its bootstrap identity."
}
if ($assignment.auditId -cne '{{AUDIT_ID}}') {
    throw 'Audit assignment auditId does not match the bootstrap identity.'
}
if ($assignment.batchFingerprint -cne '{{BATCH_FINGERPRINT}}') {
    throw 'Audit assignment batchFingerprint does not match the bootstrap identity.'
}
if ($assignment.authority -cne '{{WORKER_AUTHORITY}}') {
    throw 'Audit assignment authority does not match the bootstrap authority.'
}
```

| Placeholder | Description |
|-------------|-------------|
| `AUDIT_ASSIGNMENT_PATH` | Absolute path of the strict v1 audit assignment under the active audit state. |
| `SKILL_ROOT` | Authoritative absolute installed `ss-test-audit` skill root supplied by the coordinator. |
| `ASSIGNMENT_SHA256` | Lowercase SHA-256 digest computed by the coordinator and supplied in the trusted worker bootstrap. |
| `AUDIT_ID` | Bounded audit identity supplied in the trusted worker bootstrap. |
| `BATCH_FINGERPRINT` | Bounded immutable-batch identity supplied in the trusted worker bootstrap. |
| `WORKER_AUTHORITY` | Expected bounded `evidenceOnly` or `semanticClassification` authority supplied in the trusted worker bootstrap. |

The worker rejects on schema failure, digest mismatch, or any identity or
authority mismatch. Do not reinterpret a valid but different assignment as the
requested work.

## Validate a revalidation selection

Validate a file-backed finding-keyed subset before delegating work:

```powershell
ss-ai workflow validate-workflow-input --kind revalidation-selection --path "{{REVALIDATION_SELECTION_PATH}}"
```

| Placeholder | Description |
|-------------|-------------|
| `REVALIDATION_SELECTION_PATH` | Absolute path of the immutable v1 revalidation selection containing `findingsPath`, `findingsSha256`, `contextPath`, `selectionId`, and distinct `findingIds`. |

Read the receipt's `valid`, `selectionId`, and `findingCount`. Stop and preserve
the audit state on any nonzero exit or validation error; do not fall back to an
inline list.

## Resolve a pull request

Resolve a GitHub or Azure DevOps pull-request URL once, then retain the returned
provider-neutral comparison for the rest of the audit:
```powershell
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
| `REPOSITORY_PATH` | Absolute local repository path whose Git remotes must identify the pull-request repository. |
Pass the returned `baseCommit` and `headCommit` to
`initialize --comparison merge-base`; never use Azure DevOps
`lastMergeCommit`. Retain the JSON for resumptions. If an object is absent,
fetch it from verified `remoteName` without changing refs or checkout. On
resolution failure, preserve the diagnostic and stop initialization.

## Initialize

Audits of Git working trees require a local `git` executable resolvable in the
environment that runs `ss-ai`. If Git is missing for that case, report the
dependency instead of installing it or treating the checkout as unversioned.
Non-Git directories do not require Git.

```powershell
ss-ai test-audit initialize `
  --repository-path '{{REPOSITORY_PATH}}' `
  --scope-path '{{SCOPE_PATH}}' `
  --base-ref '{{BASE_REF}}' `
  --head-ref '{{HEAD_REF}}' `
  --comparison '{{COMPARISON_MODE}}' `
  --correction-path '{{INVENTORY_CORRECTION_PATH}}' `
  --contract-profile-path '{{CONTRACT_PROFILE_PATH}}' `
  --state-directory '{{STATE_DIRECTORY}}'
```

| Placeholder | Description |
| --- | --- |
| `REPOSITORY_PATH` | Absolute path to the repository root or a path inside a Git working tree. |
| `SCOPE_PATH` | Existing repository-relative or absolute file or directory for test and assertion inventory. Repeat `--scope-path` for multiple scopes; omit it for the repository-wide inventory. The evidence index covers the ordinary repository walk and any explicitly selected source outside it. |
| `BASE_REF` | Optional local branch, tag, remote-tracking branch, or commit used as the comparison base. It requires `HEAD_REF`. Omit it only when branch base inference is reliable; ambiguous inference is an explicit error. |
| `HEAD_REF` | Local branch or other Git ref to audit. It need not be checked out and conflicts with exact commit mode. |
| `COMPARISON_MODE` | `merge-base` uses the selected refs' merge base and is the ref-mode default. `exact` compares supplied endpoints directly and is the full-OID default. Provider source/target OIDs must use `merge-base`. |
| `EXACT_BASE_COMMIT` | Optional full exact base commit for a previously resolved immutable comparison. It must accompany `EXACT_HEAD_COMMIT` and conflicts with ref mode. |
| `EXACT_HEAD_COMMIT` | Optional full exact head commit. It must accompany `EXACT_BASE_COMMIT` and conflicts with ref mode. |
| `INVENTORY_CORRECTION_PATH` | Optional strict [inventory-corrections.schema.json](schemas/inventory-corrections.schema.json) file for exact ambiguous fixture-site exclusions. Omit when no reviewed corrections are needed. |
| `CONTRACT_PROFILE_PATH` | Required strict [contract-profile.schema.json](schemas/contract-profile.schema.json) file defining the audited audience, supported entry points, internal surfaces, governed `subjectScopes`, interface-specific authority purpose and documentation scope, optional snapshot-bound CLI help provenance, and unresolved policy. |
| `STATE_DIRECTORY` | New, empty directory outside the repository, even when `--scope-path` limits inventory. |

On success, retain the returned paths, digests, `auditId`, source revision,
`sourceRoles`, test/assertion/candidate/file/diagnostic/correction counts.
Follow the receipt's `nextAction` (`"review-candidates"`, `"next-batch"`, or
`"report"`) and `directive` immediately; `finalResponseAllowed` is false. On
failure, report the native diagnostic without inventing another state schema.

For an ordinary path or repository audit, omit all Git comparison inputs. For
the primary Git diff workflow, pass a local `HEAD_REF`, an explicit `BASE_REF`
when known, and the selected `COMPARISON_MODE`. The tool resolves commits without
checking out the head and without contacting a network. If native base
inference reports `ambiguousInput`, stop and request the intended base.

For a provider shortcut, use [Resolve a pull request](#resolve-a-pull-request)
once, retain its comparison, then replace the ref pair with:

```powershell
ss-ai test-audit initialize `
  --repository-path '{{REPOSITORY_PATH}}' `
  --base-commit '{{EXACT_BASE_COMMIT}}' `
  --head-commit '{{EXACT_HEAD_COMMIT}}' `
  --comparison 'merge-base' `
  --contract-profile-path '{{CONTRACT_PROFILE_PATH}}' `
  --state-directory '{{STATE_DIRECTORY}}'
```

Use the provider target/source pair only with `merge-base`. Retain `selection`,
including exact edited lines, live tests, and deleted-test provenance; every
later operation reuses that inventory without widening an empty result.

Bind each correction to one revision, path, line range, scanner expression,
candidate role, excluded disposition, and nonblank reason. Native output retains
its site, digest, stable ID, reason, and `inventoryCorrection` diagnostic.
Preserve incompatible or incorrect state and initialize a fresh directory;
follow [SKILL.md](SKILL.md#stage-1-initialize-an-immutable-audit). Corrections
never add missing tests.

Index each source file through 4 MiB. Larger files produce `oversizedFile` and
remain outside the inventory and evidence index.

Write schema version 3 profiles according to
[Contract profile and authority rules](evidence-and-classification.md#contract-profile-and-authority-rules).
Initialization rejects profile fields outside that contract:

```json
{
  "schemaVersion": 3,
  "name": "product-cli",
  "interface": "product-cli",
  "audience": "CLI users and script callers",
  "entryPoints": ["packages/cli/src/main.rs"],
  "internalSurfaces": ["packages/cli/src/internal/"],
  "subjectScopes": [
    {
      "id": "cli-project",
      "pathPrefix": "packages/cli/"
    }
  ],
  "authorities": [
    {
      "id": "public-design",
      "pathPrefix": "packages/cli/docs/design.md",
      "interface": "product-cli",
      "purpose": "behavioralDesign",
      "sourceRoles": ["markdownDocumentation"],
      "documentationScope": "external",
      "subjectScopeIds": ["cli-project"],
      "admissible": true,
      "authority": "Public CLI behavioral contract.",
      "scope": "CLI commands and exit codes"
    },
    {
      "id": "implementation-notes",
      "pathPrefix": "packages/cli/docs/implementation.md",
      "interface": "product-cli",
      "purpose": "implementation",
      "sourceRoles": ["markdownDocumentation"],
      "documentationScope": "internal",
      "subjectScopeIds": ["cli-project"],
      "admissible": true,
      "authority": "Internal mechanics governing tests inside this project.",
      "scope": "Internal state layout"
    },
    {
      "id": "wire-format",
      "pathPrefix": "packages/cli/schema/config.schema.json",
      "interface": "product-cli",
      "purpose": "schema",
      "sourceRoles": ["sourceLine"],
      "documentationScope": "external",
      "subjectScopeIds": ["cli-project"],
      "admissible": true,
      "authority": "Externally consumed configuration schema.",
      "scope": "Configuration file format"
    }
  ],
  "unresolved": []
}
```

Declare tested subjects in `testPerspectives`; do not treat a path hint as a
subject declaration. Apply the profile consistently with
[Perspectives and shared assertions](evidence-and-classification.md#perspectives-and-shared-assertions).

## Search evidence

```powershell
ss-ai test-audit search `
  --state-directory '{{STATE_DIRECTORY}}' `
  --query '{{QUERY_ONE}}' `
  --query '{{QUERY_TWO}}' `
  --kind "{{EVIDENCE_KIND}}"
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `QUERY_ONE`, `QUERY_TWO` | Independent queries split on whitespace. Each term may occur anywhere in the result's path or excerpt; matching folds ASCII case only. Double any apostrophe in the substituted text. Repeat `--query` up to 10 times; a single query is valid. |
| `EVIDENCE_KIND` | Optional `documentation`, `publicDeclaration`, `traitImplementation`, `test`, or `source`; omit `--kind` to search all indexed lines. |
| `LIMIT` | Optional result bound from 1 through 200. Omit it to use the default of 20. |

Search enforces a 16 KiB UTF-8 byte budget in addition to the result limit.
Use each `results` entry's `matches` as citation candidates. Submit the returned `evidenceHandle` rather than reconstructing a citation from `path`, `line`, `endLine`, `owner`, `sourceRole`, and `excerpt`. The native command preserves a bounded contiguous paragraph, list item, or source line rather than only the matching line. Refine truncated results. Find a matching citation for each `Documented` label. A diagnostic search can
end without a match after reasonable targeted queries and after ruling out
truncation; this can support an `Implicit`, `Incidental`, or
`IntentionalIncidental` explanation. One empty query does not prove that no
applicable promise exists.

## Inspect assertion context

```powershell
ss-ai test-audit context `
  --state-directory '{{STATE_DIRECTORY}}' `
  --assertion-id "{{ASSERTION_ID}}"
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `ASSERTION_ID` | One assertion identifier from the current batch. |

The command returns the assertion card, complete bounded enclosing test or
helper source, native caller spans, unresolved caller candidates, and nested
assertion identifiers. It rechecks source freshness. Oversized output has
`delivery: "file"`; read its returned path with `view`, using `view_range` when
needed. Use targeted `search`
recipes for definitions and perspective-scoped applicable promises after this local owner context.

## Inspect full evidence text

```powershell
ss-ai test-audit evidence `
  --state-directory '{{STATE_DIRECTORY}}' `
  --evidence-handle "{{EVIDENCE_HANDLE}}"
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `EVIDENCE_HANDLE` | One exact `evidenceHandle` from the active audit's search result. |

The command returns the complete immutable text for one handle plus its bounded
preview and `previewTruncated` flag. Oversized output has `delivery: "file"`;
read its returned path with `view` and `view_range`. Inspect this full range
before citing a truncated result; refining a search cannot recover text outside
its preview.

## Review inventory candidates and corrections

Before semantic batching, export ambiguity candidates in bounded pages (default
count 25) and review each page:

```powershell
ss-ai test-audit review-candidates `
  --state-directory '{{STATE_DIRECTORY}}' `
  --output-path '{{CANDIDATE_REVIEW_PATH}}' `
  --offset {{OFFSET}} `
  --count 25
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `CANDIDATE_REVIEW_PATH` | New JSON path for this bounded candidate review page (use a fresh path per page). |
| `OFFSET` | Zero-based starting candidate index (`0` for the first page, then each returned `nextOffset`). |

Each page follows
[candidate-review.schema.json](schemas/candidate-review.schema.json) and returns
`candidateCount`, `offset`, `pageCount`, `remaining`, `nextOffset`,
`nextAction`, `finalResponseAllowed: false`, and `directive`. While
`remaining` is greater than `0`, `nextAction` is `"review-candidates"` and the
next page starts at `--offset <nextOffset>`. On the final page (`remaining` is
`0`), `nextAction` becomes `"next-batch"` (or `"report"` when no assertions are
in scope). For confirmed exclusions, copy the candidate fields into
[inventory-corrections.schema.json](schemas/inventory-corrections.schema.json)
and run `reinitialize`; otherwise proceed to the first assertion batch. Do not
treat the suggestion as a decision; genuine observations remain in the
denominator.

Create the corrected immutable state and replay source-identical accepted work:

```powershell
ss-ai test-audit reinitialize `
  --source-state-directory '{{SOURCE_STATE_DIRECTORY}}' `
  --correction-path '{{INVENTORY_CORRECTION_PATH}}' `
  --state-directory '{{CORRECTED_STATE_DIRECTORY}}'
```

| Placeholder | Description |
| --- | --- |
| `SOURCE_STATE_DIRECTORY` | Current audit state, including any accepted classifications. |
| `INVENTORY_CORRECTION_PATH` | Reviewed exclusion record produced from candidate review. |
| `CORRECTED_STATE_DIRECTORY` | New, empty state directory outside the repository. |

The command reuses the source audit's repository, scopes, and persisted contract
profile. It replays only classifications and caller IDs that match unchanged
source keys and source-identical test identities. The replay receipt reports
excluded accepted rows, replay count, remaining count, and the next action.
Review that receipt before batching; source-mismatched work requires explicit
reclassification rather than copied rows. Pinned audits also reuse the stored
base/head pair and immutable selection provenance; they never re-resolve the PR.

### Expand a derive macro for structural evidence

For a derive macro whose visibility or field assignment cannot be established
from checked-in source, a bounded expansion can supply structural evidence:

```powershell
cargo +"{{NIGHTLY_TOOLCHAIN}}" rustc `
  --offline --locked `
  --manifest-path '{{AUDITED_MANIFEST}}' `
  --lib -- `
  -Zunpretty=expanded
```

| Placeholder | Description |
| --- | --- |
| `NIGHTLY_TOOLCHAIN` | Explicit pinned nightly toolchain already installed for the audited checkout. Do not install it as part of the audit. |
| `AUDITED_MANIFEST` | Exact package manifest under the immutable audited revision. |

Run this only when structural macro output is material to a judgment, and only
for a trusted workspace and explicitly pinned offline toolchain/configuration.
Preserve the exact command, toolchain, revision, target configuration, and the
bounded generated snippet as a separate evidence artifact. Do not cite the
expansion as an applicable contract, inventory generated assertions, or re-scan
expanded source. Use it only to establish checked syntax such as generated
visibility or assignments that are otherwise unknown.

## Export the next assertion batch

```powershell
ss-ai test-audit next-batch `
  --state-directory '{{STATE_DIRECTORY}}' `
  --output-path '{{BATCH_PATH}}' `
  --count 25
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `BATCH_PATH` | Preferred output name for the machine batch. |
| `25` | Bounded batch size. Use 25 so cumulative conversation progress remains predictable. |

Batch exports preserve existing files; `--output-path` supplies a preferred name outside the report publication area. Read the returned `displayPath` with `view`, using `view_range` for large displays. Retain the JSON record at the returned `batchPath` unchanged for `submit --batch-path`.

## Record classification results

```powershell
ss-ai test-audit record-batch `
  --state-directory '{{STATE_DIRECTORY}}' `
  --batch-path '{{CLASSIFICATION_BATCH_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `CLASSIFICATION_BATCH_PATH` | Strict agent-authored record, written with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file), following `schemas/classification-batch.schema.json`. |

The canonical classification input must fit in 1 MiB, including JSON whitespace.
The command checks that the audit ID (`auditId`) identifies the active audit and that the snapshot digest (`snapshotSha256`) identifies its source snapshot. It also checks source freshness, unique assertion IDs, outcome explanation, category-specific evidence, exact citation lines, known calling tests, and shared-site linkage. Identical replays report `unchanged`; different repeats fail. This record-only command returns no batch; if its directive is `continue`, use `next-batch` to export one.

Use this command when recovering an already-recorded result or inspecting one explicit transition. For ordinary progress, prefer the compact `submit` command below; use `advance` only when a canonical low-level classification record already exists.

## Record and export the next batch

```powershell
ss-ai test-audit advance `
  --state-directory '{{STATE_DIRECTORY}}' `
  --batch-path '{{CLASSIFICATION_BATCH_PATH}}' `
  --output-path '{{NEXT_BATCH_PATH}}' `
  --count 25
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `CLASSIFICATION_BATCH_PATH` | Strict agent-authored record following `schemas/classification-batch.schema.json`. |
| `NEXT_BATCH_PATH` | Preferred output name for the next machine batch. |
| `25` | Maximum next-batch size. |

The command commits the classification journal before exporting the next batch from the same validated state load. `record` contains the durable counts. Use the returned `nextBatch.displayPath` for judgment and retain `nextBatch.batchPath` for the next submission. After a known post-record export failure, replay the identical classification input.

## Submit a compact row batch

Use whichever native file-writing tool is available (`create` or `apply_patch`,
using `*** Add File` for a new file) to write one file following
[compact-submission.schema.json](schemas/compact-submission.schema.json). Let
native code resolve all evidence handles and build the canonical journal
record.

This example assumes the test asserts
`Assert.Equal("north-star", Slug.Normalize("  North  Star  "));` and cites the
exact applicable promise quoted in `decisiveClause`.

Fresh rows:

```json
{
  "schemaVersion": 4,
  "batchFingerprint": "COPY THE CURRENT BATCH FINGERPRINT",
  "rows": [
    {
      "assertionId": "A000001",
      "actualOutcome": "Slug.Normalize(\"  North  Star  \") returns \"north-star\".",
      "judgmentBasis": "predicateEvidence",
      "testPerspectives": [
        {
          "testId": "T000001",
          "subjectScopeId": "slug-project",
          "perspective": "external"
        }
      ],
      "labels": [
        {
          "classification": "Documented",
          "evidenceStatus": "Confirmed",
          "observedFact": "Slug.Normalize(\"  North  Star  \") returned \"north-star\".",
          "rationale": "The observed value follows the promise to trim surrounding whitespace, lowercase ASCII letters, and replace each run of spaces with one hyphen.",
          "citationHandles": ["E0123456789ab-42"],
          "citationDecisiveClauses": [
            "Normalize(value) trims surrounding whitespace, lowercases ASCII letters, and replaces each run of spaces with a single hyphen."
          ],
          "decisiveClause": "Normalize(value) trims surrounding whitespace, lowercases ASCII letters, and replaces each run of spaces with a single hyphen.",
          "observationStrength": "exact",
          "claimScope": "runtimeBehavior"
        }
      ]
    }
  ]
}
```

Reuse rows must explicitly confirm equivalence and replace both evidence and caller attribution:

```json
{
  "schemaVersion": 4,
  "batchFingerprint": "COPY THE CURRENT BATCH FINGERPRINT",
  "rows": [
    {
      "assertionId": "A000002",
      "judgmentBasis": "predicateEvidence",
      "reuseFrom": "A000001",
      "equivalenceConfirmed": true,
      "testPerspectives": [
        {
          "testId": "T000002",
          "subjectScopeId": "slug-project",
          "perspective": "external"
        }
      ],
      "labels": [
        {
          "classification": "Documented",
          "observedFact": "Slug.Normalize(\"  North  Star  \") returned \"north-star\".",
          "citationHandles": ["E0123456789ab-84"],
          "citationDecisiveClauses": [
            "Normalize(value) trims surrounding whitespace, lowercases ASCII letters, and replaces each run of spaces with a single hyphen."
          ]
        }
      ]
    }
  ]
}
```

```powershell
ss-ai test-audit submit `
  --state-directory '{{STATE_DIRECTORY}}' `
  --batch-path '{{BATCH_PATH}}' `
  --submission-path '{{SUBMISSION_PATH}}' `
  --output-path '{{NEXT_BATCH_PATH}}' `
  --count 25
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `BATCH_PATH` | Current exported batch from `next-batch` or the prior `nextBatch.batchPath`. |
| `SUBMISSION_PATH` | Compact agent-authored row file, written with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file), following `schemas/compact-submission.schema.json`. |
| `NEXT_BATCH_PATH` | Preferred output name for the next machine batch. |
| `25` | Maximum next-batch size. |

The command binds `batchFingerprint`, resolves evidence, and commits rows before
exporting the next batch. For `continue`, immediately read
`nextBatch.displayPath`, retain `nextBatch.batchPath`, and continue judgment.
Preserve the inputs and use [Recover from failure](SKILL.md#recover-from-failure)
on failure. Follow
[Compact submission and reuse rules](evidence-and-classification.md#compact-submission-and-reuse-rules)
for source labels, citations, callers, clarification groups, counterexamples,
and candidate roles.

For reuse, when the source label has positional `citationDecisiveClauses` and
every replacement citation shares its common `decisiveClause`, pass
`citationDecisiveClauses: []`. Omitting the field fails validation because the
replacement citations differ from the source evidence handles.

## Compare completed audits

```powershell
ss-ai test-audit compare `
  --left-state-directory '{{LEFT_STATE_DIRECTORY}}' `
  --right-state-directory '{{RIGHT_STATE_DIRECTORY}}'
```

| Placeholder | Description |
| --- | --- |
| `LEFT_STATE_DIRECTORY` | First completed audit state used as one comparison side. |
| `RIGHT_STATE_DIRECTORY` | Second completed audit state used as the other comparison side. |

The command requires complete classification on both sides. It reports
checkout-independent content comparability, contract-profile identity,
per-policy transition groups, source-authority admissibility differences,
denominator and correction drift, decisive-clause
and observation-strength differences, effective caller-set differences,
test-gap membership, and a prioritized review queue. It never designates either
run as the ground truth.
The result follows schema version 7 in
[comparison.schema.json](schemas/comparison.schema.json).
Inspect the caller–subject records named by `testPerspectiveDifferences` on
both sides and verify that the tested operation or authority scope justifies
each subject or internal/external difference before interpreting label or rate
changes.

## Emit final reports

```powershell
ss-ai test-audit report `
  --state-directory '{{STATE_DIRECTORY}}' `
  --semantic-review-path '{{SEMANTIC_REVIEW_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `SEMANTIC_REVIEW_PATH` | Optional strict [semantic-review.schema.json](schemas/semantic-review.schema.json), written with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file), covering every assertion in the native `counterexampleReviewSample`. Copy the initial receipt's audit identity, snapshot digest, and `judgmentJournalSha256`. Omit on the initial structural report. |

The successful report receipt provides `summaryJsonPath`, `summaryPath`,
`detailsJsonPath`, `detailsPath`, and `viewerPath`; do not assume a state-root
report location. `viewerPath` identifies the self-contained `index.html` that
opens from `file://`.
It also provides a bounded `noCountedAssertionTests` identity list and
`noCountedAssertionTestsTruncated`. Quote those identities in the final summary;
read `details.json` when the flag is true.
`details.json` is the canonical machine-readable row detail, while `summary.json`
is the aggregate report.

The first receipt can be structurally complete while returning
`nextAction: "reviewCounterexamples"` and `finalResponseAllowed: false`.
Read `counterexampleReviewSample` from `details.json`, inspect each predicate
against a concrete contract-conforming alternative, and use whichever native
file-writing tool is available (`create` or `apply_patch`, using `*** Add File`
for a new file) to write one review row per assertion. Rerun this report command with
`--semantic-review-path`.
The accepted review is retained with the state and embedded in later reports;
plain report calls and comparisons reject a changed or missing review.
Do not use a review file for `pathPredictedJudgment` or `templatedJudgment`;
run fresh `initialize` in a new empty state directory so semantic evidence is
selected again.

The paired JSON artifacts conform to [summary.schema.json](schemas/summary.schema.json)
and [details.schema.json](schemas/details.schema.json). Their schema version is
part of each file and changes only with the native utility's record contract.
The report retains correction provenance, caller evidence, range citations,
reproducibility identities, and nonmutating consistency diagnostics.

The command checks exact coverage and does not publish a success report for an
incomplete classification journal. On a nonzero result, preserve the exact
command and diagnostic and follow
[Recover from failure](SKILL.md#recover-from-failure). A concrete failure that
requires user correction leaves the audit incomplete; do not infer completion
from a prior `report` directive.

## Refresh an existing viewer

Use this read-only recipe when the existing `index.html` embeds a compatible
schema-10 audit report and only the viewer presentation needs the current UI:

```powershell
ss-ai test-audit render-viewer `
  --viewer-path '{{VIEWER_PATH}}' `
  --output-path '{{OUTPUT_HTML_PATH}}' `
  --grouping-path '{{GROUPING_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `VIEWER_PATH` | Existing compatible self-contained `index.html`; its embedded audit records remain unchanged. |
| `OUTPUT_HTML_PATH` | New HTML destination; the command rejects aliasing the input path. |
| `GROUPING_PATH` | Optional `clarification-group-overlay.schema.json` input bound to the exact audit and snapshot. Use it only for compatible reports that still contain eligible ungrouped `Documentation clarification:` rows. |

The command replaces only the viewer presentation with the running utility's
template. It validates the embedded viewer, summary, and details schemas and
does not read a live checkout, migrate audit state, synthesize evidence, or
change the report's audit identity. The optional overlay changes presentation
only. Eligible members are ungrouped `Documentation clarification:` rows, and
native code rejects unknown assertion members, mixed audit identities,
duplicated membership, and rows that do not contain actionable clarification
requests.

## Cross-check Rust discovery

Run this discovery-only recipe in Stage 2 for a Rust manifest from the audited
checkout or a matching isolated copy:

```powershell
cargo test --manifest-path '{{MANIFEST_PATH}}' -- --list
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `Cargo.toml` path in the runner's environment, under a checkout or isolated copy that matches the audited snapshot bytes. |

Capture the complete output before continuing. Compare ordinary `: test` entries
with the native test inventory by their source identity, retaining runner-only
and native-only discrepancies for Stage 2 reconciliation. Exclude Rustdoc
doctest entries from the ordinary assertion inventory. If Cargo, the matching
checkout, or the required platform toolchain is unavailable, record a discovery
limitation instead.

## Cross-check Pester 5 discovery

Use this discovery-only recipe in Stage 2 when the audited repository contains
PowerShell Pester 5 tests. It avoids executing test bodies while mapping each
discovered test back to its owning `It` declaration position:

```powershell
$pester = Get-Module -ListAvailable Pester |
    Where-Object { $_.Version.Major -eq 5 -and $_.Version -ge [version]'5.5.0' } |
    Sort-Object Version -Descending |
    Select-Object -First 1
if (-not $pester) {
    throw 'Pester 5.5.0 or later (major version 5) is required.'
}

Import-Module $pester.Path -Force
$discoveryRoot = [IO.Path]::GetFullPath('{{DISCOVERY_ROOT}}')
$config = New-PesterConfiguration
$config.Run.Path = @('{{TEST_PATH}}')
$config.Run.SkipRun = $true
$config.Run.PassThru = $true
$config.Output.Verbosity = 'None'

$result = Invoke-Pester -Configuration $config
if ($result.FailedContainersCount -ne 0) {
    throw "Pester discovery failed for $($result.FailedContainersCount) container(s)."
}

# Preserve exact path casing on case-sensitive filesystems.
$itDeclsByFile = [System.Collections.Generic.Dictionary[string, object[]]]::new(
    [System.StringComparer]::Ordinal
)
$records = foreach ($test in $result.Tests) {
    $file = $test.ScriptBlock.File
    $relativePath = [IO.Path]::GetRelativePath($discoveryRoot, $file).Replace('\', '/')
    if (-not $itDeclsByFile.ContainsKey($file)) {
        $tokens = $null
        $errors = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseFile(
            $file, [ref]$tokens, [ref]$errors
        )
        $itDeclsByFile[$file] = @(
            $ast.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.CommandAst] -and
                    $node.GetCommandName() -eq 'It'
            }, $true) | ForEach-Object {
                $body = $_.CommandElements |
                    Where-Object { $_ -is [System.Management.Automation.Language.ScriptBlockExpressionAst] } |
                    Select-Object -Last 1
                if ($body) {
                    [pscustomobject]@{
                        DeclarationLine = $_.Extent.StartLineNumber
                        DeclarationColumn = $_.Extent.StartColumnNumber
                        DeclarationOffset = $_.Extent.StartOffset
                        BodyStartLine = $body.Extent.StartLineNumber
                        BodyStartColumn = $body.Extent.StartColumnNumber
                        BodyStartOffset = $body.Extent.StartOffset
                    }
                }
            }
        )
    }

    $pos = $test.ScriptBlock.StartPosition
    $match = $itDeclsByFile[$file] |
        Where-Object {
            $_.BodyStartLine -eq $pos.StartLine -and
                $_.BodyStartColumn -eq $pos.StartColumn -and
                $_.BodyStartOffset -eq $pos.Start
        } |
        Select-Object -First 1

    [pscustomobject]@{
        Path = $relativePath
        DeclarationResolved = ($null -ne $match)
        DeclarationLine = if ($match) { $match.DeclarationLine } else { $null }
        DeclarationColumn = if ($match) { $match.DeclarationColumn } else { $null }
        DeclarationOffset = if ($match) { $match.DeclarationOffset } else { $null }
        BodyStartLine = $pos.StartLine
        BodyStartColumn = $pos.StartColumn
        BodyStartOffset = $pos.Start
        ExpandedName = $test.ExpandedName
    }
}

$resolvedRecords = @($records | Where-Object { $_.DeclarationResolved })
$unresolvedRecords = @($records | Where-Object { -not $_.DeclarationResolved })
$distinctDeclarations = @($resolvedRecords | Group-Object -CaseSensitive Path, DeclarationLine, DeclarationColumn, DeclarationOffset)
$distinctUnresolved = @($unresolvedRecords | Group-Object -CaseSensitive Path, BodyStartLine, BodyStartColumn, BodyStartOffset)

[pscustomobject]@{
    ExpandedInstanceCount = @($records).Count
    DistinctDeclarationCount = $distinctDeclarations.Count
    UnresolvedDeclarationCount = $distinctUnresolved.Count
    Declarations = @(
        $distinctDeclarations | ForEach-Object {
            $first = $_.Group[0]
            [pscustomobject]@{
                Path = $first.Path
                DeclarationLine = $first.DeclarationLine
                DeclarationColumn = $first.DeclarationColumn
                DeclarationOffset = $first.DeclarationOffset
                InstanceCount = $_.Count
                SampleName = $first.ExpandedName
            }
        }
    )
    UnresolvedDeclarations = @(
        $distinctUnresolved | ForEach-Object {
            $first = $_.Group[0]
            [pscustomobject]@{
                Path = $first.Path
                BodyStartLine = $first.BodyStartLine
                BodyStartColumn = $first.BodyStartColumn
                BodyStartOffset = $first.BodyStartOffset
                InstanceCount = $_.Count
                SampleName = $first.ExpandedName
            }
        }
    )
}
```

| Placeholder | Description |
| --- | --- |
| `DISCOVERY_ROOT` | Absolute root directory of the checkout or isolated copy that matches the audited snapshot bytes. |
| `TEST_PATH` | Absolute path under `DISCOVERY_ROOT` to the audited Pester test file or directory. |

Run Pester discovery only against a checkout or isolated copy whose file bytes
match the audited snapshot. For a pinned Git-diff audit, the native inventory
reads the selected head commit directly from Git without checking it out, so
the live worktree can hold a different revision or uncommitted edits. If a
matching checkout or isolated copy is unavailable, record a discovery
limitation instead of running Pester against a mismatched worktree.

Select Pester 5 (`5.5.0` or later, major version 5) explicitly so an older
major version cannot load and fail later at `New-PesterConfiguration`. Check
`$result.FailedContainersCount` rather than `$result.DiscoveryResult` (which
does not exist on Pester 5 run results).

Compare `Declarations` against the native test inventory by repository-relative
forward-slash `Path` (retaining exact casing) and declaration position:
Pester's `$test.ScriptBlock.StartPosition` points to the scriptblock body
rather than the `It` keyword on multiline `-ForEach` / `-TestCases`
declarations, and parameterized tests expand to multiple instances that share
one `It` declaration. Because the native scanner records at most one test per
line, inspect any `Declarations` entries that share a `Path` and
`DeclarationLine` with different `DeclarationColumn` / `DeclarationOffset`
values separately so a second same-line `It` declaration is never hidden. Any
test whose `It` call receives a scriptblock variable has no inline AST body to
match and appears in `UnresolvedDeclarations`; verify those entries against
source instead of treating `BodyStartLine` as a declaration line.

`Run.SkipRun = $true` still executes all discovery-time code: `BeforeDiscovery`
blocks, top-level test-file code, `Describe`/`Context` bodies, and parameter
expressions. Before running discovery on a suite, inspect or isolate any
container whose discovery-time code mutates files, alters environment state, or
calls external services so discovery does not modify the audited checkout.


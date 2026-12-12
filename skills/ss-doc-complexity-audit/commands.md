# Command reference

Run every command from PowerShell 7.6 or later with strict mode and native
command failure handling. Each snippet is independent. Resolve `ss-ai` with
`Get-Command`; if it is not available, report the dependency instead of installing or
substituting another utility.

Use literal single-quoted placeholders. Double any apostrophe in substituted
single-quoted values. Write JSON payloads with native file-authoring tools, not
with `Set-Content`, `Out-File`, or `ConvertTo-Json` pipelines. Use one
session-local state directory for all four native commands.

## Resolve a pull request

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$comparison = & '{{SKILL_ROOT}}\scripts\Resolve-PullRequest.ps1' `
  -Url '{{PULL_REQUEST_URL}}' `
  -RepositoryPath '{{REPOSITORY_PATH}}' `
  [-ProviderRecordPath '{{PROVIDER_RECORD_PATH}}'] |
  ConvertFrom-Json
```

| Placeholder | Description |
| --- | --- |
| `SKILL_ROOT` | Installed `ss-doc-complexity-audit` skill root. |
| `PULL_REQUEST_URL` | GitHub or Azure DevOps pull-request browser URL. |
| `REPOSITORY_PATH` | Local Git repository whose configured remote must match the provider repository. |
| `PROVIDER_RECORD_PATH` | Optional captured provider response for offline or stubbed resolution; omit for `gh` or `az`. |

Success writes compact JSON to stdout with `provider`, `repositoryIdentity`,
`baseCommit`, `headCommit`, `baseRefName`, `headRefName`, `comparison:
merge-base`, and `remoteName`. The `repositoryIdentity` is canonical and contains
no credentials. Retain the record. Verify both commits
exist locally and fetch a missing commit from `remoteName` without switching
checkout or changing refs. On error, preserve the diagnostic and do not start
initialization.

## Initialize

Git mode:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit initialize `
  --state-directory '{{STATE_DIRECTORY}}' `
  --repository-path '{{REPOSITORY_PATH}}' `
  --base '{{BASE_REVISION}}' `
  --head '{{HEAD_REVISION}}' `
  --comparison '{{COMPARISON_MODE}}' `
  [--glossary-path '{{GLOSSARY_PATH}}'] `
  [--mechanical-checks-path '{{MECHANICAL_CHECKS_PATH}}'] `
  [--force-semantic]
```

Explicit-file mode:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit initialize `
  --state-directory '{{STATE_DIRECTORY}}' `
  --file '{{FILE_PATH}}' `
  [--baseline-file '{{BASELINE_PATH}}'] `
  [--label '{{SOURCE_PATH}}'] `
  [--supporting-file '{{SUPPORTING_FILE_PATH}}'] `
  [--supporting-label '{{SUPPORTING_SOURCE_PATH}}'] `
  [--glossary-path '{{GLOSSARY_PATH}}'] `
  [--mechanical-checks-path '{{MECHANICAL_CHECKS_PATH}}'] `
  [--force-semantic]
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Absolute path to a new, empty session-local directory outside the repository; the command writes `audit-state.json` inside it. |
| `REPOSITORY_PATH` | Absolute path to a local Git repository. Use only in Git mode. |
| `BASE_REVISION` | Base ref or full commit. `--base-commit` and `--base-ref` are accepted aliases. |
| `HEAD_REVISION` | Head ref or full commit. `--head-commit` and `--head-ref` are accepted aliases. |
| `COMPARISON_MODE` | `merge-base` or `exact`. Always pass `merge-base` for provider source/target OIDs and PR refs. When omitted, the native command selects `exact` for two full commit object IDs and `merge-base` otherwise. |
| `FILE_PATH` | Head-side explicit file. Repeat `--file` for a batch. Do not use with Git mode. |
| `BASELINE_PATH` | Optional old-side file paired by argument order with `--file`. In mixed batches, place each baseline after its corresponding file and use an explicit empty baseline at omitted positions; the count may be at most the file count and excess values are rejected. |
| `SOURCE_PATH` | Optional logical source path paired by argument order with `--file`; the count may be at most the file count and excess labels are rejected. |
| `SUPPORTING_FILE_PATH` | Optional supporting source snapshot. Repeat `--supporting-file` for a batch. |
| `SUPPORTING_SOURCE_PATH` | Optional logical path paired by position with `--supporting-file`; the count may be at most the supporting-file count and excess labels are rejected. |
| `GLOSSARY_PATH` | Optional JSON following [glossary.schema.json](schemas/glossary.schema.json). |
| `MECHANICAL_CHECKS_PATH` | Optional JSON following [mechanical-checks.schema.json](schemas/mechanical-checks.schema.json). |

The command rejects an existing state file without changing its bytes and
strictly accepts only `stateVersion: 2`. On success, stdout returns a JSON
receipt containing `statePath`, `stateVersion`, `readingUnitCount`,
`mechanicalStatus`, and `semanticReviewRequired`; Git mode also returns
`comparison` and `mergeBase`. Provider pull-request OIDs use `merge-base` as
the default comparison; explicit endpoint comparisons require `exact`.
Continue when `semanticReviewRequired` is true by
performing the semantic review; otherwise render the deterministic report.
Supporting snapshots can validate secondary evidence, but the command never
measures or triggers semantic review from them. In Git mode, supporting paths
come from the pinned head revision when findings first reference them.
Retain the absolute `statePath`; for every resumed command, use its parent as
the exact state directory instead of resolving a relative spelling again.

## Validate findings

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit validate-findings `
  --state-directory '{{STATE_DIRECTORY}}' `
  --findings-path '{{FINDINGS_PATH}}' `
  --semantic-review-completed
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `FINDINGS_PATH` | JSON payload following [findings-input.schema.json](schemas/findings-input.schema.json). |

The findings file uses the strict schema-valid wrapper (`schemaVersion`,
`semanticReviewCompleted: true`, `checksRun`, and `findings`). The CLI flag can
complete flag-only bare-array input, but does not make an object wrapper with
an omitted required field schema-valid. A completed review lists every executed
check in non-empty, unique `checksRun`. On success, retain `statePath`,
`findingCount`, `verdict`, and `rejectionRecommended`. The command marks a
zero-finding review complete. It rejects mismatched evidence, unsupported
schema versions, missing relational supporting evidence, invalid
concision/provisional-terminology fields, and automated rejection confirmation.
Correct the producer payload and retry; never hand-edit `audit-state.json`.

## Record feedback

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit record-feedback `
  --state-directory '{{STATE_DIRECTORY}}' `
  --feedback-path '{{FEEDBACK_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `FEEDBACK_PATH` | One JSON record, an array, or an object whose `feedback` field is an array, following [feedback.schema.json](schemas/feedback.schema.json). |

Use `kept`, `edited`, `dismissed`, `missed`, or `confirmedReject`. `edited`
requires `replacement`. A rejection confirmation requires a matching
`findingId` and exact `readerConsequence`. Success returns `statePath`,
`feedbackCount`, `verdict`, and `rejectionRecommended`. It updates the verdict
and retains the raw disposition. On error, preserve the state and report the
exact binding or schema failure.
Use `missed` only with a complete `missedFinding` whose `findingId` matches the
feedback record. The command validates and inserts that finding atomically.
After any human feedback is recorded, producer findings cannot replace the
finding set.

## Render report

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit render-report `
  --state-directory '{{STATE_DIRECTORY}}' `
  [--output-path '{{REPORT_PATH}}']
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `REPORT_PATH` | Optional output Markdown path. The command atomically publishes the complete report. |

The JSON receipt contains `report`, `outputPath`, and `verdict`. Present the
report from the receipt or output path. Read the scorecard, check outcomes,
findings, comparison, triggers, and execution diagnostics. On error, report the
exact state or publication diagnostic; do not reconstruct a report from partial
fields.

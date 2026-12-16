# Command reference

Run every command in PowerShell 7.6 or later with strict mode and native
command failure handling. Resolve `ss-ai` with `Get-Command` and use one
session-local state directory for all commands.

## Initialize a pull request

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit initialize `
  --state-directory '{{STATE_DIRECTORY}}' `
  --repository-path '{{REPOSITORY_PATH}}' `
  --pr-url '{{PULL_REQUEST_URL}}' `
  [--provider-record-path '{{PROVIDER_RECORD_PATH}}']
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | New absolute session-local directory; the command creates `audit-state.json`. |
| `REPOSITORY_PATH` | Local Git repository with a configured remote matching the provider repository. |
| `PULL_REQUEST_URL` | Supported GitHub or Azure DevOps pull-request URL. |
| `PROVIDER_RECORD_PATH` | Optional captured provider JSON. Omit to use the authenticated `gh` or `az` CLI. |

The receipt contains `statePath`, `stateVersion`, `readingUnitCount`,
`semanticReviewRequired`, `comparison`, `mergeBase`, `provider`,
`repositoryIdentity`, `remoteName`, `baseRefName`, and `headRefName`. The native
resolver validates provider identity and fetches missing immutable commits.

## Initialize local Git endpoints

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
  [--comparison '{{COMPARISON_MODE}}']
```

| Placeholder | Description |
| --- | --- |
| `BASE_REVISION` | Base ref or full commit. `--base-commit` and `--base-ref` are aliases. |
| `HEAD_REVISION` | Head ref or full commit. `--head-commit` and `--head-ref` are aliases. |
| `COMPARISON_MODE` | `merge-base` or `exact`. Omit to select `exact` for two full object IDs and `merge-base` otherwise. |

The receipt contains `statePath`, `stateVersion`, `readingUnitCount`,
`semanticReviewRequired`, `comparison`, and `mergeBase`. A zero-reading-unit
comparison is valid and skips semantic review.

## Initialize explicit files

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit initialize `
  --state-directory '{{STATE_DIRECTORY}}' `
  --file '{{FILE_PATH}}' `
  [--label '{{SOURCE_PATH}}'] `
  [--supporting-file '{{SUPPORTING_FILE_PATH}}'] `
  [--supporting-label '{{SUPPORTING_SOURCE_PATH}}']
```

| Placeholder | Description |
| --- | --- |
| `FILE_PATH` | Complete head document. Repeat `--file` for a batch. |
| `SOURCE_PATH` | Optional logical path paired by position with `--file`; label count cannot exceed file count. |
| `SUPPORTING_FILE_PATH` | Optional complete supporting source. Repeat for a batch. |
| `SUPPORTING_SOURCE_PATH` | Optional logical path paired with `--supporting-file`; label count cannot exceed source count. |

All initialization modes accept only compatible `stateVersion: 3` state and
reject an existing state file without changing its bytes. Continue to semantic
review only when `semanticReviewRequired` is true.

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
| `STATE_DIRECTORY` | Exact initialized state directory. |
| `FINDINGS_PATH` | JSON following [findings-input.schema.json](schemas/findings-input.schema.json). |

The receipt contains `statePath`, `findingCount`, `verdict`, and
`rejectionRecommended`. Validation requires completed review, covered
`checksRun` values, exact head evidence, primary evidence inside `touchedScopes`,
and valid relational supporting evidence. A zero-finding review completes
normally. Correct producer JSON and retry; never edit `audit-state.json`.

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
| `FEEDBACK_PATH` | One JSON record, an array, or an object with a `feedback` array following [feedback.schema.json](schemas/feedback.schema.json). |

Use `kept`, `edited`, `dismissed`, `missed`, or `confirmedReject`. The receipt
contains `statePath`, `feedbackCount`, `verdict`, and `rejectionRecommended`.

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
| `REPORT_PATH` | Optional output Markdown path. Omit it to receive the report only in the receipt. |

The receipt contains `report`, `outputPath`, and `verdict`. Present the complete
report from the receipt or published file. A zero-reading-unit report includes
`No documentation changes in scope.`

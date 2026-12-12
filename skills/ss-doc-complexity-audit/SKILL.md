---
name: ss-doc-complexity-audit
description: Audit changed pull-request documentation for mechanical conformance, evidence-backed understandability, terminology consistency, and report refinement with explicit human feedback. ONLY use this when the skill is explicitly invoked (by name) by the user. This skill is NOT meant for automatic invocation.
---

# Key terms

A **reading unit** is one complete document that a reader can open
independently. **Mechanical Status** is the aggregate `Pass`, `Fail`, or
`Incomplete` result of deterministic checks. An **Understandability Verdict**
is the separate evidence-backed semantic result: `Not assessed`,
`Targeted edits needed`, `Reject — Not understandable enough`, or
`No material issue found`.

# Scope

Audit documentation changes as complete reading units, then attribute introduced
or worsened problems to the selected comparison. Use deterministic `ss-ai
doc-audit` operations for snapshot, validation, feedback, and rendering; use
semantic judgment only for the four-axis review.

Separate **Mechanical Status** from the **Understandability Verdict**. Never
emit `Reject — Not understandable enough` without explicit human confirmation
bound to a finding and its exact reader consequence. Do not rewrite source
documentation as part of an audit. Read the [operational rubric](rubric.md)
before semantic review.

# Contract

- Keep audit state session-local in a new directory outside the repository.
- Use the complete base and head snapshots retained by `audit-state.json`.
- Give every evidence span its own `sourcePath`, inclusive 1-based line and
  character columns, and exact quote.
- Give every finding the canonical `checkId` and its matching `axis`; record all
  executed checks in `checksRun`, including completed zero-finding runs.
- Treat length and syntax metrics as advisory signals, never as hard gates.
- Do not invent mechanical coverage. Preserve unavailable and errored checks.
- Keep raw feedback session-local by default.
- Learning Step 1 never writes files, creates worktrees, or opens pull requests.
- Never copy or anonymize private PR prose or contracts into a public `ss-ai`
  fixture. Use independently written synthetic examples or omit the fixture.

# Subagent configuration

The `gpt-6-luna` orchestration entrypoint is a checklist-follower. It resolves
scope, invokes deterministic commands, validates their receipts, dispatches
bounded semantic and writing work, and records user decisions. It never performs
Stage 2 semantic review or Stage 5 Step 1 learning analysis directly.

Always dispatch a `task` and pass the explicit model override:

| Work | Custom agent | Model |
| --- | --- | --- |
| Stage 2 semantic review and Stage 5 Step 1 learning analysis | `ss-doc-complexity-audit-worker` | `gpt-6.2-sol` |
| Human-readable output refinement and Stage 5 Step 2 approved edits | `ss-doc-complexity-audit-writer` | `mai-code-2` |

If the named custom agent is unavailable in the runtime, use
`agent_type: "general-purpose"` with the same explicit `model`. Keep the
entrypoint out of semantic analysis and approved repository edits in both
paths.

# Stage 1: Resolve scope and initialize audit state

Determine whether the request supplies a GitHub or Azure DevOps PR URL, local
Git refs or commits, or explicit files. Select complete Markdown reading units
and neighboring evidence needed to resolve API terms, symbols, and internal
links. For a PR URL, resolve the provider comparison once:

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
| `SKILL_ROOT` | Installed or checkout-local `ss-doc-complexity-audit` skill directory. |
| `PULL_REQUEST_URL` | GitHub or Azure DevOps pull-request URL. |
| `REPOSITORY_PATH` | Local repository whose configured remote must match the URL. |
| `PROVIDER_RECORD_PATH` | Optional captured provider JSON used instead of `gh` or `az`. Drop this argument for live resolution. |

On success, retain `baseCommit`, `headCommit`, `baseRefName`, `headRefName`,
`comparison`, `remoteName`, and the canonical credential-free
`repositoryIdentity`. Fetch either missing commit from
the verified remote without changing refs or checkout:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

foreach ($commit in @($comparison.baseCommit, $comparison.headCommit)) {
  $previousNativePreference = $PSNativeCommandUseErrorActionPreference
  try {
    $PSNativeCommandUseErrorActionPreference = $false
    & git -C '{{REPOSITORY_PATH}}' cat-file -e "$commit^{commit}" 2>$null
    $objectExists = $LASTEXITCODE -eq 0
  } finally {
    $PSNativeCommandUseErrorActionPreference = $previousNativePreference
  }
  if (-not $objectExists) {
    & git -C '{{REPOSITORY_PATH}}' fetch --no-tags --no-write-fetch-head `
      $comparison.remoteName $commit
    & git -C '{{REPOSITORY_PATH}}' cat-file -e "$commit^{commit}"
  }
}
```

Never use an Azure
DevOps-generated merge commit. On error, stop and report the exact resolver
diagnostic.

Initialize a PR or local Git audit:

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

For explicit files, replace the repository arguments with one or more
`--file '{{FILE_PATH}}'` arguments and optional position-matched
`--baseline-file '{{BASELINE_PATH}}'` and `--label '{{SOURCE_PATH}}'` arguments.
In a mixed batch, place each `--baseline-file` after its corresponding
`--file`; provide an explicit empty baseline for a middle file rather than
omitting it, or positional pairing can shift. Do not mix Git and explicit-file
inputs. `--force-semantic` selects all captured reading units, not supporting
sources.

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Absolute path to a new, empty session-local directory outside the repository. Reuse it unchanged, or derive it from the parent of the retained absolute `statePath`. |
| `REPOSITORY_PATH` | Absolute local Git working-tree path. |
| `BASE_REVISION` | Base ref or full commit; for a PR use the resolver's `baseCommit`. |
| `HEAD_REVISION` | Head ref or full commit; for a PR use the resolver's `headCommit`. |
| `COMPARISON_MODE` | `merge-base` for PR refs/OIDs; `exact` for an explicit endpoint comparison. |
| `GLOSSARY_PATH` | Optional strict [glossary.schema.json](schemas/glossary.schema.json). |
| `MECHANICAL_CHECKS_PATH` | Optional strict [mechanical-checks.schema.json](schemas/mechanical-checks.schema.json). |
| `FILE_PATH` | Head file for explicit-file mode; repeat in the intended order. |
| `BASELINE_PATH` | Optional baseline paired by position; omit for an empty baseline. |
| `SOURCE_PATH` | Optional logical source label paired by position. |

Retain the returned absolute `statePath`, `stateVersion`, `readingUnitCount`,
`mechanicalStatus`, `semanticReviewRequired`, and Git comparison details from
stdout. If the state path exists or its version is incompatible, preserve it
and stop without migration or interpretation. On any other error, report the
exact diagnostic and do not recreate alternate state.

# Stage 2: Perform evidence-backed semantic review

When initialization says semantic review is required, the entrypoint must always
dispatch a `task` to `ss-doc-complexity-audit-worker`, passing
`model: "gpt-6.2-sol"`. If that custom agent is unavailable, dispatch
`agent_type: "general-purpose"` with `model: "gpt-6.2-sol"`. Give the worker the audit state, triggered reading units, rubric, relevant
neighboring evidence, requested `checkId` subset if any, and output path. The
worker must read [rubric.md](rubric.md) and execute all nine independent checks
in Full-Audit Mode by default, or only the requested subset in Single-Check
Mode:

- `factual-contradiction`;
- `lossless-bloat`;
- `synonym-drift`;
- `term-overloading`;
- `unqualified-generic-term`;
- `stilted-terminology`;
- `hidden-actor`;
- `ambiguous-lifecycle-boundary`; and
- `scattered-reconciliation`.

Attribute only introduced or worsened findings to the selected comparison.
Abstain when intent, identity, authority, or reader consequence is not
established. Apply each check without bleeding criteria from another check.
Populate `checkId` and its matching `axis` on every finding. Populate
`checksRun` with exactly the executed IDs. Complete the review even when the
result contains zero findings.

The worker writes strict
[findings-input.schema.json](schemas/findings-input.schema.json) JSON and
verifies exact quotes and inclusive coordinates. The `gpt-6-luna` entrypoint
must not substitute its own semantic conclusions. Validate and persist the
worker's payload:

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
| `STATE_DIRECTORY` | Exact directory initialized in Stage 1. |
| `FINDINGS_PATH` | Completed `schemaVersion: 1` findings payload following the findings schema. |

Retain `statePath`, `findingCount`, `verdict`, and `rejectionRecommended`. A
successful zero-finding payload is still a completed review. On validation
error, inspect the cited source, range, completion flag, required concision or
terminology fields, `checkId`-to-axis match, `checksRun`, and exact quote, then
correct the payload. Do not weaken the evidence contract or edit persisted
state manually.

# Stage 3: Render and deliver the Markdown report

Render the report after findings validation, or directly after Stage 1 when
semantic review was not triggered:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop).Source
& $ssAi doc-audit render-report `
  --state-directory '{{STATE_DIRECTORY}}' `
  --output-path '{{REPORT_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `STATE_DIRECTORY` | Exact initialized audit state directory. |
| `REPORT_PATH` | Session-local Markdown output path. Omit `--output-path` to receive the report only in the JSON receipt. |

On success, use the receipt's `report`, `outputPath`, and `verdict`. Present the
Markdown report with its opening scorecard, including Mechanical Status,
Understandability Verdict, reading-unit coverage, checks and unavailable
coverage, findings, comparison, triggers, and execution diagnostics. On error,
preserve the state and report the exact diagnostic.

# Stage 4: Incorporate interactive human feedback

Translate each explicit human decision into strict
[feedback.schema.json](schemas/feedback.schema.json) records. Use `kept`,
`edited`, `dismissed`, `missed`, or `confirmedReject`. A rejection confirmation
must name the finding and repeat its exact reader consequence.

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
| `FEEDBACK_PATH` | JSON containing one feedback record, an array, or a `feedback` wrapper. |

Retain `feedbackCount`, `verdict`, and `rejectionRecommended`. Then rerun
[Stage 3](#stage-3-render-and-deliver-the-markdown-report) and show the updated
report. When a human-readable report-refinement explanation is needed, always
dispatch a `task` to `ss-doc-complexity-audit-writer`, passing
`model: "mai-code-2"` (or `agent_type: "general-purpose"` with that model if the
custom agent is unavailable). Give the writer only verified report content and
recorded decisions. The entrypoint checks that the explanation does not invent
or broaden findings. Editing a reader consequence invalidates its prior confirmation.
Dismissing a finding removes it from active verdict participation. Do not
upgrade feedback into a confirmed rejection unless the user explicitly supplied
the exact binding and rationale. On error, preserve state and report the
diagnostic.

# Stage 5: Optional two-step skill calibration (learning loop)

When the user asks to learn from the session, follow
[learning.md](learning.md).

The checklist-follower entrypoint dispatches Step 1 to
`ss-doc-complexity-audit-worker` with `model: "gpt-6.2-sol"` (or the documented
fallback) and follows the proposal and approval gates in
[learning.md](learning.md). Do not restate or reinterpret that procedure here.

Step 2 starts only after explicit human approval. Always dispatch a `task` to
`ss-doc-complexity-audit-writer`, passing `model: "mai-code-2"` (or
`agent_type: "general-purpose"` with that model if the custom agent is
unavailable). In a new worktree, the writer applies only the exact approved
items to the approved repository. Never interpret approval for one item as
approval for another; never apply declined or unapproved edits.

# Summary contract

Report the Mechanical Status, Understandability Verdict, and concise next step.
Include these execution diagnostics:

- selected scope, comparison mode, and reading-unit count;
- deterministic triggers that fired or the explicit-force decision;
- checks run and unavailable/errored checks;
- verdict state-machine rule matched and whether confirmation is pending;
- explicit feedback dispositions and resulting report version.
- verdict-rule and feedback-processing diagnostics read from the persisted
  `audit-state.json` at the absolute `statePath`, not reconstructed from
  conversation memory.

When publishing the summary as a GitHub comment, place the diagnostics in a
collapsible `<details>` block. Prefix agent-authored external GitHub comments
and pull requests with `[Copilot speaking]`.

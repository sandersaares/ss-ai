---
name: ss-doc-complexity-audit
description: Audit changed technical documentation for evidence-backed understandability, terminology consistency, and report refinement with explicit human feedback. ONLY use this when the skill is explicitly invoked by name. This skill is NOT meant for automatic invocation.
---

# Key terms

A **reading unit** is one complete document that a reader can open independently.
Its `touchedScopes` identify the structural sections affected by the selected
change. An **Understandability Verdict** records the evidence-backed semantic
result: `Not assessed`, `Targeted edits needed`,
`Reject — Not understandable enough`, or `No material issue found`.

# Scope

Audit changed documentation as complete reading units. Use native `ss-ai
doc-audit` operations for initialization, validation, feedback, and rendering,
and use semantic judgment only for the four-axis review. Never emit a confirmed
rejection without explicit human confirmation bound to one finding and its exact
reader consequence. Do not rewrite source documentation as part of an audit.
Read [rubric.md](rubric.md) before semantic review.

# Contract

- Keep audit state in a new session-local directory outside the repository.
- Review complete head `content` retained by `readingUnits`.
- Restrict each primary `evidence` span to its reading unit's `touchedScopes`.
- Inspect preexisting issues in touched structural items and skip untouched
  structural items as finding candidates.
- Allow supporting evidence anywhere in retained head `content` or
  `supportingSources`.
- Omit `snapshot` from every evidence span.
- Give every span exact `sourcePath`, quote, and inclusive 1-based line and
  character coordinates.
- Give every finding a canonical `checkId` and matching `axis`, and record every
  executed check in `checksRun`.
- Keep raw feedback session-local by default.
- Never copy private PR prose or contracts into a public fixture. Use
  independently written synthetic examples or omit the fixture.

# Subagent configuration

The orchestration entrypoint follows the checklist and coordinates native
commands. It does not perform Stage 2 semantic reasoning.

| Work | Custom agent | Model |
| --- | --- | --- |
| Stage 2 semantic review and Stage 5 Step 1 learning analysis | `ss-doc-complexity-audit-worker` | `gpt-6.2-sol` |
| Human-readable refinement and approved Stage 5 Step 2 edits | `ss-doc-complexity-audit-writer` | `mai-code-2` |

Use `agent_type: "general-purpose"` with the same explicit model when the named
custom agent is unavailable. Never use the entrypoint as a substitute for the
semantic worker.

# Stage 1: Resolve scope and initialize audit state

Select one input mode: pull-request URL, local Git endpoints, or explicit files.
For a GitHub or Azure DevOps pull request, initialize directly through the
native resolver:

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
| `STATE_DIRECTORY` | Absolute path to a new session-local state directory outside the repository. |
| `REPOSITORY_PATH` | Local repository whose configured remote matches the pull request. |
| `PULL_REQUEST_URL` | Supported GitHub or Azure DevOps pull-request URL. |
| `PROVIDER_RECORD_PATH` | Optional captured provider JSON for offline resolution. Omit for authenticated live provider resolution. |

The command validates provider identity, resolves and fetches the immutable
base/head commits as needed, and initializes a merge-base comparison without
changing the checkout. On success, retain `statePath`, `stateVersion`,
`readingUnitCount`, `semanticReviewRequired`, `comparison`, `mergeBase`,
`provider`, `repositoryIdentity`, `remoteName`, `baseRefName`, and
`headRefName`.

For a local Git comparison, run the same command with `--base`, `--head`, and
optional `--comparison` instead of `--pr-url`. For explicit head files, use
repeatable `--file` and position-matched `--label`; supporting evidence can use
position-matched `--supporting-file` and `--supporting-label`.

Preserve existing or incompatible state unchanged and stop on every
initialization error.

# Stage 2: Perform evidence-backed semantic review

Run this stage only when Stage 1 reports `semanticReviewRequired: true`, which
means `readingUnitCount` is greater than zero. Dispatch a task to
`ss-doc-complexity-audit-worker` with the exact absolute state path, rubric,
requested check subset if any, and output path. The worker runs all eight
independent checks in Full-Audit Mode unless the assignment requests a subset.

The worker reads each `readingUnits[].content` as complete head-document
context. It may flag a preexisting issue in a touched structural item, but it
must skip untouched items as primary finding candidates. Each finding's primary
`evidence` must be wholly inside one of that reading unit's `touchedScopes`.
Supporting evidence may cite any retained head content or
`supportingSources`.

The worker writes strict
[findings-input.schema.json](schemas/findings-input.schema.json) JSON with no
`snapshot` field. It validates exact quotes and inclusive coordinates and
completes the review even when it reports zero findings.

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
| `FINDINGS_PATH` | Completed `schemaVersion: 1` findings payload. |

Retain `statePath`, `findingCount`, `verdict`, and `rejectionRecommended`.
Correct a rejected producer payload rather than editing persisted state.

# Stage 3: Render and deliver the report

Run Stage 3 after validated Stage 2 findings. When Stage 1 reports
`semanticReviewRequired: false` because `readingUnitCount == 0`, skip Stage 2
and render immediately.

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
| `REPORT_PATH` | Session-local Markdown output path. Omit `--output-path` to return only the report receipt. |

Use the receipt's `report`, `outputPath`, and `verdict`. The report contains the
verdict, reading-unit coverage, findings, comparison, and execution
diagnostics. Preserve state and report the exact diagnostic on failure.

# Stage 4: Incorporate interactive human feedback

Translate explicit human decisions into strict
[feedback.schema.json](schemas/feedback.schema.json) records. Use `kept`,
`edited`, `dismissed`, `missed`, or `confirmedReject`. A rejection confirmation
names the finding and repeats its exact reader consequence.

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
| `FEEDBACK_PATH` | One feedback record, an array, or a `feedback` wrapper. |

Retain `feedbackCount`, `verdict`, and `rejectionRecommended`, then rerun
Stage 3. Dispatch `ss-doc-complexity-audit-writer` when a human-readable
explanation is needed. Give it only verified report content and recorded
decisions.

# Stage 5: Optional skill calibration

When the user asks to learn from the session, follow [learning.md](learning.md).
Dispatch Step 1 analysis to the worker: Step 1 performs zero writes and presents
a unified diff (`---` / `+++` in a `diff` block), target repository, visibility
(`public`, `private`, or `internal`), synthetic example or omission note, and an
explicit request for user approval. Start Step 2 only after explicit approval,
dispatching approved repository edits to the writer in a new worktree. Never
extend approval to an unapproved item or repository.

# Summary contract

Report the Understandability Verdict and concise next step. Include diagnostics
for the selected scope, comparison mode, reading-unit count, checks run,
verdict rule, pending confirmation, and explicit feedback dispositions. Read
persisted diagnostics from the absolute `statePath`. When publishing the
summary as a GitHub comment, put diagnostics in a collapsible `<details>` block
and prefix the comment with `[Copilot speaking]`.

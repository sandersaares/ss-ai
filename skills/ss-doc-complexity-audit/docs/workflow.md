# Workflow

## Stage 1: Initialize

A user invokes the skill explicitly for a pull request or documentation
comparison. Pull-request initialization uses one native command with
`--repository-path` and `--pr-url`, optionally with a captured provider record.
The command validates provider identity and resolves the immutable comparison.

Local Git mode uses explicit base and head inputs. Explicit-file mode selects
complete head files. Initialization retains complete reading units, source
hashes, changed head lines, and `touchedScopes`.

## Stage 2: Review semantics

Stage 2 runs only when `semanticReviewRequired` is true. The worker reads each
complete head `content`, uses `touchedScopes` to select primary finding
candidates, and permits supporting evidence anywhere in retained head content.
It may report a preexisting problem in a touched structural item.

The worker writes exact schema-valid findings and records every executed check.
It completes zero-finding reviews. Native validation rejects primary evidence
outside touched scopes, exact-quote mismatches, invalid coordinates, and
insufficient relational evidence.

## Stage 3: Render

Stage 3 renders after findings validation. If `readingUnitCount` is zero,
`semanticReviewRequired` is false and the workflow skips Stage 2. The native
report states that no documentation changes are in scope.

The report contains the Understandability Verdict, reading-unit coverage,
findings, comparison, and execution diagnostics. Each primary citation
identifies a touched structural scope; supporting citations can provide wider
head context.

## Stage 4: Refine interactively

A user can keep, edit, dismiss, or add a finding, or explicitly confirm one
rejection-level reader consequence. Native feedback updates the persisted
state and recalculates the verdict. Report refinement does not rewrite source
documentation or open a pull request.

## Stage 5: Calibrate

The worker can analyze retained findings and feedback and propose an exact,
approval-gated change. Step 1 performs no repository mutation. Step 2 applies
only explicitly approved items in a new worktree.

## Disclosure

Private pull-request content stays session-local unless the user approves a
targeted disclosure. Public proposals use independently written synthetic
examples or state that no safe fixture is available. Visible reports and
proposals remain inside their target repository's disclosure boundary.

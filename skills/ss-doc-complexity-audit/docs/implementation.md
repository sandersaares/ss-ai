# `ss-doc-complexity-audit` implementation

## Architecture

The checklist entrypoint coordinates deterministic native commands:

```text
initialize
    -> version 3 audit state
    -> semantic review when reading units exist
    -> validate-findings
    -> optional record-feedback
    -> render-report
```

`packages/ss-ai-doc-audit/` owns PR resolution, comparison extraction,
structural scope selection, evidence validation, state transitions, and report
rendering. `packages/ss-ai/src/doc_audit.rs` exposes these operations through
the `ss-ai` executable.

The worker on `gpt-6.2-sol` performs Stage 2 semantic review. The writer on
`mai-code-2` refines human-readable output and applies explicitly approved
calibration edits.

## Initialization

Pull-request mode accepts `--pr-url` and optional `--provider-record-path`.
Native code parses the supported provider URL, validates provider data,
selects the matching remote, fetches immutable commits, and runs a merge-base
comparison. Local Git mode accepts `--base`, `--head`, and optional
`--comparison`. Explicit-file mode accepts repeatable `--file` plus optional
labels and supporting sources.

Initialization writes `stateVersion: 3`. The command returns
`readingUnitCount` and `semanticReviewRequired`. A zero-reading-unit comparison
requires only report rendering.

## Structural scope

`scopes.rs` converts changed head lines into structural ranges. Markdown scopes
follow visible ATX headings; Rust scopes follow line documentation-comment
blocks and their attached items. `readingUnits[].content` remains complete for
context, while `touchedScopes` restricts primary findings.

`validate.rs` requires primary evidence to fit wholly inside a touched scope.
It validates supporting evidence against complete retained head content
without that restriction.

## Evidence and state

State retains immutable comparison metadata, complete head reading units,
structural scopes, content hashes, supporting sources, semantic review status,
findings, feedback, verdict, and diagnostics. Evidence spans contain no
snapshot field because the state binds each source to one head revision.

State readers accept only version 3. They do not migrate or recover
incompatible records. Read-modify-write commands use retained file transactions
and publish complete files atomically.

## Semantic validation and report

Findings validation checks unique `checksRun` coverage, check-to-axis
agreement, exact source ranges, touched primary scope, relational supporting
evidence, concision fields, and provisional terminology fields. Feedback
validation and verdict recalculation occur in one transaction.

Report rendering distinguishes `Not assessed`, an empty completed review, and
findings. It includes `No documentation changes in scope.` when initialization
finds no reading units.

## Evaluation

Layer 0 tests exercise native state, scope, validation, feedback, and CLI
behavior. Waza workflow tests exercise explicit safety and approval boundaries.
The isolated check and blind head-document quality suites grade semantic
contracts with exact evidence.

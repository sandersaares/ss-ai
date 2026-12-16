# Documentation audit implementation

## Native boundary

`packages/ss-ai/src/doc_audit.rs` exposes the crate through
`ss-ai doc-audit`. The CLI accepts pull-request URLs, local Git endpoints, or
explicit files. It emits compact JSON receipts for initialization, findings
validation, feedback, and rendering.

## Crate responsibilities

| Module | Responsibility |
| --- | --- |
| `model.rs` | Defines version 3 state, exact evidence records, touched scopes, findings, feedback, and verdicts. |
| `diff.rs` | Resolves complete documents from merge-base, exact, or explicit-file inputs. |
| `scopes.rs` | Maps changed head lines to Markdown headings or Rust documentation-comment blocks. |
| `pr.rs` | Parses pull-request URLs, validates provider records, selects a matching remote, and fetches immutable commits. |
| `validate.rs` | Validates producer coverage, primary scope, supporting evidence, finding fields, feedback, and verdict transitions. |
| `state.rs` | Publishes strict versioned state and command receipts through replacement-safe transactions. |
| `report.rs` | Renders deterministic self-contained Markdown. |

## Pull-request resolution

`initialize_pr` resolves provider coordinates before calling the common Git
comparison path. GitHub records supply `baseRefOid`, `headRefOid`,
`baseRefName`, and `headRefName`; Azure DevOps records supply the corresponding
target/source commits and refs. `pr.rs` also canonicalizes local remote URLs so
the audit fetches only from a remote whose primary URL identifies the provider
repository. Commit fetches use Git's ordinary configuration boundary so private
HTTPS remotes retain their configured credential helpers.

## Structural scoping

`scopes.rs` identifies Markdown ATX heading sections while excluding front
matter, fenced code, and HTML comments. Rust scoping groups line documentation
comments and recognizes the attached item signature for trigger attribution.
The persisted scope contains only documentation lines; a code-only edit does
not create a reading unit. A zero-context deletion hunk contributes a nearby
visible head-side anchor when the head document survives. Deleted Rust
documentation lines connect to a surviving adjacent documentation line, while
deletions inside an item body do not attach to its documentation. Rust
signature scanning carries delimiter nesting across lines: item signatures end
at a top-level brace or semicolon, while fields and enum variants also end at a
top-level comma. Markdown fence recognition permits at most three leading
spaces.

Primary evidence validation requires the span to fit wholly inside at least
one persisted `touchedScopes` range. Supporting evidence validation checks
exact head content without applying that touched-scope restriction.

## Persisted state

`audit-state.json` contains complete reading-unit head content and hashes,
supporting source content and hashes, comparison provenance, semantic review
state, executed checks, findings, feedback, verdict, and diagnostics. It stores
no base document, evidence snapshot tag, mechanical outcome, advisory prose
metric, or trigger.

`state.rs` reads and checks `stateVersion` before deserializing the state. It
performs no migration or compatibility recovery. Initialization, validation,
and feedback hold `FileTransaction` across validation and atomic publication.
Report output uses atomic publication and follows an existing output symlink
before replacement.

## Supporting-source loading

Explicit supporting files are read once during initialization. Git supporting
sources are loaded from the pinned head revision when non-primary evidence
first references a path outside the reading units. The resulting source and
hash remain in state for subsequent validation and rendering.

## Semantic producer validation

`CheckId` owns the serialized identifier and parent axis. Completed producer
validation requires a nonempty unique `checksRun` set and rejects findings from
uncovered checks. Relational checks require supporting evidence distinct from
the primary location. Concision and terminology retain their own contract
fields.

`record-feedback` validates inserted or edited records and recomputes the
verdict in the same transaction. Producer submission cannot create a human
rejection confirmation.

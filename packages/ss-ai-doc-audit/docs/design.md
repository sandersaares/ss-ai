# Documentation audit design

## Documentation inputs

The audit treats Markdown documents and Rust line documentation comments as
documentation reading units. Rust source remains intact in the state snapshot;
analysis projects `///` and `//!` comments onto line-aligned Markdown so source
coordinates continue to identify exact Rust bytes. A shared lexical scanner
excludes markers inside nested block comments, character and byte literals, and
string or raw-string literals. The audit treats outer and inner documentation
comment kinds as distinct. Rust block documentation comments (`/** ... */` and
`/*! ... */`) are intentionally excluded because idiomatic Rust documentation
uses line doc comments.

Supporting sources are complete revision-bound snapshots for evidence outside
the audited reading units. They never contribute metrics, checks, or semantic
triggers. Primary finding evidence must belong to a reading unit, while
supporting evidence and provisional-concept spans may use either kind of
snapshot.

## Semantic producer records

Every validated finding identifies one canonical independent check and its
parent semantic axis. The native validator rejects unknown check identifiers
and findings whose check and axis disagree. A semantic producer records the
checks it executed separately from its findings, so a completed audit can
distinguish a check that ran with no findings from a check that did not run.
Completed receipts require non-empty, unique check coverage, and every finding
must identify one covered check. Relational checks require supporting evidence
at a source location distinct from their primary evidence.

## Human decisions

Human feedback is an authoritative extension of the validated producer result.
A `missed` disposition inserts a complete, validated finding with its stated
identifier. Once any feedback is recorded, the semantic producer cannot replace
the finding set.

Feedback requires a completed semantic review.


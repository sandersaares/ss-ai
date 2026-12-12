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

Markdown extraction excludes fenced code, inline-code syntax, front matter, and
HTML comments before calculating prose metrics. A leading thematic break is
retained as document content unless a later delimiter forms a complete front
matter block. Source coordinates remain inclusive, one-based, and count Unicode
scalar values.

Rejected glossary aliases use Unicode-aware case folding. Internal-link checks
recognize unresolved Rustdoc shortcut links while ignoring inline links with
external destinations and link-shaped text inside inline code.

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

Evidence coordinates are type-constrained to positive values. Primary evidence
names the audited current snapshot. Reports render the complete coordinate range
and diff attribution, and preserve evidence quotes as literal Markdown source.

## Human decisions

Human feedback is an authoritative extension of the validated producer result.
A `missed` disposition inserts a complete, validated finding with its stated
identifier. Once any feedback is recorded, the semantic producer cannot replace
the finding set.

Feedback requires a completed semantic review.

Persisted state rejects missing human disposition fields instead of applying
producer defaults. Every comparison field must be present; explicit JSON `null`
records an absent optional value. A wrapped producer receipt that explicitly
reports incomplete semantic review cannot be promoted to completion by a CLI
flag. Bare findings arrays may use the CLI completion flag and infer check
coverage from their finding entries.

State commands bind transactions to one canonical state directory. Report
publication follows an existing output symlink so atomic replacement preserves
the link while updating its destination.


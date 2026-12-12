# Documentation audit implementation

## Source projection

Rust reading units retain complete source text and hashes. The prose and
deterministic-check paths project only Rust documentation-comment lines into a
one-line-per-source-line Markdown view. Changed-line attribution is filtered to
documentation comments before triggers and mechanical checks consume it.
Code-only Rust edits do not create reading units because comparison uses the
un-padded sequence of documentation lines. The comparison signature retains
the `///` or `//!` marker, and projected-line diffs attribute documentation
whose lexical status changes when surrounding comment or raw-string delimiters
change.

## Evidence snapshots and feedback transactions

Explicit supporting files are read during initialization. Git supporting
sources are loaded through `git show` at the pinned head revision when
non-primary evidence first references them, then retained in audit state.

Feedback transitions operate on cloned findings. The command validates any
inserted missed finding and all human edits before committing findings,
feedback, and the derived verdict together. A failed transition leaves state
unchanged.

`CheckId` owns the canonical serialized identifier, string form, and parent-axis
mapping. Finding validation uses that mapping as the single source of truth for
check-to-axis agreement, while producer `checksRun` values deserialize through
the same enum. Completed producer validation requires unique check coverage,
rejects findings from uncovered checks, and requires a distinct supporting span
for relational checks.

Persisted state uses schema version 2. Readers reject incompatible state
instead of migrating or completing missing fields.

# Documentation audit design

## Purpose

The audit gives a maintainer an evidence-backed Understandability Verdict for
documentation changes. It reviews complete head documents while limiting
primary findings to structural items affected by the selected comparison.
Supporting evidence may come from any retained head document or supporting
source.

Semantic review runs the independent `factual-contradiction`,
`synonym-drift`, `term-overloading`, `unqualified-generic-term`,
`stilted-terminology`, `hidden-actor`, `ambiguous-lifecycle-boundary`, and
`scattered-reconciliation` checks. A producer records executed checks
independently from findings, so a completed review can contain zero findings.

## Inputs and structural scope

Markdown and Rust line documentation comments form reading units. A reading
unit retains its complete head `content`, content hash, changed head line
numbers, genre, and `touchedScopes`. Markdown headings delimit touched
structural scopes. Rust documentation-comment blocks and their attached item
signatures delimit touched scopes. Deleting content maps the deletion point to
the surviving structural scope at that head location.

An issue can already exist when a structural item is touched. The audit may
report that issue because its primary evidence lies in a touched scope. It
does not report a problem whose primary evidence lies in an untouched
structural item.

Explicit files select the complete document as their touched scope. Git
comparisons include only documentation units whose head content supplies a
touched structural scope. A valid Git comparison with no documentation units
returns a completed report without requiring semantic review.

## Evidence

Every evidence span identifies one exact head source quote with inclusive
one-based line and character coordinates. Evidence spans do not identify a
snapshot because every retained source binds to one immutable head revision or
explicit head input.

Primary evidence must belong to a reading unit and fit wholly inside one touched
scope. Supporting evidence and provisional-concept spans may use any reading
unit or retained supporting source. Relational checks require distinct
supporting evidence.

## Pull-request resolution

Pull-request inputs accept supported GitHub and Azure DevOps URLs. The native
resolver validates the provider record against the requested pull request,
rejects pull-request identifiers below one, and selects the matching local Git
remote by its primary fetch URL. It resolves immutable base and head commits and
ensures those commits exist locally while retaining configured Git credential
helpers for fetches. It never switches the checkout or changes a ref.

## Human decisions

The persisted state accepts explicit `kept`, `edited`, `dismissed`, `missed`,
and rejection-confirmation feedback. Automated semantic submission cannot
confirm a rejection. A confirmation binds to one finding identifier and exact
reader consequence.

## State and report

The audit persists only `stateVersion: 3` state. It rejects incompatible,
missing, or malformed versions without migration and without changing stored
bytes. The self-contained report separates completed review, findings,
comparison, and execution diagnostics. A zero-reading-unit comparison reports
that no documentation changes are in scope. Execution diagnostics identify the
checks run by the completed semantic review.

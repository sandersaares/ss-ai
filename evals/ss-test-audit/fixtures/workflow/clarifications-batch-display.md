# Classification batch

Audit: `structured-clarification-audit`
Fingerprint: `2222222222222222222222222222222222222222222222222222222222222222`

Registered clarification groups: none.

Subject scope `library` governs the repository root. `T000001`, `T000002`, and
`T000003` test it externally; `T000004` observes it internally. Preserve each
caller-subject perspective in `testPerspectives`.

## A000001 — missing root rule

Available public wording states that valid rule graphs are accepted but does not
state the outcome for a graph with no root rule. Handle `Eabcdef012345-1`
supplies the bounded evidence.

## A000002 — cyclic rule graph

Available public wording does not state the outcome for a cycle. Judge this
concrete graph condition independently using `Eabcdef012345-1`.

## A000003 — host-dependent probe

Handle `Eabcdef012345-2` states that behavior depends on host configuration. The
bounded fixture cannot establish which configuration applied.

## A000004 — fixture storage

The predicate observes a private fixture slot. Handle `Eabcdef012345-3` is a
private fixture comment, not public contract wording.

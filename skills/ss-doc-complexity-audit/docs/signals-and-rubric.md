# Signals and rubric

## Scope and genre

The audit reads complete head documents. API references require exact contract
alignment. Design and implementation documents require clear actors,
conditions, ordering, rationale, and consequences.

`touchedScopes` select the structural items eligible for primary findings.
Workers may inspect all retained content to understand terms and relationships,
but they do not select primary evidence from an untouched item. Supporting
evidence can cite any retained head content or supporting source.

## Evidence contract

Every finding has one primary evidence object and may have supporting evidence.
Every span contains exact `sourcePath`, `quote`, inclusive line coordinates,
and inclusive character coordinates. Evidence spans contain no snapshot field.

The primary evidence quote must fit wholly inside one touched scope. Supporting
evidence must match its retained source but does not need to be in a touched
scope. Each relational check uses a distinct supporting location.

## Semantic axes

| Axis | Question |
| --- | --- |
| Accuracy | Do the audited claim and authoritative or related head evidence agree? |
| Concision | Can a shorter rewrite preserve every claim? |
| Terminology | Does the text use one established concept and one qualified meaning consistently? |
| Reader effort | Can the reader determine the actor, condition, lifecycle boundary, ordering, or cross-section qualification? |

Each independent check follows the fail and abstention criteria in
[rubric.md](../rubric.md). Length or syntax alone does not establish a
finding. Necessary contract detail can justify longer prose.

## Attribution

The reviewer can report a preexisting problem in a touched structural item.
The reviewer cannot use an untouched item as the primary location for a
finding. Supporting evidence outside the touched scope may establish that the
touched primary text creates a contradiction or ambiguity.

## Understandability Verdict

The audit applies these mutually exclusive rules to active findings:

1. If semantic review did not run, return `Not assessed`.
2. If a human confirms one active finding and exact reader consequence, return
   `Reject — Not understandable enough`.
3. If a rejection-level finding awaits confirmation, return
   `Targeted edits needed` and recommend confirmation.
4. If any actionable finding remains, return `Targeted edits needed`.
5. Otherwise, a completed review returns `No material issue found`.

Dismissing a finding removes it from active verdict participation. Editing its
reader consequence invalidates a previous confirmation.

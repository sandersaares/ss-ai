# Worker command recipes

Use named arguments and native values. Invoke the resolved absolute `ss-ai`
executable path supplied in the worker assignment (`{{SS_AI}}`) instead of
relying on `PATH`. Write JSON and free-text request payloads with whichever
native file-writing tool is available (`create` or `apply_patch`, using
`*** Add File` for a new file), pass them through `--*-path`, and read generated
files with `view`. This removes nested shell quoting.

| Placeholder | Value |
| --- | --- |
| `SS_AI` | Resolved absolute `ss-ai` executable path supplied by the orchestrator. |
| `RUN`, `PR` | Absolute run path and PR ID supplied by the orchestrator. The active snapshot digest is inferred from `RUN`. |
| `AFTER` | Returned inventory offset; initially zero. |
| `READ_TOKEN`, `STATE_TOKEN` | Latest native evidence or semantic-state token. |
| `CHANGE` | Native short change reference from inventory, bound to this snapshot. |
| `CONCLUSIONS_PATH`, `SYNTHESIS_PATH` | Paths of JSON files containing semantic inputs with native references. |
| `CONTEXT_PATH` | Path of a JSON array containing specific captured-source ranges. |
| `RATIONALE_PATH` | Path of a text file containing an evidence-backed synthesis explaining a significant partial refusal. |
| `OFFSET`, `LIMIT` | Self-request character continuation and positive page bound. |

# Stage 1: evidence

```powershell
$scope = @('--state-path', '{{RUN}}', '--pull-request-id', '{{PR}}')

& '{{SS_AI}}' autoreapprove assessment @scope --after "{{AFTER}}" --compact --limit 100
& '{{SS_AI}}' autoreapprove read-next @scope --read-token "{{READ_TOKEN}}" --continuation-reference "{{NEXT_REFERENCE}}" --offset "{{OFFSET}}"
& '{{SS_AI}}' autoreapprove read-next @scope --read-token "{{READ_TOKEN}}" --change-id "{{CHANGE}}" --continuation-reference "{{NEXT_REFERENCE}}" --offset "{{OFFSET}}"
& '{{SS_AI}}' autoreapprove unit-read-plan @scope --reference discussion --after "{{AFTER}}" --limit 100
& '{{SS_AI}}' autoreapprove read-units @scope --reference discussion --after "{{AFTER}}" --count "{{COUNT}}" --read-token "{{READ_TOKEN}}"
& '{{SS_AI}}' autoreapprove read-self-authored-requests @scope --offset "{{OFFSET}}" --limit "{{LIMIT}}"
& '{{SS_AI}}' autoreapprove source-context-batch @scope --batch-path '{{CONTEXT_PATH}}'
```

Follow `nextReference` and `nextOffset` from every response. Omit both cursor
arguments for the first request. `read-next` derives one bounded evidence batch,
returning exact text, short change references, content digests, and a cursor for
the next page. Reuse the same cursor after a transient host interruption.
Repeat `--change-id` to select specific changes and their requested context.
Do not assume semantic completion from an empty or completed page.
Do not combine separately bounded tool outputs.

A context batch is an array such as
`[{"changeId":"c1","side":"new","startLine":1,"lineCount":20}]`.
Choose actual necessary ranges within the captured side's line count.
Registration returns references and a new read token without delivering text.
Use that token with `read-next` to deliver all registered ranges. A stale local
token requires current assessment metadata and a retry, not a new snapshot.

For a long discussion, follow each plan page and issue the returned independent
`read-units` windows together as separately bounded calls when they fit context.
Read any missing bindings and continue partial units using their returned
references. For deliberate rereads, use `read-batch` as described in
[native commands](commands.md#stage-2-preparation-and-evidence).
A partial mutable-record continuation supplies its previous content digest.
Handle nonzero command exits explicitly; a failed command supplies no evidence.
When `selfRequestCount` is nonzero, continue the self-request command at every
returned `nextOffset` before refusing renewal. A worker may skip it only when
the native count is zero or complete discussion delivery is already required
and present for the core refusal path.

# Stage 2: conclusions and completion

```powershell
$scope = @('--state-path', '{{RUN}}', '--pull-request-id', '{{PR}}')

& '{{SS_AI}}' autoreapprove conclude @scope --conclusions-path '{{CONCLUSIONS_PATH}}'
& '{{SS_AI}}' autoreapprove synthesize @scope --synthesis-path '{{SYNTHESIS_PATH}}'
& '{{SS_AI}}' autoreapprove complete-partial @scope --change-id "{{CHANGE}}" --rationale-path '{{RATIONALE_PATH}}'
```

A grouped input has the shape
`{"stateToken":"TOKEN","groups":[{"changes":["c1","c2"],"disposition":"insignificant","rationale":"Shared behavioral effect and significance."}]}`.
Use only changes that actually share the explanation. Native code derives
member evidence and conditional replacements. Optional `evidence` names exact
additional native references, including `c1:patch` and returned context references.
The response returns coverage and the next state token, not per-path paperwork.

Final synthesis has the shape
`{"stateToken":"TOKEN","disposition":"insignificant","rationale":"Independent combined-change reasoning.","discussion":"Material objections and their disposition."}`.
Do not add a public-API classification. When applicable user-scoped focus
areas are bound and core `disposition` is not `significant`, `synthesize`
persists the core synthesis and returns
`status: "awaitingFocusAreaChecks"` plus inline
`focusAreaProgress`. The orchestrator uses
`advance-focus-areas` to reserve batches of at most four focus areas, with a
`48 KiB` combined-document cap and up to sixteen live attempts. Batch
submissions return the same inline queue, concurrency, and remaining-budget
projection, so parent coordination needs no separate `results` or
`focus-areas` round trip.
Optional `unresolvedConcerns` retains substantive concerns; any nonempty list
prevents approval. Optional `evidence` cites additional exact evidence. Optional
`selfAuthoredExemptions` records exact `providerCommentId` values,
`authorAccountId` values, canonical `changeId` values, `fixingCommit` OIDs,
`affectedEffect` text, `rationale` text, and any focus-area override. Use the
exact field name `affectedEffect`; the native parser rejects `effect`.
Native validation and completion are atomic: missing delivery or change coverage
leaves the synthesis unrecorded. No separate note, check, or complete call is required.

Use `complete-partial` instead of final full synthesis only for a supported
significant change. Its completion explicitly retains partial coverage and can
never authorize renewal. Missing evidence is not significance. Return native
status and digest; never publish, notify, or infer success from a failed command.

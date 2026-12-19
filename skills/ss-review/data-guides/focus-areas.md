# Focus-area preparation data

Paths in this guide are relative to the skill root. Expansion records use
`schemaVersion: 2`; categorization follows its separate schema.

Every generated focus area's embedded applicability map remains complete:
`effectiveScope`, `necessaryPathScope`, declarations, every origin alternative, and
uncertainties are inputs to the Phase 2A semantic-filter catalog. A path-only
scope supplies decisive criteria when the group's paths prove the result, but
it is not an unconditional filesystem filter. The precursor retains a focus
area when any group member may match any alternative and reads the complete
snapshotted focus-area document when the catalog is inconclusive.

## Reference expansion

`focus-area-expansion-status.json` is an `expansion` record. Each reference has a
unique `id`, canonical `uri`, nonempty `referrers`, `state`, `outputs`, and `error`.
Canonical URIs name either the final external URL or an original same-repository
source location. The agent decides equivalence across redirects or duplicate
content; once identified, register additional referrers against the same ID.
Distinct section imports of one target use fragment-qualified `Reference`
identity such as `target#section`; a whole-file reference keeps its own full
range and identity.

Each `referrer` names `parentId` (null for a direct instruction), a source span,
the scope introduced at this edge, and verbatim declaration spans. Spans use the
root, path, and inclusive line conventions from `focus-area-format.md`. Direct
referrers must name `instruction-set-source`; nested referrers name their
parent's frozen expanded output. Do not edit or replace reference links in those
files after registration. The manifest supplies their expanded targets.

Use `pwsh-calls/update-focus-area-expansion.md` to initialize, register, record
outcomes, query inherited contexts, and finalize. A registration draft has the
`referenceInput` shape:

```json
{
  "id": "api-guidance",
  "uri": "https://example.invalid/api",
  "referrers": [{
    "parentId": null,
    "source": { "root": "instruction-set-source", "path": "rules.md", "startLine": 4, "endLine": 4 },
    "scope": "Published APIs.",
    "declarations": []
  }]
}
```

A result draft has `referenceResult` shape:

```json
{ "referenceId": "api-guidance", "outputs": ["api-guidance\\rules.md"], "error": null }
```

Each entry in `outputs` targets `instruction-set-raw` either as a relative path
string (claiming the entire raw file) or as an inclusive one-based line-range
object (`{ "path": "external\\...\\guide.md", "startLine": 15, "endLine": 40 }`)
when the reference targets only a specific fragment or section of a
multi-section file (including an already-loaded instruction file). For a
newly fetched raw-only file absent from `instruction-set-source`, materialize
only the targeted fragment and its required scope context before registering
spans unless other reference claims cover the remaining guidance in that file.

Success requires existing raw output files or line ranges that contain at least
one nonblank line and a null error. Failure requires an empty outputs array and
a nonblank error. Pending references cannot be finalized. Finalization derives
`Complete` or `Degraded`; agents never assign the aggregate state. An
intentionally empty reference list finalizes as Complete. Failed references
remain in the manifest, not silently removed.

The command emits `state`, `referenceCount`, `pendingReferenceIds`,
`failedReferences` (objects with `referenceId`, `uri`, `error`), and `contexts`.
A reference query returns contexts as `{ "chain": [...] }`; each chain entry has
`referenceId`, `uri`, `source`, `scope`, and `declarations`. Each chain is a
distinct alternative; conditions within a chain combine. Parent links resolve
recursively on every read, so later referrers propagate to descendants without
rewriting their metadata.

`pwsh-calls/reopen-focus-area-expansion.md` reopens only the active unpublished
generation after late referral discovery. It fences the operation to an
optional retained `generationId`, transitions finalized `Complete` or
`Degraded` expansion to `Unknown`, and invalidates the generation's prior
`scope-verification.json`. Re-register or complete the late output, finalize
again, repair affected chapter boundaries, reassemble, and verify anew.

The update command rejects invalid modified records before saving, including
cycles, missing parents, overlapping outputs within one reference, nested
referrers outside a completed parent's claimed output range, and invalid
`counterpart` spans. Distinct canonical URIs may share the same output range or
claim distinct or nested section ranges on the same file. Finalization
separately verifies that every covering completed parent has a matching nested
referrer (and every nested referrer in a direct file has a matching direct
referrer; when the raw copy of a direct file was edited, supply the optional
`counterpart` span pointing to the identical lines in the opposite root).
During assembly, the validator rejects chapters that partially overlap a
section-scoped output boundary so the map author splits chapters at output
boundaries, and rejects chapters without direct provenance that lie outside
every claimed reference output. Direct provenance is established by native canonicalization of an unchanged
same-path copy in `instruction-set-source` or by ordered, disjoint
`instruction-set-source` spans in `sources` whose verbatim lines match the
chapter's nonblank content (boundary blank lines are allowed). Every directly
sourced chapter in a file with any claimed reference outputs must retain an
empty-origin (`origins: []`) direct applicability alternative, and every
nonempty-origin alternative must match a covering reference chain. For each
reference whose output contains the chapter's content span, include an
applicability alternative for every distinct chain contributed by that
reference.

The assembler and cache-save command require the finalized manifest. Storage
derives completeness from it rather than an agent-transcribed command argument.
Cache hits need only the verified rendered artifacts, not generation intermediates.

## Focus-area maps

Use `pwsh-calls/update-focus-area-map.md` to append a typed one-chapter map to a
worker map, merge worker maps, or regroup categories. It validates before every
replacement, rejects conflicting chapter IDs or category titles, and preserves
chapter scope and provenance during regrouping. The separate focus-area schema
and `focus-area-format.md` remain authoritative for map content.

## Scope verification

Use `pwsh-calls/inspect-focus-area-map.md` for bounded generation inspection.
`summary` provides map counts and the exact map digest, `chapters --include-text`
provides paged chapter digests and resolved provenance, and `compare` checks
staged rendered artifacts. The verifier must not read raw map or Base64
envelopes directly.

Use `pwsh-calls/update-focus-area-verification.md` for the authoritative
`scope-verification.json`. Each record has `schemaVersion`, `generationId`,
`mapPath`, `mapSha256`, `outputsSha256`, whole-map `verdict`, `omissions`, `summary`,
`emptyMapConfirmed`, and `chapters`. Native verification binds each chapter
record to the active chapter digest and retains append-only observations.
Transient worker drafts supply only chapter IDs and semantic verdicts.
Each observation has a monotonic
sequence, a `verified` or `defect` verdict, structured `defects`, and optional
explicit adjudication for an opposite verdict.
Publication requires a `clean` map digest, no omissions, a nonblank summary, and
the exact assembled rendered-output digest, plus current verified coverage for
every chapter; a clean empty map requires `emptyMapConfirmed: true`.
`record` computes `outputsSha256` while holding the generation operation and
rendered-output artifact locks. Use `status` to inspect stale, missing, defect,
removed chapter coverage, and `outputsMatch`; use `reset` only to remove the
generation record.

Multi-category verification uses category-sharded `ss-review-prep` leaves,
each with a distinct input path. A shard may use `appendOmissions` to preserve
other shards' omissions while `record` merges disjoint chapter observations.
Current-digest defect identifiers exclude stale and removed records. Bare
`needsRepair` without a current defect or omission is rejected; historical
digest records remain append-only and are no longer effective for a changed
chapter. Page status and compare responses until `nextAfter` is
null.

Drain all category shards before repair or finalization. A repair re-verifies
only categories owning remaining chapters unless expansion reopening removed
the complete verification record. One lightweight finalizer then performs the
whole-map compare and omission review and alone submits the clean verdict.

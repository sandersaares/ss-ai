```text
ss-ai workflow update-focus-area-verification --session-state "{{PREPARATION_STATE}}" --map-path "{{MAP_PATH}}" --operation status|record|reset [--generation-id "{{GENERATION_ID}}"] [--input-path "{{INPUT_PATH}}"] [--after "{{AFTER_CHAPTER_ID}}"] [--limit "{{LIMIT}}"]
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Generation-specific private preparation directory. |
| `MAP_PATH` | Canonical absolute path to that generation's `focus-area-map.json`. |
| `GENERATION_ID` | Retained generation identifier. Supply it when verifying a fenced worker result. |
| `INPUT_PATH` | JSON input for `record`; omit for `status` and `reset`. |
| `AFTER_CHAPTER_ID` | Exclusive remaining-chapter cursor from a previous status response. |
| `LIMIT` | Positive maximum remaining-chapter count per response. The default is 10. |

For `record`, the input file has this exact shape:

```json
{
  "chapters": [
    {
      "chapterId": "chapter-id",
      "observedDigest": "lowercase-chapter-digest",
      "verdict": "verified",
      "note": "Optional observation."
    }
  ],
  "verdict": "clean",
  "omissions": [],
  "summary": "Optional unless finalizing clean.",
  "emptyMapConfirmed": false
}
```

`chapters` contains zero or more chapter records. Each record requires
`chapterId`, the exact `chapterDigest` returned by map inspection as
`observedDigest`, and a chapter `verdict` of `verified` or `defect`; `note` is
optional. The optional whole-map `verdict` is `clean` or `needsRepair`.
`omissions` is an optional complete list of known semantic omissions,
`summary` is required and nonblank when finalizing clean, and
`emptyMapConfirmed` must be `true` to finalize a clean empty map. Do not submit
unknown properties.

`record` atomically merges the submitted chapter observations into
`scope-verification.json`. It computes `outputsSha256` from the exact assembled
map and rendered `instruction-set-categories.md` plus `focus-areas/*.md`, and
stores that digest in the record. A clean finalization fails when required
rendered outputs are missing or differ from the current map's
`CompleteMap::render`.

`status` reports `outputsSha256`, `outputsMatch`, current, stale, missing,
defect, and removed chapter coverage without changing the record.
`outputsMatch` is false after rendered bytes change, including after raw
file edits followed by reassembly. `outputsSha256` is null when a required
rendered output is missing. `reset` removes the record. The
`ss-review-prep` verification leaf owns and records its semantic verdict; the
nested owner must not synthesize a clean record for it. Stop on errors.
Continue through unresolved chapters until `status` reports `complete: true`,
then publish; defects, stale digests, output mismatches, omissions, and uncovered
chapters require repair and fresh verification.

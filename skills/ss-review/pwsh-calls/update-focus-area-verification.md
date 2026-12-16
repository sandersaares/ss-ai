```text
ss-ai workflow update-focus-area-verification --session-state "{{PREPARATION_STATE}}" --map-path "{{MAP_PATH}}" --operation status|record|reset [--generation-id "{{GENERATION_ID}}"] [--input-path "{{INPUT_PATH}}"] [--after "{{AFTER_CHAPTER_ID}}"] [--limit "{{LIMIT}}"]
```

| Placeholder | Description |
|-------------|-------------|
| `PREPARATION_STATE` | Generation-specific private preparation directory. |
| `MAP_PATH` | Canonical absolute path to that generation's `focus-area-map.json`. |
| `GENERATION_ID` | Retained generation identifier for a fenced worker result. |
| `INPUT_PATH` | JSON input for `record`; omit for `status` and `reset`. |
| `AFTER_CHAPTER_ID` | Exact cursor from the preceding status page. |
| `LIMIT` | Positive remaining-chapter page size; the default is 10. |

Each concurrent verification shard writes a distinct JSON input file:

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
  "appendOmissions": ["Optional durable omission."],
  "summary": "Optional shard summary."
}
```

`record` accepts `appendOmissions` to append and deduplicate omissions from
concurrent shards. It accepts `omissions` only as a replacement complete list;
supplying both properties is an error. A shard records `needsRepair` only when
its payload contains at least one current-digest defect or a nonblank omission.
A neutral shard may omit `verdict` and `summary`; durable `needsRepair` state and
an existing summary then remain intact.

The lightweight finalizer uses a separate input file:

```json
{
  "chapters": [],
  "verdict": "clean",
  "mapSha256": "lowercase-map-digest",
  "outputsSha256": "lowercase-rendered-output-digest",
  "omissions": [],
  "summary": "Fresh nonblank map-wide verification summary.",
  "emptyMapConfirmed": false
}
```

Clean finalization requires fresh, nonblank `summary`, matching `mapSha256` and
`outputsSha256` from the same paged whole-map `compare`, and explicit
`omissions: []`. `emptyMapConfirmed: true` is required only for an empty map.
If any prior or newly found omission remains, finalize `needsRepair` with only
the outstanding omissions.

`record` merges chapter entries by identifier while retaining the canonical
lock order `OPERATION_LOCK -> focus-areas -> map_path ->
scope-verification.json`. Concurrent shard results therefore cannot clobber
one another, and removed chapters are pruned from durable verification state.

Run `status` after every shard drain and repair cycle. Page `remainingChapterIds`
with `nextAfter` until it is `null`, not until `complete` changes. The response
exposes `omissions`, `summary`, and current-digest `defectChapterIds`.
`defectCount` excludes stale and removed chapters; stale current-map defects
remain in `remainingChapterIds` until a replacement shard records the current
digest. Bare `needsRepair` submissions without a current defect or omission are
rejected.

Continue only when every shard's categories have a durable current observation
or a current-digest defect. Route missing chapters back to replacement shards,
repair defects and omissions, then reverify only affected categories. Drain all
live and uncertain shards before repair or finalization. The finalizer may use
fresh `compare` digests even when an earlier reorder left the prior
`outputsMatch: false`; the clean record updates the output binding.

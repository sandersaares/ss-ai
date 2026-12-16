```text
ss-ai workflow inspect-focus-area-map --session-state "{{PREPARATION_STATE}}" --map-path "{{MAP_PATH}}" [--mode summary|chapters|compare] [--category-id "{{CATEGORY_ID}}"] [--chapter-id "{{CHAPTER_ID}}"] [--after "{{AFTER_CHAPTER_ID}}"] [--limit "{{LIMIT}}"] [--include-text]
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Generation-specific private preparation directory. |
| `MAP_PATH` | Absolute path to that generation's `focus-area-map.json`. |
| `CATEGORY_ID` | Optional exact category filter. Omit for all categories. |
| `CHAPTER_ID` | Optional exact chapter filter. Omit for all chapters. |
| `AFTER_CHAPTER_ID` | Exclusive chapter cursor from a previous `nextAfter`. Omit for the first page. |
| `LIMIT` | Positive maximum chapter count per response. The default is 10. |

The default `summary` mode reports map-wide counts, categories, and `mapSha256`.
`chapters` reports bounded chapter digests and provenance; add `--include-text`
only when the semantic verifier needs the resolved source and declaration text.
`compare` reports `Matched` or `Mismatch`, `mapSha256`, and `outputsSha256` for
the staged rendered artifacts and the exact map. `outputsSha256` is null when
the artifact tree is incomplete or has invalid entry kinds. Continue through
`nextAfter` until `complete` is true for paged
`chapters` or `compare` responses. Treat a spill result as a retrieval
instruction: read it before continuing. Stop on errors; do not read raw
`focus-area-map.json` or Base64 envelopes as a substitute for this command.

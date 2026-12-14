```text
ss-ai workflow assemble-focus-areas --session-state "{{PREPARATION_STATE}}" --map-path "{{MAP_PATH}}"
```

| Placeholder | Value |
| --- | --- |
| `PREPARATION_STATE` | Generation-specific `sessionState` returned by begin. |
| `MAP_PATH` | Absolute path to the merged `focus-area-map.json` in the preparation directory. |

Success emits one JSON object with `status: "Assembled"`, `categoryCount`,
`chapterCount`, `mapSha256`, and `outputsSha256`. The digests are lowercase
hexadecimal SHA-256 values. `mapSha256` identifies the assembled map;
`outputsSha256` identifies that map and its rendered guidance in canonical
path order. Pass both unchanged to category verification and the finalizer.
For `categoryCount <= 1`, one leaf verifies and finalizes the map. Multi-category
maps use parallel category shards followed by a lightweight finalizer that
binds `clean` to fresh `compare` digests. Continue to semantic scope
verification. On failure, repair the map or source preparation
and retry; do not review or cache partial artifacts.

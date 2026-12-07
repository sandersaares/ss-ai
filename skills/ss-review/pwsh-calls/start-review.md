```text
ss-ai workflow start-review --output-directory "{{SESSION_STATE}}/findings" --reviewer-id "{{REVIEWER_ID}}" --focus-area "{{FOCUS_AREA}}" --inventory-path "{{FILE_INVENTORY}}" --file-groups-path "{{FILE_GROUPS}}" --queue-path "{{FILE_GROUP_QUEUE}}" {{RESUME_FLAG}}
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory. |
| `REVIEWER_ID` | Exact reviewer identifier from the work manifest. |
| `FOCUS_AREA` | Exact absolute focus-area snapshot path from the manifest. |
| `FILE_INVENTORY` | Immutable inventory snapshot path. |
| `FILE_GROUPS` | Immutable grouped-inventory snapshot path. |
| `FILE_GROUP_QUEUE` | This reviewer's private file-group journal path. |
| `RESUME_FLAG` | Expand to `--resume`, including on the first prepared reviewer dispatch. |

Run this once at review startup. It initializes or resumes the reviewer artifact
and journal, clears a validated failure marker on resume, and claims the current
or next group in one operation.

The JSON result reports `artifactPath`, `artifactStatus`, `pendingWriteupCount`,
`snapshot`, `exhausted`, and `item`. Continue only when `artifactStatus` is
`open`. If `artifactStatus` is `complete`, return the already-sealed artifact
without reopening it. If `exhausted` is `true` and the artifact is open, return
`pendingWriteupCount: 0` as ready to seal, or a positive count as awaiting
writeup materialization.

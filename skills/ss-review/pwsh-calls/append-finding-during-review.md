```text
ss-ai workflow add-finding --artifact-path "{{ARTIFACT_PATH}}" --finding-path "{{FINDING_PATH}}" --context-path "{{SESSION_STATE}}/pr-context.json" --origin reviewer --queue-path "{{FILE_GROUP_QUEUE}}" --writeup-id "{{WRITEUP_ID}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `ARTIFACT_PATH` | Absolute reviewer finding-artifact path. |
| `FINDING_PATH` | Exact persisted path `{{SESSION_STATE}}/staging/{{REVIEWER_ID}}/{{WRITEUP_ID}}.json`. A replacement worker must reuse it verbatim and replay existing valid JSON before generating another writeup. Follow `review.md`, "Finding structure", including multiline Markdown encoded with `\n` and `\n\n`. |
| `FILE_GROUP_QUEUE` | Absolute private journal containing the pending writeup. |
| `WRITEUP_ID` | Durable identifier assigned to this one assessment. |

Pass the file path, not its contents or an encoded payload. The command emits
one JSON object with `findingId` and `artifactPath`. A retry with the same
`writeupId` and identical validated content is crash-safe and idempotent: it
recovers the original `findingId` and completes any missing journal transition.
A retry with different content is rejected. On a validation error, correct the
finding file and retry before continuing.

Drop the `--context-path` argument if there is no `pr-context.json`. Supply it whenever there is one, so that a mistyped follow-up target fails now, while you can still correct it.

This command validates against the full capture programmatically. To inspect a prospective follow-up yourself, use `query-pr-context.md`, not a direct capture read; pass the canonical path unchanged to this command.

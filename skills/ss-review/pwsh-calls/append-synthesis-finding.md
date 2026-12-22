```text
ss-ai workflow add-finding --artifact-path "{{SESSION_STATE}}/findings.json" --finding-path "{{FINDING_PATH}}" [--context-path "{{CONTEXT_PATH}}"] --origin synthesis [--source-id "{{SOURCE_FINDING_ID}}"]
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `FINDING_PATH` | Absolute path of the UTF-8 JSON file holding the bare authored finding object to append. Write it under `{{SESSION_STATE}}/staging/synthesis/` using the authored-content fields in [finding-writeup.md#authored-finding-content](../finding-writeup.md#authored-finding-content) and multiline Markdown escaping rules. Do not wrap it in `finding`, or supply tool-owned `schemaVersion`, `id`, `sourceFindingIds`, or `origin` fields. |
| `CONTEXT_PATH` | Absolute capture path. Supply `--context-path` for a PR review; omit it when the review has no pull request. |
| `SOURCE_FINDING_ID` | Identifier of a finding this one generalizes. Repeat `--source-id` for each source, or omit it when there are none. |

Pass the file path, not its contents or an encoded payload. The command derives
the record version, identity, origin, and source list. For a PR review,
pass the capture so the command validates the finding's final `followUp`,
including a destination inherited from homogeneous sources. Retain the
context-free form for a review without a pull request. The command emits one JSON object with `findingId` and `artifactPath`; retain the assigned identifier before removing any subsumed source findings. On a validation error, correct the finding file and retry before continuing.

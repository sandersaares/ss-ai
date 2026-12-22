```text
ss-ai workflow update-finding --artifact-path "{{SESSION_STATE}}/findings.json" --plan-path "{{PLAN_PATH}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `PLAN_PATH` | Versioned `updates` plan built with [`write-workflow-data.md`](write-workflow-data.md); each item names `findingId` and a rewritten `findingPath`. |

Each `findingPath` names a complete UTF-8 JSON file containing the bare authored
finding object. Do not use the Phase 2C `writeupAttempt` envelope, and omit
tool-owned `schemaVersion`, `id`, `sourceFindingIds`, `origin`, and persisted
anchor `kind` fields. Preserve multiline Markdown using `\n` for line feeds and
`\n\n` for paragraph breaks. Write content with whichever native file-writing
tool is available (`create` or `apply_patch`, using `*** Add File` for a new
file) and pass only file paths.

The command emits one JSON object with `artifactPath` and the `updated` identifiers. On error, apply [error recovery](../error-recovery.md); a rejected batch leaves the artifact unchanged.

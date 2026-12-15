```text
ss-ai workflow prepare-markdown --path "{{SESSION_STATE}}/findings.json" --output-directory "{{SESSION_STATE}}/rendered" --finding-id "{{FINDING_ID}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `FINDING_ID` | Identifier of a finding to re-render. Repeat `--finding-id` for each selected finding. |

Inspect the emitted JSON and apply [error recovery](../error-recovery.md) before using the rendered files.
`--context-path` is optional and is valid only with `--destination tracker`;
do not pass it for this default local rendering.

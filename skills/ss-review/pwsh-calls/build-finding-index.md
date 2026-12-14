```text
ss-ai workflow finding-index --reviewer-directory "{{SESSION_STATE}}/findings" --output-path "{{SESSION_STATE}}/finding-index.json" --manifest-path "{{MANIFEST_PATH}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `MANIFEST_PATH` | Absolute review-work manifest path used for the Phase 2C writeup gate. |

The command validates all Phase 2B detection and Phase 2C writeup signoffs
before reading reviewer sources. Continue only when the writeup gate passes.

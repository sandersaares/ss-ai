```text
ss-ai workflow publish-focus-area-generation --session-state "{{SESSION_STATE}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute review session directory used to begin generation. |

The command infers the active generation ID from `SESSION_STATE`.
Success returns `status: "Published"` and the generation ID. Continue with
real-session artifact validation and cache storage. On failure, stop; do not
copy partial artifacts or reuse another generation's receipt.

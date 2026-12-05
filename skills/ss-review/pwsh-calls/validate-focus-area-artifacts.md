```text
ss-ai workflow validate-focus-area-artifacts --session-state "{{SESSION_STATE}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute review session directory containing the artifacts. |

The command infers the active preparation identity from `SESSION_STATE` and
reports `status: "Valid"` for a complete set. On failure, follow the recovery
path for the current preparation stage.

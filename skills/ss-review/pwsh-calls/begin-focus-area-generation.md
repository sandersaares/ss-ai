```text
ss-ai workflow begin-focus-area-generation --session-state "{{SESSION_STATE}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute review session directory used for cache restore. |

The command infers the active preparation identity from `SESSION_STATE`.
Retain `sessionState` from the JSON result and use it as `PREPARATION_STATE`
for all preparation workers and commands. On failure, stop preparation and apply
the recovery policy; never adopt another generation's work directory.

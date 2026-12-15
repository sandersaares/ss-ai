```text
ss-ai workflow begin-focus-area-generation --session-state "{{SESSION_STATE}}" --preparation-identity "{{PREPARATION_IDENTITY}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute review session directory used for cache restore. |
| `PREPARATION_IDENTITY` | Exact `preparationIdentity` returned by Stage 1 cache restore. |

The command requires a durably confirmed Stage 1 miss, or a confirmed
`ValidationFailed` invalidation, for this exact preparation identity. It
rejects pending restores, cache hits, stale identities, and identities that
do not bind the live instruction-source snapshot.

Retain `sessionState` from the JSON result and use it as `PREPARATION_STATE`
for all preparation workers and commands. On failure, stop and report the
blocker to the owning orchestrator so it can restart Stage 1; never adopt
another generation's work directory.

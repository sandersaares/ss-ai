```text
ss-ai workflow reopen-focus-area-expansion --session-state "{{SESSION_STATE}}" [--generation-id "{{GENERATION_ID}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Canonical real session directory that owns the active unpublished generation. |
| `GENERATION_ID` | Retained generation identifier. Omit only when the owner has no retained fence. |

Only the preparation owner runs this command during late-referral recovery. It
fails unless the selected generation is the active unpublished generation. On
success, the command transitions finalized `Complete` or `Degraded` expansion
back to `Unknown`, invalidates the generation's prior
`scope-verification.json`, and returns `generationId`, `preparationState`,
`state: "Unknown"`, and `referenceCount`. Retain `generationId`, register and
complete the late referral, finalize expansion again, and restart the affected
assembly and semantic-verification work.

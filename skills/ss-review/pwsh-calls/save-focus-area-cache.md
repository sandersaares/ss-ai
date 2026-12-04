```text
ss-ai workflow save-focus-area-cache --session-state "{{SESSION_STATE}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute session-state directory with a published generation and finalized expansion manifest. |

The command infers the active preparation identity and cache options persisted by
`restore-focus-area-cache`. Run only after publishing this generation and
validating its artifacts. The command checks the generation receipt and derives
completeness from the manifest. Stored/Existing means a complete set is cached;
Bypassed reports why storage was skipped. On validation failure, repair the
manifest or source preparation before retrying.

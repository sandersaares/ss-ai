```text
ss-ai workflow remove-finding --artifact-path "{{SESSION_STATE}}/findings.json" --plan-path "{{PLAN_PATH}}" --now-utc "{{NOW_UTC}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `PLAN_PATH` | Versioned `removals` plan built with [`write-workflow-data.md`](write-workflow-data.md); each item names `findingId` and `reason`. |
| `NOW_UTC` | Current UTC time as an RFC 3339 timestamp. |

Check the result and apply [error recovery](../error-recovery.md) on failure.

This unconstrained recipe retires findings during the pre-audit freshness
refresh when intervening source or discussion changes fix or invalidate them.
Phase 4 synthesis uses [`remove-subsumed-findings.md`](remove-subsumed-findings.md) so native validation
requires a surviving synthesis replacement for every removed source.

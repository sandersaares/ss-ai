```text
ss-ai workflow remove-finding --artifact-path "{{SESSION_STATE}}/findings.json" --plan-path "{{PLAN_PATH}}" --now-utc "{{NOW_UTC}}" --require-subsumed
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `PLAN_PATH` | Versioned `removals` plan built with [`write-workflow-data.md`](write-workflow-data.md); each item names a source finding that a surviving synthesis finding fully subsumes and gives the reason. |
| `NOW_UTC` | Current UTC time as an RFC 3339 timestamp. |

Before running the command, append every replacement through
[`append-synthesis-finding.md`](append-synthesis-finding.md). Every finding identifier in `PLAN_PATH` must
appear in the `sourceFindingIds` of a surviving `synthesis` finding in
`findings.json`. Native validation checks the complete batch atomically: an
unsubsumed identifier, including a source covered only by another finding in
the same removal batch, produces an error and leaves `findings.json` unchanged.

The command emits one JSON object naming the removed findings. Check the result
and apply [error recovery](../error-recovery.md) on failure.

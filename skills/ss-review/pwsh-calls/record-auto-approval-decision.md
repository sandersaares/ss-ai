For Phase 5, validate all peer outputs and aggregate the whole classification
pass. The aggregation writes `pass-commit.json` and commits policy decisions as
one authoritative pass:

```powershell
ss-ai workflow review-status --phase classification --manifest-path "{{CLASSIFICATION_MANIFEST_PATH}}"
ss-ai workflow aggregate-review-phase --phase classification --manifest-path "{{CLASSIFICATION_MANIFEST_PATH}}"
```

Every shard must have a valid complete attempt before aggregation. The native
aggregate verifies all peer outputs, the active pass, and every bound input.
If status reports missing or invalid shards, reserve fresh retry outputs and do
not commit individual shard decisions.

For a Phase 7 revalidation of materially revised findings, create a new
`decisions` plan with [`write-workflow-data.md`](write-workflow-data.md) and use the direct, non-shard
form:

```text
ss-ai workflow audit-add-decisions --path "{{SESSION_STATE}}/audit-decisions.json" --plan-path "{{PLAN_PATH}}" --recorded-utc "{{NOW_UTC}}" --policy-classification
```

Phase 5 emits the pass commit and its classification progress. For Phase 7, the
direct call records one policy classification: `auto-approved` carries the
finding into the approved set; `needs-audit` advances the classification loop
but leaves the finding undecided for publication. `--policy-classification`
rejects user verdicts and feedback. The direct call emits the existing
`decisionsPath` and `recorded` response and keeps `reason` optional.
On an error, apply [error recovery](../error-recovery.md). The review orchestrator also uses `needs-audit`
when a substantive revision requires renewed user approval; it then returns directly to the audit.

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `CLASSIFICATION_MANIFEST_PATH` | Absolute manifest path for the active classification pass. |
| `PLAN_PATH` | Absolute non-shard decisions plan for a Phase 7 revalidation decision. |
| `NOW_UTC` | Current UTC time as an RFC 3339 timestamp. |

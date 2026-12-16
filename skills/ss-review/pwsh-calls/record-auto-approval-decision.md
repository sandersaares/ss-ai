For Phase 5, the coordinator commits a worker's manifest-bound staged plan:

```text
ss-ai workflow audit-add-decisions --path "{{SESSION_STATE}}/audit-decisions.json" --plan-path "{{STAGING_DECISION_PATH}}" --recorded-utc "{{NOW_UTC}}" --policy-classification --shard-manifest-path "{{SHARD_MANIFEST_PATH}}" --shard-id "{{SHARD_ID}}" --allow-partial-subset
```

Omit `--allow-partial-subset` for a normally completed worker. Use it only after
confirming that this assigned worker stopped and its staged plan is a nonempty
valid subset. The native command verifies the active pass, every bound input,
the shard payload, exact staging path, policy verdicts, and the required
trimmed, non-empty reason before changing the decision journal.

For a Phase 7 revalidation of materially revised findings, create a new
`decisions` plan with `write-workflow-data.md` and use the direct, non-shard
form:

```text
ss-ai workflow audit-add-decisions --path "{{SESSION_STATE}}/audit-decisions.json" --plan-path "{{PLAN_PATH}}" --recorded-utc "{{NOW_UTC}}" --policy-classification
```

Records one policy classification. `auto-approved` carries the finding into the approved set;
`needs-audit` advances the classification loop but leaves the finding undecided for publication.
`--policy-classification` rejects user verdicts and feedback. A shard commit
emits `decisionsPath`, `recorded`, `replayed`, `shardId`, and `partialSubset`;
verify that the union of `recorded` and `replayed` covers the staged IDs and
track `recorded.length` as the pass's net-new progress. A direct call emits the
existing `decisionsPath` and `recorded` response and keeps `reason` optional.
On an error, apply [error recovery](../error-recovery.md). The review orchestrator also uses `needs-audit`
when a substantive revision requires renewed user approval; it then returns directly to the audit.

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `STAGING_DECISION_PATH` | Exact `stagingDecisionPath` from the assigned shard in the active manifest. |
| `SHARD_MANIFEST_PATH` | Absolute manifest path for the active pass. |
| `SHARD_ID` | Assigned shard identifier. |
| `PLAN_PATH` | Absolute non-shard decisions plan for a Phase 7 revalidation decision. |
| `NOW_UTC` | Current UTC time as an RFC 3339 timestamp. |

# Stage 1: bind runtime identities

```text
ss-ai workflow bind-dispatch --pool "{{POOL}}" --manifest-path "{{MANIFEST_PATH}}" --batch-id "{{CLAIM_BATCH_ID}}" --receipt-sha256 "{{RECEIPT_SHA256}}" (--bindings-path "{{BINDINGS_PATH}}" | --attempt-key "{{ATTEMPT_KEY}}" --agent-id "{{AGENT_ID}}" [--runtime-name "{{RUNTIME_NAME}}"]) [--runtime-agents-path "{{RUNTIME_AGENTS_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `POOL` | `reviewers` or `classification-shards`. |
| `MANIFEST_PATH` | Absolute review-work manifest or active Phase 5 pass manifest. |
| `CLAIM_BATCH_ID` | Exact `claimBatchId` from the preparation or spill envelope. |
| `RECEIPT_SHA256` | Exact canonical `receiptSha256` from that batch. |
| `BINDINGS_PATH` | JSON array or `{ "bindings": [...] }` batch input. |
| `ATTEMPT_KEY` | Runtime task name for one binding. |
| `AGENT_ID` | Runtime identity returned for that attempt. |
| `RUNTIME_NAME` | Optional observed runtime agent name. |
| `RUNTIME_AGENTS_PATH` | Optional scoped `{ "agents": [...] }` snapshot. |

The command atomically records immutable bindings. Runtime names must match
their attempt keys. A retry of the same binding is idempotent; stop on any
overwrite, duplicate-agent, stale-receipt, retired-pass, or correlation error.

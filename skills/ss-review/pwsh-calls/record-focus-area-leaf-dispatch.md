# Record focus-area leaf ownership

```text
ss-ai workflow record-focus-area-leaf-dispatch --session-state "{{PREPARATION_STATE}}" --batch-manifest-path "{{BATCH_MANIFEST_PATH}}" --item-id "{{ITEM_ID}}" --operation "{{OPERATION}}" [--agent-id "{{AGENT_ID}}"] [--outcome "{{OUTCOME}}"]
```

`intent` atomically claims a pending or retryable failed item and consumes one of
its three attempts. `acknowledge` requires `agentId`; `uncertain` preserves
capacity after ambiguous launch. `resolve` requires `completed` or `failed`.
Resolving `active` ownership requires the exact acknowledged `agentId`; omitted
or different identifiers are rejected. Resolving `uncertain` ownership requires
`agentId` to be omitted because that state has no bound agent identity.
Never launch a replacement while the item is dispatching, active, or uncertain.

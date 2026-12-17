# Record focus-area leaf ownership

```text
ss-ai workflow record-focus-area-leaf-dispatch --session-state "{{PREPARATION_STATE}}" --batch-manifest-path "{{BATCH_MANIFEST_PATH}}" --item-id "{{ITEM_ID}}" --operation "{{OPERATION}}" [--dispatch-attempt-token "{{DISPATCH_ATTEMPT_TOKEN}}"] [--agent-id "{{AGENT_ID}}"] [--outcome "{{OUTCOME}}"]
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `PREPARATION_STATE` | Canonical active Phase 1 generation directory. |
| `BATCH_MANIFEST_PATH` | Validated leaf-batch manifest path. |
| `ITEM_ID` | Stable item identifier from the ready page. |
| `OPERATION` | One of `intent`, `acknowledge`, `uncertain`, or `resolve`. |
| `DISPATCH_ATTEMPT_TOKEN` | `attemptToken` returned by the corresponding `intent`; omit only for `intent`. |
| `AGENT_ID` | Agent identifier for `acknowledge` and active resolution. |
| `OUTCOME` | `completed` or `failed` for `resolve`. |

`intent` atomically claims a pending or retryable failed item and consumes one of
its three attempts, then returns the `attemptToken` that binds that launch.
`acknowledge`, `uncertain`, and `resolve` require that exact
`dispatchAttemptToken`. `acknowledge` also requires `agentId`; `uncertain`
preserves capacity after ambiguous launch. `resolve` requires `completed` or
`failed`.
Resolving `active` ownership requires the exact acknowledged `agentId`; omitted
or different identifiers are rejected. Resolving `uncertain` ownership requires
`agentId` to be omitted because that state has no bound agent identity.
Never launch a replacement while the item is dispatching, active, or uncertain.
If the command rejects a transition, do not reinterpret the result as ownership;
investigate the journal binding and preserve the occupied slot.

# Validate and page a focus-area leaf batch

```text
ss-ai workflow validate-focus-area-leaf-batch --session-state "{{PREPARATION_STATE}}" --batch-manifest-path "{{BATCH_MANIFEST_PATH}}" --skill-root "{{SKILL_ROOT}}" --expected-manifest-sha256 "{{BATCH_MANIFEST_SHA256}}" [--after "{{CURSOR}}"] [--limit "{{LIMIT}}"] [--max-bytes "{{MAX_BYTES}}"]
```

When servicing a native nested-dispatch hand-back, bind it directly instead:

```text
ss-ai workflow validate-focus-area-leaf-batch --session-state "{{PREPARATION_STATE}}" --handback-path "{{HANDBACK_PATH}}" --skill-root "{{SKILL_ROOT}}" [--after "{{CURSOR}}"] [--limit "{{LIMIT}}"] [--max-bytes "{{MAX_BYTES}}"]
```

| Placeholder | Description |
| --- | --- |
| `PREPARATION_STATE` | Absolute active generation directory. |
| `BATCH_MANIFEST_PATH` | Absolute batch manifest path for direct owner paging. |
| `HANDBACK_PATH` | Absolute native hand-back path. Do not also supply a manifest unless both resolve to the same canonical path. |
| `SKILL_ROOT` | Absolute installed `skills/ss-review` root. |
| `BATCH_MANIFEST_SHA256` | Exact digest retained for direct owner paging. |
| `CURSOR` | Opaque cursor from the previous page. |
| `LIMIT` | Optional page item limit. |
| `MAX_BYTES` | Optional serialized response limit. |

The command revalidates the manifest, hand-back, assignment digests, active
generation, source snapshot, and verification bindings. Advance through
`complete: true`. Each page returns the manifest-bound `agentType`,
`reasoningEffort`, and `contextTier`; it never supplies a model override. Each
ready item contains an exact `assignmentPath` and compact `dispatchPrompt`.
Record dispatch intent before launching it.

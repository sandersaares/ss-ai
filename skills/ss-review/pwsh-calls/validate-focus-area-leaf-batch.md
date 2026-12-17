# Validate and page a focus-area leaf batch

```text
ss-ai workflow validate-focus-area-leaf-batch --session-state "{{PREPARATION_STATE}}" --batch-manifest-path "{{BATCH_MANIFEST_PATH}}" --skill-root "{{SKILL_ROOT}}" --expected-manifest-sha256 "{{BATCH_MANIFEST_SHA256}}" [--after "{{CURSOR}}"] [--limit "{{LIMIT}}"] [--max-bytes "{{MAX_BYTES}}"]
```

The command revalidates the manifest, assignment digests, active generation,
source snapshot, and verification bindings. Advance through `complete: true`.
Each page returns `manifestSha256` and the manifest-bound `agentType`, `model`,
`reasoningEffort`, and `contextTier`. Each ready item contains an exact
`assignmentPath` and compact `dispatchPrompt`; record dispatch intent before
launching it.

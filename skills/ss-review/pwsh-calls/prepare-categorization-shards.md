# Prepare categorization shards

Run the native command with named arguments only:

```powershell
& $ssAi workflow prepare-categorization-shards `
    --session-state $preparationState `
    --skill-root $skillRoot
```

The response contains immutable assignment paths and constant-size dispatch prompts. Keep chapters from one source file in one assignment, dispatch only the returned paths, and resume paging with the returned `nextAfter` value. The command writes assignment artifacts once and persists one immutable shard manifest for the active skeleton.

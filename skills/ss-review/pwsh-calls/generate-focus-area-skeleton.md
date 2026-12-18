# Generate focus-area skeleton

Run the native command with named arguments only:

```powershell
& $ssAi workflow generate-focus-area-skeleton `
    --preparation-state $preparationState
```

The command reads the finalized source and expansion snapshot, publishes an immutable `skeletons/sk-<digest>.json` artifact, and commits the active skeleton path and SHA-256 digest last in the generation authority record. Retry the command after a crash; identical output reuses the same content-addressed path without replacing it.

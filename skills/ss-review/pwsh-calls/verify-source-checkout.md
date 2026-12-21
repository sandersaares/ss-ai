# Stage 1: verify the coordinator-owned source

Run this only for a source-dependent dispatch that does not use a
phase prepare command, `prepare-writeup-assignments`,
`prepare-adjudicator-assignments`, or `worker-assignment`. Those commands
receive `--expected-commit` and `--expected-generation` directly and perform
verification atomically before claiming work. Run this standalone form at most
once per turn:

```text
ss-ai workflow verify-source --session-state "{{SESSION_STATE}}" [--expected-commit "{{PINNED_COMMIT}}"] [--expected-generation "{{SOURCE_GENERATION}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory containing `review-source.json`. |
| `PINNED_COMMIT` | Current full pinned commit. Omit only when the source kind is not `pinnedCommit`. |
| `SOURCE_GENERATION` | Current positive source generation. Use for every expected dispatch boundary. |

For `kind: "pinnedCommit"`, pass both optional expectations from the durable
coordinator checkpoint. Require a successful result whose `state` is `ready`
and `cleanedUp` is `false`; reject a changed path, commit, or generation instead
of resolving a replacement checkout.

# Stage 2: pass the verified root

Use the returned `sourceRoot` verbatim as `SOURCE_ROOT` in the worker prompt.
Pass `PINNED_COMMIT` and `SOURCE_GENERATION` when present. Workers must inspect
source files exclusively below `SOURCE_ROOT` and must not create or mutate Git
checkout state. If verification fails, stop dependent dispatch and follow
[`error-recovery.md`](../error-recovery.md).

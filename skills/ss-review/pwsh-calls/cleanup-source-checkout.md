# Stage 1: retire the review source

Run this once the review no longer needs source reads:

```text
ss-ai workflow cleanup-source --session-state "{{SESSION_STATE}}"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory that owns `review-source.json`. |

Require a successful JSON result with `state: "cleaned"`, `cleanedUp: true`, and
the unchanged source identity fields. Cleanup removes only a managed detached
worktree created for this review under the external worktree root; externally owned reusable checkouts and
immutable snapshots are retired in the record but not deleted. Never run this
command while paused at a human decision gate or while source-dependent workers
remain active. A later source read in the same session state is invalid.

Use this at normal Phase 9 completion, on a pre-Phase-8 `targetClosed` abort, and
before returning a user-approved Phase 8 abandonment to the proactor. Cleanup is
idempotent only after a successful prior cleanup.

# Stage 2: prune abandoned managed worktrees

Run this only from maintenance work that has no active review tied to the
selected external root:

```text
ss-ai workflow prune-worktrees [--worktree-root "{{WORKTREE_ROOT}}"]
```

| Placeholder | Description |
| --- | --- |
| `WORKTREE_ROOT` | Optional external managed-worktree root. Omit it to use the same platform and environment resolution as `prepare-source`. |

Require a successful JSON result containing `removed`, `skippedLive`, and
`manualCleanupRequired`. The command removes only provably abandoned worktrees
that pass every Git registration, detached-HEAD, authorized-commit, and
clean-tree authority check. Investigate `manualCleanupRequired` paths manually;
never add a force switch or delete their directories recursively.

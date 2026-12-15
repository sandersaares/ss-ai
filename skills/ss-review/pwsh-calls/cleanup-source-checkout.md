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
worktree created for this review; externally owned reusable checkouts and
immutable snapshots are retired in the record but not deleted. Never run this
command while paused at a human decision gate or while source-dependent workers
remain active. A later source read in the same session state is invalid.

Use this at normal Phase 9 completion, on a pre-Phase-8 `targetClosed` abort, and
before returning a user-approved Phase 8 abandonment to the proactor. Cleanup is
idempotent only after a successful prior cleanup.

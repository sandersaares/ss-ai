# Stage 1: prepare the coordinator-owned source

Run this immediately after scope resolution. For a pull request review, run it
after the immutable PR-context capture so the selected reviewed commit is
known. Select exactly one source kind and replace every applicable placeholder:

```text
ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" --kind pinnedCommit --origin-repository-root "{{ORIGIN_REPOSITORY_ROOT}}" --commit "{{PINNED_COMMIT}}" [--base-commit "{{BASE_COMMIT}}"] [--worktree-root "{{WORKTREE_ROOT}}"] [--reuse-existing]
```

```text
ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" --kind workingTreeSnapshot --origin-repository-root "{{ORIGIN_REPOSITORY_ROOT}}" --source-root "{{SOURCE_ROOT}}" --head-commit "{{HEAD_COMMIT}}" [--diff-capture-path "{{DIFF_CAPTURE_PATH}}"]
```

```text
ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" --kind directorySnapshot --source-root "{{SOURCE_ROOT}}"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory that owns `review-source.json`. |
| `ORIGIN_REPOSITORY_ROOT` | Absolute canonical Git checkout or clone from which a pinned source or captured working tree originates. |
| `PINNED_COMMIT` | Full immutable commit selected by the scope. |
| `BASE_COMMIT` | Full immutable base commit for a change review. Pass it for every initial and refreshed pinned change source so reused partial clones prefetch the complete `base..head` diff blobs before unauthenticated workers run. Omit it for existing-state reviews. |
| `SOURCE_ROOT` | Absolute canonical immutable working-tree or directory snapshot. |
| `HEAD_COMMIT` | Full HEAD commit captured with a dirty working-tree snapshot. |
| `DIFF_CAPTURE_PATH` | Absolute immutable diff capture for a working-tree snapshot, when one exists. |
| `WORKTREE_ROOT` | Optional external managed-worktree root. It must equal neither `SESSION_STATE` nor a directory inside it. Omit it to use `SS_AI_WORKTREE_ROOT`, the platform data root, or the configured home data root. |

Add `--reuse-existing` for a clean `ORIGIN_REPOSITORY_ROOT` already at
`PINNED_COMMIT`, including a coordinator-owned proactor clone. Without that
switch, preparation creates a managed detached worktree under the external
worktree root. The returned `sourceRoot` is authoritative; never infer a
worktree path from `SESSION_STATE`. Never add, remove, or check out another
worktree independently.

When creating an external review clone, do not use `--filter=blob:none` or any
other partial-clone filter. A reused user checkout may already be partial;
change reviews therefore pass `--base-commit` so `prepare-source` prefetches
and verifies every blob required by the `base..head` comparison and fails
closed if that cannot be completed. Existing-state reviews omit
`--base-commit` because they do not prepare a diff comparison.

# Stage 2: refresh a pinned source

When a PR freshness pass selects a new reviewed commit, first fetch that commit
into the authoritative `ORIGIN_REPOSITORY_ROOT`:

```text
git -C "{{ORIGIN_REPOSITORY_ROOT}}" fetch origin "{{NEW_COMMIT}}"
```

Require the fetch to succeed. Confirm that all review workers, including nested
and uncertain dispatches, are inactive. Then refresh the existing source
record:

```text
ss-ai workflow prepare-source --session-state "{{SESSION_STATE}}" --kind pinnedCommit --origin-repository-root "{{ORIGIN_REPOSITORY_ROOT}}" --commit "{{NEW_COMMIT}}" --base-commit "{{BASE_COMMIT}}" --refresh [--reuse-existing]
```

| Placeholder | Description |
| --- | --- |
| `NEW_COMMIT` | Newly captured full reviewed commit. |
| `BASE_COMMIT` | The immutable comparison base for a refreshed change review. |

Preserve every historical manifest and assignment. Rebuild the refreshed
scope, inventory, references, and preparation artifacts only in the refreshed
source generation.

# Stage 3: consume the result

Require a successful single JSON result with `schemaVersion: 2`, `kind`,
`sourceRoot`, `originRepositoryRoot`, `pinnedCommit`, `pendingCommit`,
`headCommit`, `diffCapturePath`, `managedWorktree`, `worktreeId`,
`worktreeRoot`, `ownerSessionState`, `generation`, `state`, and `cleanedUp`.
Require `state: "ready"` and `cleanedUp: false`. Persist the returned
`sourceRoot` as `SOURCE_ROOT`, `pinnedCommit` as `PINNED_COMMIT`, and
`generation` as `SOURCE_GENERATION`; retain `review-source.json` and
`originRepositoryRoot` in the coordinator checkpoint. Build source-dependent
artifacts only from the returned `SOURCE_ROOT`.

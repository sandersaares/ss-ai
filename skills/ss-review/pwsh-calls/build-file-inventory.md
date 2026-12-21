# Stage 1: build the complete inventory

Run this command from the verified coordinator-owned review source:

```text
ss-ai workflow build-file-inventory --session-state "{{SESSION_STATE}}" --mode "{{MODE}}" [--base-commit "{{BASE_COMMIT}}"] [--head-commit "{{HEAD_COMMIT}}"] [--include-path "{{INCLUDE_PATH}}"] [--output-path "{{OUTPUT_PATH}}"] [--expected-commit "{{PINNED_COMMIT}}"] [--expected-generation "{{SOURCE_GENERATION}}"] [--replace]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory containing `review-source.json`. |
| `MODE` | `change` for an exact pinned-commit comparison or `existing-state` for all selected files. Existing-state accepts both `pinnedCommit` and `workingTreeSnapshot` sources. |
| `BASE_COMMIT` | Full immutable base commit. Required for a pinned-commit change review; omit for `workingTreeSnapshot` and existing-state reviews. |
| `HEAD_COMMIT` | Full head commit. Omit to use the verified pinned commit. |
| `INCLUDE_PATH` | Optional repeatable relative file or directory beneath the verified source root. |
| `OUTPUT_PATH` | Optional absolute destination; defaults to `file-inventory.json` in session state. |
| `PINNED_COMMIT` | Expected full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Expected source generation. |

Use `--replace` only for explicit freshness regeneration. The command emits one
JSON receipt. Continue only when `status` is `Recorded`; retain its absolute
`path` as `file-inventory.json` and report the count, total bytes, and source
generation. A command error, including an empty selection, blocks dependent
preparation. Do not use change mode with a `workingTreeSnapshot`; use
[`pwsh-calls/write-review-input.md`](write-review-input.md) to retain the pre-computed inventory for the
captured dirty-tree diff instead.

Create the immutable semantic-filter matrix after Phase 1 and before review
initialization:

```text
ss-ai workflow create-review-filter --scope-path "{{SCOPE_PATH}}" --overview-path "{{SESSION_STATE}}/content-overview.md" --inventory-path "{{SESSION_STATE}}/file-inventory.json" --file-groups-path "{{SESSION_STATE}}/file-inventory-grouped.json" --focus-area-directory "{{SESSION_STATE}}/focus-areas" --repository-root "{{SOURCE_ROOT}}" --output-directory "{{SESSION_STATE}}/review-filter" --session-state "{{SESSION_STATE}}" [--context-path "{{CONTEXT_PATH}}"] --include-pre-existing --repository-instructions
```

| Placeholder | Description |
| --- | --- |
| `SCOPE_PATH` | Absolute immutable scope document for this review. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `SOURCE_ROOT` | Verified absolute source root used to interpret repository-relative reviewed paths. |
| `CONTEXT_PATH` | Absolute initial PR capture. Omit only when the review has no PR capture. |

Keep `--include-pre-existing` and `--repository-instructions` only when the
scope authorizes them; omit each unauthorized flag. `--session-state` binds the
focus-area preparation identity to the active verified preparation. A command that manages
focus areas outside managed preparation may omit it.
When a PR capture exists, pass it so the filter and review-work manifests retain its
provider, repository, and PR identity independently of scope prose.

The command creates `review-filter/manifest.json`, `group-queue.json`,
`focus-area-catalog.md`, generated `decisions/decision-NNNN.json` targets, and
immutable input copies. It returns `manifestPath`, `queuePath`, `catalogPath`,
`decisionsDirectory`, `sealedDecisionsPath`, `groupCount`, `focusAreaCount`,
`fileCount`. Treat the whole output directory as
immutable workflow state. On failure, apply
[error recovery](../error-recovery.md) and do not claim or dispatch filter work.

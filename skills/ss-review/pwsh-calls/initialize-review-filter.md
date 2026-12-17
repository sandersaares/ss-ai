Create the immutable semantic-filter matrix after Phase 1 and before review
initialization:

```text
ss-ai workflow create-review-filter --scope-path "{{SCOPE_PATH}}" --overview-path "{{SESSION_STATE}}/content-overview.md" --inventory-path "{{SESSION_STATE}}/file-inventory.json" --file-groups-path "{{SESSION_STATE}}/file-inventory-grouped.json" --repository-root "{{SOURCE_ROOT}}" --output-directory "{{SESSION_STATE}}/review-filter" --session-state "{{SESSION_STATE}}" [--focus-area-directory "{{FOCUS_AREA_DIRECTORY}}"] [--context-path "{{CONTEXT_PATH}}"] --include-pre-existing --repository-instructions
```

| Placeholder | Description |
| --- | --- |
| `SCOPE_PATH` | Absolute immutable scope document for this review. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `SOURCE_ROOT` | Verified absolute source root used to interpret repository-relative reviewed paths. |
| `FOCUS_AREA_DIRECTORY` | Optional active `focusAreaDirectory` returned by publication or cache restore. Omit it when `SESSION_STATE` owns a managed publication. |
| `CONTEXT_PATH` | Absolute initial PR capture. Omit only when the review has no PR capture. |

Keep `--include-pre-existing` and `--repository-instructions` only when the
scope authorizes them; omit each unauthorized flag. `--session-state` binds the
focus-area preparation identity to the active immutable publication. Never infer a
managed directory from a path under `<SESSION_STATE>/fa/`. A command that uses a
standalone focus-area copy outside managed preparation still supplies
`--session-state` and uses `--focus-area-directory` for the standalone copy.
When a PR capture exists, pass it so the filter and review-work manifests retain its
provider, repository, and PR identity independently of scope prose.

The command creates `review-filter/manifest.json`, `group-queue.json`,
`focus-area-catalog.md`, generated `decisions/decision-NNNN.json` targets, and
immutable input copies. It returns `manifestPath`, `queuePath`, `catalogPath`,
`decisionsDirectory`, `sealedDecisionsPath`, `groupCount`, `focusAreaCount`,
`fileCount`. Treat the whole output directory as
immutable workflow state. On failure, apply
[error recovery](../error-recovery.md) and do not claim or dispatch filter work.

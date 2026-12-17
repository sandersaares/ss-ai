```text
ss-ai workflow snapshot-instructions --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--user-instructions-only] [--repository-root "{{SOURCE_ROOT}}"] [--repository-instruction "{{REPOSITORY_INSTRUCTION}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute directory containing this review's artifacts. |
| `SOURCE_ROOT` | Verified absolute root of the reviewed source. Omit the `--repository-root` option unless repository instructions are authorized and selected. |
| `REPOSITORY_INSTRUCTION` | Selected repository-relative instruction path. Repeat this option for every selected path. Omit it together with `--repository-root` when no repository instructions are selected. |
| `user-instructions-only` | Optional mode for configured user sources only. It omits built-in and repository sources and conflicts with both repository options. |

The command writes one immutable source tree under
`{{SESSION_STATE}}/is/<revisionId>/`, persists
`{{SESSION_STATE}}/instruction-source-snapshot.json` v2, and commits the source
identity last. It emits one JSON object with `schemaVersion: 2`, `snapshotPath`,
`snapshotIdentity`, `revisionId`, `sourceRelativeDir`, `sourceDirectory`,
`sourceDigest`, `mode`, `externalFileCount`, `repositoryFileCount`, and `roots`. Each root has its original absolute `path`,
snapshot-relative `prefix`, and `fileCount`. When repository instructions are
selected, `repositoryRoot` provides the same mapping for their root and prefix.
Retain `snapshotPath` in the checkpoint. Consumers read this durable record for
reference expansion and learning instead of retaining an inline root map or
recovering command stdout after compaction. The command persists the mappings
with the snapshot identity in `SESSION_STATE`, including the optional
`repositoryRoot`, so a later `worker-assignment --phase focusAreasStage2`
binds its initial assignment to the exact source tree. Cache restore infers the active
`snapshotIdentity` from `SESSION_STATE`.
`prefix/relative-path` resolves to `path/relative-path`
in the original instruction tree. On failure, apply the error recovery policy;
do not continue using an old snapshot as if discovery succeeded.

An `externalFileCount` of zero is a successful verified snapshot in
`--user-instructions-only` mode. Consumers such as `ss-autoreapprove` recognize
that snapshot as an empty focus-area set and skip cache restore and generation.

Use the common rules in [`workflow-data.md`](../workflow-data.md) and the merge-approval contract in
[`data-guides/audit.md`](../data-guides/audit.md). After a direct human decision:

```text
ss-ai workflow audit-set-merge-approval --path "{{SESSION_STATE}}/merge-approval.json" --context-path "{{CONTEXT_PATH}}" {{APPROVE_FLAG}}
```

When freshness revalidation leaves `auditFindingIds` empty and the source commit
moved, carry an existing approval without asking the user again. Record all
findings needing renewed audit before checking that list. A nonempty list
requires a fresh human merge decision instead.

```text
ss-ai workflow audit-set-merge-approval --path "{{SESSION_STATE}}/merge-approval.json" --context-path "{{CONTEXT_PATH}}" --carry-forward --previous-context-path "{{PREVIOUS_CONTEXT_PATH}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute session-state directory. |
| `CONTEXT_PATH` | Capture being audited, or refreshed capture for carry-forward. |
| `APPROVE_FLAG` | `--approve` only for an explicit human merge approval; omit it for findings-only approval. |
| `PREVIOUS_CONTEXT_PATH` | Capture to which the existing decision is bound. |

Success emits `status: "Recorded"` or `NoApproval`, plus `sourceCommit`.
`NoApproval` means carry-forward found no true approval; preserve the absence of
approval rather than asking again solely because the PR moved. If the source
commit is unchanged and no new audit is required, leave the existing record
unchanged. On error apply [error recovery](../error-recovery.md) and resolve the inconsistent state; do not supply a
publication flag manually.

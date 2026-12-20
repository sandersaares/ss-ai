Poll the next finding requiring policy classification without consuming workflow
state:

```powershell
ss-ai workflow audit-poll-classification --artifact-path "{{FINDINGS_PATH}}" --decisions-path "{{DECISIONS_PATH}}"
```

Placeholders to replace:

| Placeholder | Description |
| --- | --- |
| `FINDINGS_PATH` | Absolute consolidated findings artifact path. |
| `DECISIONS_PATH` | Absolute audit decision journal path. |

Use `isComplete`, `remainingCount`, `finding`, and `auditFindingIds` from the
returned JSON. If the response is large, read the reported spill file through
`ss-ai read-spill`.

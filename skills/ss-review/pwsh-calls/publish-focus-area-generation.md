```text
ss-ai workflow publish-focus-area-generation --session-state "{{SESSION_STATE}}"
```

| Placeholder | Value |
| --- | --- |
| `SESSION_STATE` | Absolute review session directory used to begin generation. |

The command infers the active generation ID from `SESSION_STATE`.
Success returns `status: "Published"`, `generationId`, and the committed
`focusAreaDirectory`, `categoriesPath`, `rawDirectory`, `sourceDirectory`, and
`revisionId`. Preserve these receipt paths exactly; they identify one immutable
`fa/p-<8-hex>/` publication. Continue with real-session artifact validation
and cache storage. On failure, stop; ignore uncommitted `a-` and `p-`
directories and do not reuse another generation's receipt.

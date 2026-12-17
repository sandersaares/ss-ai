```text
ss-ai workflow restore-focus-area-cache --session-state "{{SESSION_STATE}}" --input-directory "{{SOURCE_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" --recipe-path "{{SKILL_ROOT}}/prepare-focus-areas.md" --cache-directory "{{CACHE_DIRECTORY}}" --generator-profile "gpt-6.1-terra" --freshness-days 7
```

| Placeholder | Value |
| --- | --- |
| `SKILL_ROOT` | Absolute skill directory. |
| `SESSION_STATE` | Absolute review session directory with a source snapshot. |
| `SOURCE_DIRECTORY` | `sourceDirectory` returned by this invocation's instruction snapshot. |
| `CACHE_DIRECTORY` | Absolute path to `.copilot/cache/ss-review/focus-areas/v1` under the current user's home directory. |

The profile identifies the final scope verifier and freshness forces reference refresh; see
`docs/implementation.md`, "Cache inputs", and `prepare-focus-areas.md`, Stage 1.

The command infers the active snapshot identity from `SESSION_STATE` and persists
the resolved cache options and preparation identity for subsequent generation,
validation, and cache-save commands. Read `status`, `reason`, and
`userInstructionFileCount` from the JSON result, and retain
`preparationIdentity` for the downstream Stage 2 handoff.

A hit also returns the committed `focusAreaDirectory`, `categoriesPath`,
`rawDirectory`, `sourceDirectory`, and `revisionId` from its immutable
`fa/c-<8-hex>/` restore directory. Preserve these receipt paths and do not
infer a session-local focus-area directory.

A miss unlocks generation only after the command durably writes
`focus-area-cache-diagnostics.json`. A `ValidationFailed` invalidation also
unlocks generation only after that transition and its diagnostics are durably
written. A pending restore or any unconfirmed transition does not authorize
generation.

```text
ss-ai workflow approved build --path "{{SESSION_STATE}}/findings.json" --decisions-path "{{SESSION_STATE}}/audit-decisions.json" --output-path "{{SESSION_STATE}}/approved-findings.json" --context-path "{{CONTEXT_PATH}}" [--repository-path "{{REPOSITORY_PATH}}"]
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SKILL_ROOT` | Directory containing the active `SKILL.md`. |
| `SESSION_STATE` | Session state directory for this review. |
| `CONTEXT_PATH` | Absolute path to the latest capture whose evidence has completed revalidation. |
| `REPOSITORY_PATH` | Local clone holding the reviewed commits. Supply only for pull request publication. |

Keep `--context-path` pointed at the full refreshed capture for every destination
so source and follow-up validation uses complete evidence. Add
`--repository-path` only when the selected destination is the pull request; it
enables diff-anchor filtering for new comments while the native builder keeps
captured-thread follow-ups without requiring a current changed-file anchor.
Omit it for tracker and Markdown delivery so approved findings outside the
current diff remain in the approved set. Any agent investigation of a reported
target or metadata value uses `query-pr-context.md`, never a direct capture read
or a query result substituted for this input. Handle the validation summary and
PR-only excluded anchors as phase 7 describes; report errors before continuing
to publication.

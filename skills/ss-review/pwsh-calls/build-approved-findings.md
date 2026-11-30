```text
ss-ai workflow approved build --path "{{SESSION_STATE}}/findings.json" --decisions-path "{{SESSION_STATE}}/audit-decisions.json" --output-path "{{SESSION_STATE}}/approved-findings.json" --context-path "{{CONTEXT_PATH}}" --repository-path "{{REPOSITORY_PATH}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SKILL_ROOT` | Directory containing the active `SKILL.md`. |
| `SESSION_STATE` | Session state directory for this review. |
| `CONTEXT_PATH` | Absolute path to the capture presented for audit, when reviewing a pull request. |
| `REPOSITORY_PATH` | Local review clone holding the commits named by the audited capture. |

When the selected destination is the pull request, supply both `--context-path`
and `--repository-path` to bind this approved set to the audited evidence and
validate anchors against the reviewed diff. Use the existing review clone,
including when the audited capture comes from the pre-audit refresh or a return
to audit after revalidation. For tracker or Markdown destinations, omit both
parameters even when a pull request supplied context to the review; those
destinations must retain the complete approved set rather than filter valid
non-diff anchors. The command rejects undecided findings and emits approval
diagnostics; resolve errors before continuing. Before PR publication, handle
excluded anchors as phase 7 describes by faithful re-anchoring or by returning
to phase 6 to select a non-PR destination for the complete review. Phase 7
rebuilds a PR destination against the latest checked capture after final
revalidation.

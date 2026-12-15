# Stage 1: validate the approved learning plan

```text
ss-ai workflow validate-learning-plan --path "{{APPROVED_PLAN_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `APPROVED_PLAN_PATH` | Absolute `approved-learning-plan.json` v1 path. |

Run this command after the user approves proposals and before any repository
edit or application worker dispatch. Stop on digest, path-containment,
authority, or unknown-field errors. Pass only the validated plan path to the
learning application worker and replacements. Any substantive subsequent
change requires a fresh user approval cycle and a new validated plan.

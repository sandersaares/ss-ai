# Stage 1: validate the approved learning plan

[`../schemas/learning-workflow.schema.json`](../schemas/learning-workflow.schema.json)
defines the complete v1 approval plan under
`#/$defs/approvedLearningPlan`. Use the digests returned while validating the
proposal document.

```text
ss-ai workflow validate-learning-plan --path "{{APPROVED_PLAN_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `APPROVED_PLAN_PATH` | Absolute `approved-learning-plan.json` v1 path. |

Complete example:

<!-- contract: schemas/learning-workflow.schema.json#/$defs/approvedLearningPlan -->
```json
{
  "schemaVersion": 1,
  "proposalsPath": "C:\\reviews\\review-001\\learning-proposals.json",
  "proposalsSha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
  "approved": [
    {
      "proposalId": "skill-review-instructions",
      "proposalSha256": "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
      "targetRepository": "C:\\src\\ss-ai",
      "targetFilePath": "C:\\src\\ss-ai\\skills\\ss-review\\data-guides\\review-coverage.md",
      "approvedEdit": "Require every chapter handoff to retain complete source provenance.",
      "userAdjusted": false,
      "userAdjustmentSummary": null
    }
  ]
}
```

Run this command after the user approves proposals and before any repository
edit or application worker dispatch. Stop on digest, path-containment,
authority, or unknown-field errors. Pass only the validated plan path to the
learning application worker and replacements. Any substantive subsequent
change requires a fresh user approval cycle and a new validated plan.

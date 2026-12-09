```text
ss-ai workflow enqueue-writeup --queue-path "{{FILE_GROUP_QUEUE}}" --artifact-path "{{ARTIFACT_PATH}}" --group-id "{{GROUP_ID}}" --assessment-path "{{ASSESSMENT_PATH}}" {{WRITEUP_ID_ARGUMENT}}
```

| Placeholder | Description |
| --- | --- |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `ARTIFACT_PATH` | Absolute reviewer finding-artifact path. |
| `GROUP_ID` | Completed group that owns the repaired or clarified assessment. |
| `ASSESSMENT_PATH` | UTF-8 file containing the nonblank free-form assessment text. |
| `WRITEUP_ID_ARGUMENT` | For clarification, `--writeup-id "{{WRITEUP_ID}}"`; omit it to enqueue a new completed-group repair. |

Without `--writeup-id`, use this command when targeted reassessment of a
completed group detects another finding. An identical `(groupId, assessment)`
retry returns the existing durable repair writeup. With `--writeup-id`, use it
only to replace the assessment for a still-pending writeup after the detection
reviewer answers an evidence question. A materialized writeup cannot be
clarified. The JSON result names the durable `writeupId`, group, status, and
finding identifier. Dispatch a fresh `ss-review-writeup` task after either
operation.

```text
ss-ai workflow fail-review-worker --queue-path "{{FILE_GROUP_QUEUE}}" --claims-path "{{FOCUS_AREA_QUEUE}}" --reviewer-id "{{REVIEWER_ID}}" --reason-path "{{FAILURE_REASON_PATH}}" --attempt-key "{{ATTEMPT_NAME}}"
```

| Placeholder | Value |
| --- | --- |
| `FILE_GROUP_QUEUE` | Failed worker's private journal from the manifest. |
| `FOCUS_AREA_QUEUE` | Authoritative coordinator queue that owns the reviewer's current attempt claim. |
| `REVIEWER_ID` | Stable reviewer identity whose claim owns the private journal. |
| `FAILURE_REASON_PATH` | Absolute UTF-8 file containing the concrete worker or runtime failure. Write it with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file); never inline the reason. |
| `ATTEMPT_NAME` | Exact runtime attempt name from the worker assignment. |

The orchestrator runs this after confirming that a failed worker has stopped.
It preserves findings, claims, assessments, and completed groups. Identical
retries do not rewrite the journal. Success emits `status: "Failed"`, `queuePath`,
and `reason`. Replacement dispatch uses the ordinary resume commands; validated
resume clears the failure marker, but never the retained work.

On a missing or malformed journal, stop and report the inconsistent state.
Do not create a successful empty result or reset state to record the failure.

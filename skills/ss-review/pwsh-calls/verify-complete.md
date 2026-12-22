# Stage 1: verify terminal completion

For ordinary delivery:

```text
ss-ai workflow verify-complete --session-state "{{SESSION_STATE}}" --mode ordinary --expected-state "{{EXPECTED_STATE}}" [--destination "{{DESTINATION}}"] [--combined-report-path "{{COMBINED_REPORT_PATH}}"] [--pause-reason "{{PAUSE_REASON}}"]
```

For self-review:

```text
ss-ai workflow verify-complete --session-state "{{SESSION_STATE}}" --mode self-review --expected-state "{{EXPECTED_STATE}}" [--combined-report-path "{{COMBINED_REPORT_PATH}}"] [--pause-reason "{{PAUSE_REASON}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory. |
| `EXPECTED_STATE` | `completed`, `paused`, or `escalated`. |
| `DESTINATION` | `pull-request`, `tracker`, `markdown`, or `nothing-to-publish` for completed ordinary reviews. |
| `COMBINED_REPORT_PATH` | Required absolute report path for self-review completion or Markdown delivery. |
| `PAUSE_REASON` | Required nonblank reason for `paused` or `escalated`; omit for completion. |

Run this after [`cleanup-source-checkout.md`](cleanup-source-checkout.md) at the applicable terminal point.
Claim completion only when it returns `verified: true`, `state:
"completed"`, and no `incompletePhases`. For a documented human gate, use the
matching paused state and reason instead of pretending the run completed.
An incomplete-phase diagnostic sends the workflow back to the named phase;
it is not a summary the orchestrator may publish as completion.

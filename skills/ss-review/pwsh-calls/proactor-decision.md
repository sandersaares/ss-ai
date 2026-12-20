# Stage 1: prepare the delegated user question

```text
ss-ai workflow prepare-pending-question --handoff-path "{{HANDOFF_PATH}}" --presentation-path "{{PRESENTATION_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `HANDOFF_PATH` | Absolute native proactor handoff path supplied by the caller. |
| `PRESENTATION_PATH` | Exact Markdown presentation directly under the review-state directory, containing all context, the question, and any suggested options. |

Require the receipt and return `pendingQuestionPath`, `requestId`, `cycleId`,
and `presentationSha256` to the caller with the presentation path. Do not
hand-author or revalidate `pending-question.json`.

# Stage 2: record the caller's direct answer

```text
ss-ai workflow consume-pending-question --pending-question-path "{{PENDING_QUESTION_PATH}}" --request-id "{{REQUEST_ID}}" --cycle-id "{{CYCLE_ID}}" --presentation-sha256 "{{PRESENTATION_SHA256}}" --answer-file "{{ANSWER_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `ANSWER_PATH` | UTF-8 file containing only the user's direct unmodified answer. |
| `PENDING_QUESTION_PATH` | Absolute path returned in Stage 1. |
| `REQUEST_ID` | Fresh request identity returned in Stage 1. |
| `CYCLE_ID` | Cycle identity returned in Stage 1. |
| `PRESENTATION_SHA256` | Presentation digest returned in Stage 1. |

Require the receipt and consume its exact `answer`. On interruption, call
`retire-pending-question` with the same correlation values before preparing a
fresh question.

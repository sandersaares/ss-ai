# Stage 1: prepare the delegated user prompt

```text
ss-ai workflow prepare-proactor-prompt --handoff-path "{{HANDOFF_PATH}}" --decision-id "{{DECISION_ID}}" --stage "{{STAGE}}" --presentation-path "{{PRESENTATION_PATH}}" --question "{{QUESTION}}" {{CHOICE_ARGUMENTS}} {{OPTIONAL_FREEFORM_ARGUMENT}} [--output-path "{{PENDING_PROMPT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `HANDOFF_PATH` | Absolute native proactor handoff path supplied by the caller. |
| `DECISION_ID` | Fresh safe decision identifier. |
| `STAGE` | Current review stage requesting the user decision. |
| `PRESENTATION_PATH` | Exact presentation path under the review state's `proactor-decisions` directory. |
| `QUESTION` | Exact user-facing question. |
| `CHOICE_ARGUMENTS` | Zero or more `--choice <text>` arguments in the required order. |
| `OPTIONAL_FREEFORM_ARGUMENT` | `--allow-freeform` only when the gate permits a free-form answer. |
| `PENDING_PROMPT_PATH` | Optional canonical prompt path returned by the command when omitted. |

Require the receipt and return its `promptPath` to the caller with the
presentation path. Do not hand-author or revalidate `proactor-user-prompt`.

# Stage 2: record the caller's direct answer

```text
ss-ai workflow record-proactor-response --prompt-path "{{PENDING_PROMPT_PATH}}" --answer-file "{{ANSWER_PATH}}" [--output-path "{{PROMPT_RESPONSE_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `ANSWER_PATH` | UTF-8 file containing only the user's direct unmodified answer. |
| `PENDING_PROMPT_PATH` | Absolute prompt path materialized in Stage 1. |
| `PROMPT_RESPONSE_PATH` | Optional canonical response destination returned by the command when omitted. |

Require the receipt, parse the native response artifact directly, and consume
its exact `answer`. Never reconstruct an answer from relay prose and never call
`validate-workflow-input` for this deterministic envelope.

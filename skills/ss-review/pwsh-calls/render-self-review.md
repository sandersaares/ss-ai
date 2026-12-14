```text
ss-ai workflow prepare-markdown --path "{{SESSION_STATE}}/findings.json" --decisions-path "{{SESSION_STATE}}/audit-decisions.json" --output-directory "{{SESSION_STATE}}/self-review-rendered" --destination tracker --combined-path "{{SESSION_STATE}}/self-review-findings.md"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Absolute session state directory for this review. |

The command emits JSON containing `combinedPath` and `findings`, whose entries contain `findingId` and absolute `path`. Retain these exact paths for in-session delivery. Omitting `--finding-id` deliberately renders every current finding, including those requiring audit. The input is the consolidated `findings.json`, never `approved-findings.json`. For findings to render, pass the completed phase 5 policy-classification journal (`audit-decisions.json`) through `--decisions-path`. It must cover the whole artifact and drives the warning for `needs-audit` findings; `--finding-id` filtering does not relax that journal requirement. `--decisions-path` prepends `Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.` at the start of every non-autoapproved (`needs-audit`) finding's prose in both the individual files and the combined report. The `tracker` format preserves each finding's primary source location in standalone Markdown; it selects formatting only and does not file tracker items. Omit `--context-path` to render locally without a PR capture, remote calls, human audit verdicts, or report-tool dependencies. A zero-findings artifact remains the exception: rendering accepts a missing journal because there are no findings to classify.

An empty findings artifact still produces the combined report and an empty `findings` list. Treat command errors as delivery failures, not an empty review; apply the self-review error rules before continuing.

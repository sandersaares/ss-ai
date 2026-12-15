# Stage 1: validate a file-backed workflow input

```text
ss-ai workflow validate-workflow-input --kind "{{KIND}}" --path "{{INPUT_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `KIND` | Exact native kind: `merge-cluster-outcome`, `comment-authorship-batch`, or `revalidation-selection` for this review skill. |
| `INPUT_PATH` | Absolute path to the strict v1 JSON input or outcome file. |

The command returns `valid: true` with the kind-specific validation result.
Run it before consuming or appending a delegated outcome or selection. Stop on
any error; do not coerce unknown fields, rebuild the selection in the prompt,
or treat a prose worker response as the validated file.

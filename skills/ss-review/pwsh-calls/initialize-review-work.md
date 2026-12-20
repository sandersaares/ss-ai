# Initialize review work

```powershell
ss-ai workflow create-review-work --filter-manifest-path "{{FILTER_MANIFEST_PATH}}" --output-directory "{{REVIEW_WORK_DIRECTORY}}" --artifact-directory "{{ARTIFACT_DIRECTORY}}" [--max-groups-per-reviewer "{{MAX_GROUPS}}"]
```

The command emits immutable reviewer inputs and private output directories. It
does not create shared queue journals.
Use this fallback for a `workingTreeSnapshot` change review when its pre-captured
diff cannot be converted safely into a native pinned-commit comparison. This
applies to dirty Git working trees as well as non-Git working-tree captures.
Ordinary existing-state inventories and all grouped inventories come from the
native commands, not LLM-authored drafts.

```text
ss-ai workflow set-review-input --kind inventory --input-path "{{INPUT_PATH}}" --path "{{OUTPUT_PATH}}"
```

| Placeholder | Value |
| --- | --- |
| `INPUT_PATH` | Absolute pre-computed inventory draft path using the native inventory schema. |
| `OUTPUT_PATH` | Absolute `file-inventory.json` destination. Never an immutable work snapshot. |

Use `--replace` only when the workflow explicitly regenerates preparation inputs
for freshness. Success emits `status: "Recorded"`, `path`, and `count`. Repair
invalid drafts before any dependent worker reads them; never manufacture missing
metadata or reset an active work snapshot.

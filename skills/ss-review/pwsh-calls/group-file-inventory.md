# Stage 1: group the complete inventory

```text
ss-ai workflow group-file-inventory --inventory-path "{{INVENTORY_PATH}}" [--output-path "{{OUTPUT_PATH}}"] [--replace]
```

| Placeholder | Description |
| --- | --- |
| `INVENTORY_PATH` | Absolute native `file-inventory.json` path. |
| `OUTPUT_PATH` | Optional absolute destination; defaults to the sibling `file-inventory-grouped.json`. |

The native operation groups related files deterministically in directory order,
preserves inventory records exactly once, and applies the review file-count and
byte ceilings. It retains an oversized file as a singleton. Use `--replace`
only for explicit freshness regeneration.

Continue only when the command returns `status: "Recorded"`. Retain its `path`
and verify the returned group, file, and total-byte counts. The orchestrator
does not ask an LLM worker to author or regroup this file.

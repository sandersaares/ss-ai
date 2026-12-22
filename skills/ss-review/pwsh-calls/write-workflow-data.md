Read [`workflow-data.md`](../workflow-data.md) for the common rules and [`data-guides/finding-plans.md`](../data-guides/finding-plans.md)
for the selected plan contract.

For a complete multi-item draft, prefer one validate-before-publish call:

```text
ss-ai workflow plan-write --kind "{{KIND}}" --path "{{PLAN_PATH}}" --draft-path "{{DRAFT_PATH}}" --shard-manifest-path "{{SHARD_MANIFEST_PATH}}" --shard-id "{{SHARD_ID}}"
```

Use the two shard arguments only when writing a Phase 5 staged decisions plan.
For non-shard plans, omit the two shard arguments. The draft must contain the
complete selected plan envelope. A Phase 5
worker's shard decision draft contains `decisions`; every item has a trimmed,
non-empty `reason` and omits `recordedUtc`.

Create or update `DRAFT_PATH` with `create` or `apply_patch`. Never use shell
file I/O for the draft. If `plan-write` reports validation errors, it leaves
`PLAN_PATH` untouched; repair the draft and retry in the same context.

Placeholders to replace:

| Placeholder | Description |
| --- | --- |
| `KIND` | Plan kind from [`data-guides/finding-plans.md`](../data-guides/finding-plans.md). Use `decisions` for Phase 5. |
| `PLAN_PATH` | Absolute destination of the validated plan. For Phase 5, use the assignment's exact `outputPath`. |
| `DRAFT_PATH` | Absolute sibling path containing the complete draft envelope. It must differ from `PLAN_PATH`. |
| `SHARD_MANIFEST_PATH` | Absolute Phase 5 shard manifest path; omit for non-shard plans. |
| `SHARD_ID` | Assigned shard identifier; omit for non-shard plans. |

For incremental workflows, initialize a plan once:

```text
ss-ai workflow plan-initialize --kind "{{KIND}}" --path "{{PLAN_PATH}}"
```

Append each schema-defined draft, including drafts returned by workers:

```text
ss-ai workflow plan-append --kind "{{KIND}}" --path "{{PLAN_PATH}}" --item-path "{{ITEM_PATH}}"
```

| Placeholder | Value |
| --- | --- |
| `KIND` | Plan kind from [`data-guides/finding-plans.md`](../data-guides/finding-plans.md), such as `mergePlan`, `mergeCandidates`, `updates`, or `removals`. |
| `PLAN_PATH` | Absolute path to the persisted plan. |
| `ITEM_PATH` | Absolute path to one item draft following the kind's schema. |

To correct a recorded item, use the append command with
`--replace-index {{ITEM_INDEX}}`, where `ITEM_INDEX` is the item's zero-based index
in the named array. This validates the replacement and preserves all other items.

| Placeholder | Description |
| --- | --- |
| `KIND` | Plan kind from [`data-guides/finding-plans.md`](../data-guides/finding-plans.md). |
| `PLAN_PATH` | Absolute path to the persisted plan. |
| `ITEM_PATH` | Absolute path to one item draft following the kind's schema. |
| `ITEM_INDEX` | Zero-based index to replace when correcting an accepted incremental item. |

Every successful write emits `status`, `path`, and `kind`; `plan-write` also
emits `itemCount`. On error, repair the draft; do not
manually mutate the plan or overwrite an existing plan by reinitializing it.

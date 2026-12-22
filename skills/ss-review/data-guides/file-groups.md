# Inventory and file-group data

Paths in this guide are relative to the skill root.

The native `build-file-inventory` command owns the `inventory` schema: a
nonempty array of records containing exactly `path`,
`sizeBytes`, and `change`. Paths are absolute; sizes are nonnegative integers.
Changes are `new`, `modified`, or `deleted`. Deleted files retain their
pre-change size and path; renames have a deleted old entry and a new entry.

The native `group-file-inventory` command owns the `fileGroups` schema: a
nonempty array of objects containing exactly
`groupId` and `files`. Group identifiers are unique, nonempty strings of letters,
digits, dashes, and underscores. Each `files` array is nonempty and contains
original inventory records, preserving their paths, sizes, and change kinds.
Both schemas are arrays, without a versioned object envelope.

Build and publish the inventory with [`pwsh-calls/build-file-inventory.md`](../pwsh-calls/build-file-inventory.md), then
publish its grouped form with [`pwsh-calls/group-file-inventory.md`](../pwsh-calls/group-file-inventory.md). These
commands write atomically, validate exact coverage and metadata, and refuse
accidental replacement. Selection comes from the immutable scope; grouping is
deterministic and is not an LLM worker task.

Include every inventory entry exactly once across groups. The native grouper
uses directory order, no more than 20 files per group, and no more than 100,000
bytes for a multi-file group. A single oversized file remains a singleton.
Never filter the inventory by predicted review relevance.

Use [`pwsh-calls/write-review-input.md`](../pwsh-calls/write-review-input.md) to supply a pre-computed inventory for
any `workingTreeSnapshot` change review, including a dirty Git working tree,
because native change inventory generation compares pinned commits and would
otherwise omit uncommitted changes. Existing-state inventories come from the
native builder for both pinned and snapshot sources.

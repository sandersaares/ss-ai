Append a validated one-chapter draft or worker map:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation append --input-path "{{INPUT_PATH}}"
```

Use `--operation replace` with the same arguments to apply corrected drafts for
existing chapter IDs. When a corrected chapter absorbs another chapter, repeat
`--remove-chapter-id` for every redundant chapter:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation replace --input-path "{{INPUT_PATH}}" --remove-chapter-id "{{CHAPTER_ID}}"
```

The transaction removes redundant chapters before replacing retained chapters,
which permits adjacent chapters to merge without temporary overlap. Remove a
chapter without a replacement contribution with:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation remove --chapter-id "{{CHAPTER_ID}}"
```

`--chapter-id` is repeatable and valid only for `remove`; `--remove-chapter-id`
is repeatable and valid only for `replace`. The command rejects unknown,
duplicate, invalid, or replacement-conflicting identities without changing the
map. It does not create a missing map directory for removal and rejects removal
of the last chapter. Regroup a category without rewriting its chapter
metadata:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation regroup --category-id "{{CATEGORY_ID}}" --new-category-id "{{NEW_CATEGORY_ID}}" --title-path "{{TITLE_PATH}}"
```

| Placeholder | Value |
| --- | --- |
| `PREPARATION_STATE` | Generation-specific `sessionState` returned by begin. |
| `MAP_PATH` | Absolute destination map path within the preparation directory; Append creates it if absent. |
| `INPUT_PATH` | Absolute valid map draft in the preparation directory to append. |
| `CHAPTER_ID` | Existing chapter to remove. |
| `CATEGORY_ID` | Existing category to move. |
| `NEW_CATEGORY_ID` | Destination category, existing or new. |
| `TITLE_PATH` | Absolute UTF-8 file containing the destination category title. Write it with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file); never inline the title. |

Success emits `status: "Recorded"`, `categoryCount`, and `chapterCount`. Repair
conflicting drafts on failure; do not invent merge scripts or patch persisted maps.

Record an explicitly verified empty outcome only after expansion is complete
and `instruction-set-raw/` has zero remaining non-blank lines:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation empty
```

The command writes a paired empty `categories` and `chapters` map and emits
both counts as zero. Do not pass `--input-path`, category arguments, or a title
for this operation. A degraded, pending, missing, or otherwise failed
generation is not an empty outcome.

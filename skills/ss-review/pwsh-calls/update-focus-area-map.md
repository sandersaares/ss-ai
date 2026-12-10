Append a validated one-chapter draft or worker map:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation append --input-path "{{INPUT_PATH}}"
```

Use `--operation replace` with the same arguments to apply corrected drafts for
existing chapter IDs. Regroup a category without rewriting its chapter metadata:

```text
ss-ai workflow update-focus-area-map --session-state "{{PREPARATION_STATE}}" --path "{{MAP_PATH}}" --operation regroup --category-id "{{CATEGORY_ID}}" --new-category-id "{{NEW_CATEGORY_ID}}" --title-path "{{TITLE_PATH}}"
```

| Placeholder | Value |
| --- | --- |
| `PREPARATION_STATE` | Generation-specific `sessionState` returned by begin. |
| `MAP_PATH` | Absolute destination map path within the preparation directory; Append creates it if absent. |
| `INPUT_PATH` | Absolute valid map draft in the preparation directory to append. |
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

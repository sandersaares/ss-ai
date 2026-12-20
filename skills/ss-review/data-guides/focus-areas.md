# Focus-area grouping data

`focus-area-index.json` is an immutable summary of direct and imported
instruction sources. Section IDs identify exact source offsets. Link IDs
identify candidate Markdown imports. `targetSectionIds` selects whole
documents or one fragment subtree, never unrelated sibling chapters.

`focus-area-groups.json` is the only worker-authored Phase 1 record:

<!-- contract: schemas/workflow-data.schema.json#/$defs/focusAreaGroups -->
```json
{
  "schemaVersion": 1,
  "normativeLinks": ["l3"],
  "unresolvedNormativeImports": [
    "A prose-only import could not be represented by a link ID."
  ],
  "focusAreas": [
    {
      "id": "rust-errors",
      "title": "Rust errors",
      "sectionIds": ["s4", "s19"],
      "sectionOverrides": [
        {
          "sectionId": "s4",
          "uncertainties": [
            "The inherited path scope remains uncertain for this section."
          ]
        }
      ]
    }
  ],
  "excludedSectionIds": ["s1"]
}
```

The exact envelope fields are `schemaVersion`, `normativeLinks`,
`unresolvedNormativeImports`, `focusAreas`, and `excludedSectionIds`.
Each focus area requires `id`, `title`, and `sectionIds`; `sectionOverrides`
is optional and defaults to an empty array. Each override requires `sectionId`
and may contain `alternativeChain`, `necessaryPathScope`, and `uncertainties`;
`uncertainties` defaults to an empty array. A section-wide uncertainty must
omit both `alternativeChain` and `necessaryPathScope`. If present,
`necessaryPathScope` requires exactly `base` and `include`.
`unresolvedNormativeImports` is an array of strings, not objects or link IDs.

When a path-specific override selects one inherited alternative, encode it as:

<!-- contract: none (illustrative fragment) -->
```json
{
  "sectionId": "s19",
  "alternativeChain": ["l3"],
  "necessaryPathScope": {
    "base": ".",
    "include": ["**/*.rs"]
  },
  "uncertainties": []
}
```

All links not named in `normativeLinks` are informational. Their retrieval
failure does not block complete expansion. A normative link does block complete
expansion when retrieval or fragment selection failed. Truncation in the native
index always blocks complete expansion.

The native publisher validates complete coverage, stable IDs, glob syntax,
exclusion partitioning, and override alternatives. It renders source bodies
verbatim and writes applicability to `catalog.json`.

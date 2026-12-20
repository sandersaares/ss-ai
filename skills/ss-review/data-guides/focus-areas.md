# Focus-area grouping data

`focus-area-index.json` is an immutable summary of direct and imported
instruction sources. Section IDs identify exact source offsets. Link IDs
identify candidate Markdown imports. `targetSectionIds` selects whole
documents or one fragment subtree, never unrelated sibling chapters.

`focus-area-groups.json` is the only worker-authored Phase 1 record:

```json
{
  "schemaVersion": 1,
  "normativeLinks": ["l3"],
  "unresolvedNormativeImports": [],
  "focusAreas": [
    {
      "id": "rust-errors",
      "title": "Rust errors",
      "sectionIds": ["s4", "s19"],
      "sectionOverrides": [
        {
          "sectionId": "s4",
          "alternativeChain": ["l3"],
          "necessaryPathScope": {
            "base": ".",
            "include": ["**/*.rs"]
          },
          "uncertainties": []
        }
      ]
    }
  ],
  "excludedSectionIds": ["s1"]
}
```

All links not named in `normativeLinks` are informational. Their retrieval
failure does not block complete expansion. A normative link does block complete
expansion when retrieval or fragment selection failed. Truncation in the native
index always blocks complete expansion.

The native publisher validates complete coverage, stable IDs, glob syntax,
exclusion partitioning, and override alternatives. It renders source bodies
verbatim and writes applicability to `catalog.json`.

Validate the complete matrix and publish its immutable handoff:

```text
ss-ai workflow validate-review-filter --manifest-path "{{FILTER_MANIFEST_PATH}}" --seal
```

| Placeholder | Description |
| --- | --- |
| `FILTER_MANIFEST_PATH` | Absolute `review-filter/manifest.json`. |

Run this only after the filter-group queue is exhausted and every group has
reported a durable decision. The command verifies the queue, all five input
hashes, the catalog, every focus area, all group membership, and complete
per-focus-area decisions. With `--seal`, it atomically publishes
`sealed-decisions.json` and returns `isValid`, `sealed`,
`sealedDecisionsPath`, `sealedDecisionsSha256`, group and focus-area counts,
`selectedPairCount`, `excludedPairCount`, `zeroMatchGroupIds`,
`zeroMatchFocusAreaIds`, `missingGroupIds`, and `errors`.

If `isValid` is false, recover the named groups or inputs and rerun validation
before creating review work. Never repair a post-seal decision. Repeating the
same sealed validation is valid only when the existing sealed file still
matches. Apply [error recovery](../error-recovery.md) to command failures.

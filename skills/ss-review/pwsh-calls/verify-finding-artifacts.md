```text
ss-ai workflow validate-review-work --artifact-directory "{{SESSION_STATE}}/findings" --manifest-path "{{MANIFEST_PATH}}" --phase "{{PHASE}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` returned by work initialization. The command reads all expected reviewers directly from this immutable coverage record. |
| `PHASE` | `detection` for Phase 2B→2C or `writeups` for Phase 2C→3. |

Use `--phase detection` as the Phase 2B→2C barrier. It validates the published
`review-detection.json` aggregate against the complete reviewer manifest,
including closed reviewer coverage, sealed-filter ownership, and the manifest
digest. Pending writeups may remain pending at this gate.

Use `--phase writeups` (the default) as the Phase 2C→3 barrier. It includes
every detection check and additionally validates `findings-index.json`, the
reviewer finding artifacts, and complete durable writeup materialization.

The JSON result contains `isValid: true`, `phase`, and the validated aggregate.
A nonzero exit blocks the next phase. Repair inconsistent state through the
phase-specific recovery path and never replace the manifest or aggregate with a
list reconstructed from conversation history.

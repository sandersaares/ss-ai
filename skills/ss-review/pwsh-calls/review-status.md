# Read review status

This command is coordinator-only. Workers must never run it.

```powershell
ss-ai workflow review-status --phase "{{PHASE}}" --manifest-path "{{MANIFEST_PATH}}"
```

Valid `--phase` values are `filter`, `detection`, `writeups`, and
`classification`. The `detection` and `writeups` phases always take
`review-work/manifest.json` as `MANIFEST_PATH`; never use
`writeup-manifest.json`.

The read-only result reports completed, missing, and invalid private attempts.
If the response spills to a file, read that spill with the returned `read-spill`
command until `complete` is `true` before checking `allComplete`.

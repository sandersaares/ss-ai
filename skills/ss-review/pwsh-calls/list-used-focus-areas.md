# Stage 1: page used focus-area snapshots

```text
ss-ai workflow list-used-focus-areas --manifest-path "{{MANIFEST_PATH}}" --offset "{{OFFSET}}" --limit "{{LIMIT}}" --max-bytes "{{MAX_BYTES}}" [--expected-manifest-sha256 "{{MANIFEST_SHA256}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `OFFSET` | Zero-based next offset; use zero on the first call. |
| `LIMIT` | Positive maximum entry count for the page. Omit for the native default. |
| `MAX_BYTES` | Page budget from 4096 through 65536. Omit for the native default. |
| `MANIFEST_SHA256` | Digest returned in the first page. Omit only on the first call. |

The response supplies `manifestSha256`, `items`, `nextOffset`, and `complete`.
Open every returned `focusAreaPath` before auto-approval begins. Preserve the
digest and pass it as `--expected-manifest-sha256` on every later call. Advance
with `nextOffset` until `complete: true`. Stop on any digest, manifest, or
missing-snapshot error; do not substitute the live focus-area directory.

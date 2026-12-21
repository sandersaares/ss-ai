# Stage 1: create the classification pass

```powershell
ss-ai workflow audit-prepare-classification-shards --session-state "{{SESSION_STATE}}" --artifact-path "{{FINDINGS_PATH}}" --decisions-path "{{DECISIONS_PATH}}" --manifest-path "{{MANIFEST_PATH}}" --scope-path "{{SCOPE_PATH}}" --output-directory "{{CLASSIFICATION_DIRECTORY}}" [--context-path "{{CONTEXT_PATH}}"] --max-items "{{MAX_ITEMS}}" --max-bytes "{{MAX_BYTES}}"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory. |
| `FINDINGS_PATH` | Absolute consolidated `findings.json`. |
| `DECISIONS_PATH` | Absolute `audit-decisions.json` used to exclude previously classified findings. |
| `MANIFEST_PATH` | Absolute immutable Phase 2 `review-work/manifest.json`. |
| `SCOPE_PATH` | Absolute active immutable review scope. |
| `CONTEXT_PATH` | Optional canonical pull-request capture; omit when none exists. |
| `CLASSIFICATION_DIRECTORY` | Absolute parent for the active-pass record and pass directories. |
| `MAX_ITEMS` | Maximum findings assigned to one shard. |
| `MAX_BYTES` | Maximum serialized shard input size. |

Require a successful result and retain its `activePassPath`, `passId`, and shard
metadata. Read the schema-v3 active-pass record at `activePassPath` and retain
its `manifestPath` and `manifestSha256` for the next command and freshness
checks. This step creates the active pass and shard manifest; it does not
create worker assignments.

# Stage 2: prepare worker assignments

```powershell
ss-ai workflow prepare-classification-shards --manifest-path "{{SHARD_MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--count "{{COUNT}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

| Placeholder | Description |
| --- | --- |
| `SHARD_MANIFEST_PATH` | Exact schema-v3 classification shard manifest returned by Stage 1. |
| `COUNT` | Optional maximum number of ready assignments to return. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `PINNED_COMMIT` | Current full pinned commit when the source is commit-pinned. |
| `SOURCE_GENERATION` | Current verified source generation. |

Dispatch each returned schema-v6 assignment using its opaque `dispatchPrompt`.
After workers finish, use `review-status` and `aggregate-review-phase` with the
same shard manifest. Do not substitute the Stage 1 pass-preparation command for
this assignment-preparation step.
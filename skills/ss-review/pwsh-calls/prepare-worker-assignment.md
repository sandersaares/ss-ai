# Prepare one worker assignment

```powershell
ss-ai workflow worker-assignment --phase "{{PHASE}}" --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" --output-directory "{{ATTEMPT_DIRECTORY}}" [--manifest-path "{{MANIFEST_PATH}}"] [--filter-manifest-path "{{FILTER_MANIFEST_PATH}}"] [--group-id "{{GROUP_ID}}"] [--reviewer-id "{{REVIEWER_ID}}"] [--writeup-id "{{WRITEUP_ID}}"] [--shard-manifest-path "{{SHARD_MANIFEST_PATH}}"] [--shard-id "{{SHARD_ID}}"] [--candidates-path "{{CANDIDATES_PATH}}"] [--cluster-index "{{CLUSTER_INDEX}}"] [--reviewer-directory "{{REVIEWER_DIRECTORY}}"] [--scope-path "{{SCOPE_PATH}}"] [--context-path "{{CONTEXT_PATH}}"] [--include-pre-existing] [--repository-instructions] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}"
```

| Placeholder | Description |
| --- | --- |
| `PHASE` | `references`, `focusAreas`, `overview`, `filter`, `review`, `writeup`, `autoApprove`, or `adjudicate`. |
| `SESSION_STATE` | Absolute existing session-state directory. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill directory. |
| `ATTEMPT_DIRECTORY` | Fresh private attempt directory for this assignment. For `filter`, pass the selected group's `outputDirectory`; native preparation reserves the next `.attempt-<ordinal>-assignment` beneath it. |
| `MANIFEST_PATH` | Required for `review`, `writeup`, and `autoApprove`; identifies the authoritative phase manifest. |
| `FILTER_MANIFEST_PATH` / `GROUP_ID` | Both required for `filter`. |
| `REVIEWER_ID` | Required for `review` and `writeup`. |
| `WRITEUP_ID` | Required for `writeup`. |
| `SHARD_MANIFEST_PATH` / `SHARD_ID` | Both required for `autoApprove`; bind one active classification pass shard. |
| `CANDIDATES_PATH` / `CLUSTER_INDEX` | Both required for `adjudicate`; repeat preparation for additional explicit cluster selections as authorized. |
| `REVIEWER_DIRECTORY` | Directory containing validated reviewer artifacts for `adjudicate`. |
| `SCOPE_PATH` | Required only when the selected phase manifest does not provide the canonical scope. |
| `CONTEXT_PATH` | Optional explicit canonical PR capture. When omitted for manifest-backed review phases, native preparation discovers `pr-context.json` in `SESSION_STATE` when present. `focusAreas` never auto-binds a capture, and `autoApprove` uses only the active shard's bound context. |
| `PINNED_COMMIT` | Current full pinned commit when the source is commit-pinned. |
| `SOURCE_GENERATION` | Current verified source generation. |

Use phase prepare commands for normal dispatch. Use this single-item command only
for an explicit assignment or retry. `autoApprove` requires both shard options;
omitting either one cannot be repaired by a later command. Each launch receives
a unique private attempt directory. Direct `filter` retries repeat the same
group `outputDirectory` and receive a new reserved ordinal. Require a successful result, retain its
`assignmentPath` and opaque `dispatchPrompt`, and forward the prompt verbatim.
Manifest-backed assignments inherit their scope and authorization values when
the corresponding options are omitted. Presence-only
`--include-pre-existing` and `--repository-instructions` switches explicitly
confirm a `true` manifest value and fail against `false`.
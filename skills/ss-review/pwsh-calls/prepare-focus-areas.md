# Stage 1: Prepare focus areas

Every command in this recipe takes the review root `SESSION_STATE` for
`--session-state`. Do not pass a generation's private `fa/g-...` directory as
`--session-state`.

## 1. Snapshot instruction sources

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow snapshot-instructions --session-state "{{SESSION_STATE}}" --skill-root "{{SKILL_ROOT}}" [--repository-root "{{SOURCE_ROOT}}"] [--repository-instruction "{{REPOSITORY_INSTRUCTION_PATH}}"] [--user-instructions-only]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state root for every Phase 1 command. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `SOURCE_ROOT` | Reviewed repository root. Include only when repository instructions are in scope. |
| `REPOSITORY_INSTRUCTION_PATH` | One selected repository instruction file. Repeat `--repository-instruction` for each selected file. |

Retain the result's `sourceDirectory`; use it as `INPUT_DIRECTORY`. Require a
successful result before continuing.

## 2. Restore the focus-area cache

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow restore-focus-area-cache --session-state "{{SESSION_STATE}}" --input-directory "{{INPUT_DIRECTORY}}" --skill-root "{{SKILL_ROOT}}" --recipe-path "{{FOCUS_RECIPE_PATH}}" --cache-directory "{{CACHE_DIRECTORY}}" --generator-profile "{{GENERATOR_PROFILE}}" --freshness-days 7 [--refresh] [--now-utc "{{NOW_UTC}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |
| `INPUT_DIRECTORY` | Immutable `sourceDirectory` returned by `snapshot-instructions`. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `FOCUS_RECIPE_PATH` | Absolute root [`prepare-focus-areas.md`](../prepare-focus-areas.md) worker template. |
| `CACHE_DIRECTORY` | External focus-area cache root. |
| `GENERATOR_PROFILE` | Profile that will generate the focus-area grouping. |
| `NOW_UTC` | Optional UTC timestamp for a deterministic cache freshness bucket. |

The recipe uses a seven-day freshness interval to align Phase 1 cache reuse with
the repository's evaluation fixtures.

Retain `preparationIdentity`. For `Hit`, continue with
`validate-focus-area-artifacts` and do not begin a generation. For `Miss`, the
restore must report a confirmed miss before continuing. Stop on any other
result.

## 3. Validate restored artifacts on a cache hit

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow validate-focus-area-artifacts --session-state "{{SESSION_STATE}}"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |

Require a successful validated artifact result before continuing Phase 1.

## 4. Begin generation after a confirmed miss

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow begin-focus-area-generation --session-state "{{SESSION_STATE}}" --preparation-identity "{{PREPARATION_IDENTITY}}"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |
| `PREPARATION_IDENTITY` | Exact `preparationIdentity` returned by the confirmed cache miss. |

The result's `sessionState` is the same canonical review root
`SESSION_STATE`. Its `preparationState` is the private
`<SESSION_STATE>/fa/g-...` generation directory. Retain
`preparationState` for direct artifact paths and continue passing
`sessionState` as `--session-state` to native commands. Retain `generationId`.

## 5. Index generation sources

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow index-focus-area-sources --session-state "{{SESSION_STATE}}" [--generation-id "{{GENERATION_ID}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |
| `GENERATION_ID` | Opaque `generationId` returned by `begin-focus-area-generation`. |

Require the result and use
`<PREPARATION_STATE>/instruction-set-source/focus-area-index.json` as the
worker's immutable index.

## 6. Prepare the focus-area assignment

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow worker-assignment --phase focusAreas --session-state "{{SESSION_STATE}}" --output-directory "{{FOCUS_ASSIGNMENT_OUTPUT}}" --skill-root "{{SKILL_ROOT}}" [--repository-instructions] [--expected-commit "{{PINNED_COMMIT}}"] [--expected-generation "{{SOURCE_GENERATION}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |
| `FOCUS_ASSIGNMENT_OUTPUT` | Fresh private directory for this assignment. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `PINNED_COMMIT` | Current full pinned commit when the source is commit-pinned. |
| `SOURCE_GENERATION` | Current verified source generation when the source is pinned. |

Supply `--repository-instructions` when repository instructions were authorized
and included in the Step 1 snapshot. Omitting it rejects an assignment whose
focus-area snapshot contains repository instructions.

Require the result, retain `assignmentPath`, and forward `dispatchPrompt`
verbatim to `ss-review-prep`. The worker returns the private grouping path and
writes only `focus-area-groups.json`.

## 7. Validate and publish focus areas

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow publish-focus-areas --session-state "{{SESSION_STATE}}"
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |

Require a successful publication result. On validation failure, preserve the
active generation, repair or re-dispatch the grouping worker, and run this
command again.

## 8. Save the complete publication to cache

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow save-focus-area-cache --session-state "{{SESSION_STATE}}" [--now-utc "{{NOW_UTC}}"]
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review root. |
| `NOW_UTC` | Optional UTC timestamp for a deterministic cache freshness bucket. |

Require the result. A degraded publication may support this review, but is not
promoted as a complete cache entry.

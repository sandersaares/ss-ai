```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& {{SS_AI_EXECUTABLE}} workflow add-finding --artifact-path {{ARTIFACT_PATH}} --finding-path {{FINDING_PATH}}{{CONTEXT_ARGUMENT}} --origin reviewer --queue-path {{FILE_GROUP_QUEUE}} --writeup-id {{WRITEUP_ID}} --diagnostics-path {{INPUT_DIAGNOSTICS}}
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SS_AI_EXECUTABLE` | Absolute executable path quoted as one PowerShell literal. |
| `ARTIFACT_PATH` | Absolute reviewer finding-artifact path. |
| `FINDING_PATH` | Exact `{{OUTPUT_DIRECTORY}}/finding.json` staging path bound by the immutable v3 `writeup` assignment. A replacement worker must reuse it verbatim and replay existing valid JSON before generating another writeup. Follow `finding-writeup.md`, including multiline Markdown encoded with `\n` and `\n\n`. |
| `CONTEXT_ARGUMENT` | Quoted `--context-path` argument when a canonical PR capture is supplied; otherwise empty. |
| `FILE_GROUP_QUEUE` | Absolute private journal containing the pending writeup. |
| `WRITEUP_ID` | Durable identifier assigned to this one assessment. |
| `INPUT_DIAGNOSTICS` | Exact attempt-local `input-diagnostics.json` path bound by the worker assignment. |

Pass the file path, not its contents or an encoded payload. The command emits
one JSON object with `findingId` and `artifactPath`. A retry with the same
`writeupId` and identical validated content is crash-safe and idempotent: it
recovers the original `findingId` and completes any missing journal transition.
A retry with different content is rejected. On a validation error, correct the
finding file and retry before continuing.

Drop the `--context-path` argument if there is no `pr-context.json`. Supply it whenever there is one, so that a mistyped follow-up target fails now, while you can still correct it.

This command validates against the full capture programmatically. To inspect a prospective follow-up yourself, use `query-pr-context.md`, not a direct capture read; pass the canonical path unchanged to this command.

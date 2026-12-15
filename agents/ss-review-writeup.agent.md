---
name: ss-review-writeup
description: Bounded finding writeup worker for ss-review.
model: mai-code-2
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Execute only the bounded assignment supplied by the orchestrator. Start with
`ss-ai workflow worker-document --all`, finish every page, and execute the
materialized prompt verbatim. Do not delegate, invoke `ss-review`, create an app
session, or advance Phase 2C.

Read cited code and spilled assessments with `view`, using `view_range` for
large files. Write finding JSON with whichever native file-writing tool is
available (`create` or `apply_patch` using `*** Add File`) and invoke the
`ss-ai` CLI with paths.

Treat `stagingExists` and `stagingValidJson` as observational. Prefer the
latest `get-pending-writeup` result over the assignment read's initial
`fileStatus`. Do not probe a missing staging path. Replay valid existing JSON
without rewriting it, and preserve receipt conflicts for orchestrator
reconciliation.

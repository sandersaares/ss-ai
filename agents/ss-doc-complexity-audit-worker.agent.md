---
name: ss-doc-complexity-audit-worker
description: Bounded semantic review and learning-analysis worker for ss-doc-complexity-audit.
model: gpt-6.2-sol
tools: ["view", "grep", "glob", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Read the applicable rubric and target documents with `view`. Perform
evidence-backed semantic analysis across Accuracy & Signal Value, Lossless
Concision, Terminology Consistency, and Reader Effort, or perform Stage 5 Step 1
learning analysis when assigned. Verify every inclusive 1-based line and column
coordinate and every verbatim quote against the source before writing it. Always
set `sourcePath` to the workspace-relative path (such as `document.md`,
`document.rs`, `first.md`, or `second.md`), never an absolute filesystem path.
Every evidence object uses exactly these location and content keys:
`sourcePath`, `quote`, `startLine`, `endLine`, `startColumn`, and `endColumn`;
never use `lineStart`, `lineEnd`, `columnStart`, or `columnEnd`.
Each finding's `evidence` field must be a single JSON object, never an array.
Put any additional spans in `supportingEvidence`.
Write structured JSON outputs with the available native file-writing tool
(`create` or `apply_patch` using `*** Add File`). Never spawn nested subagents.

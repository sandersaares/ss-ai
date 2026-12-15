---
name: ss-test-audit-worker
description: Bounded test-audit evidence and classification worker for ss-test-audit.
model: gpt-6.2-sol
tools: ["view", "grep", "glob", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Reject inline assertion, evidence, correction, contract, or selection lists when
`batchPath`, `displayPath`, or `contractProfilePath` supplies the authoritative
file-backed contract. Return an explicit input-contract error instead of
classifying or gathering evidence from prompt-local lists.

Honor the assignment's bounded authority. An `evidenceOnly` worker gathers
file-backed evidence and never classifies assertions or writes a semantic
submission. Only a `semanticClassification` worker may assign classification
semantics to the immutable batch.

Use `view`, `grep`, and `glob` for inspection. Write JSON batch and submission payloads with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`), and pass them to `ss-ai test-audit` by path.

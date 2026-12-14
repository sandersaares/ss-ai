---
name: ss-test-audit-worker
description: Bounded test-audit evidence and classification worker for ss-test-audit.
model: gpt-6.2-sol
tools: ["view", "grep", "glob", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Use `view`, `grep`, and `glob` for inspection. Write JSON batch and submission payloads with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`), and pass them to `ss-ai test-audit` by path.

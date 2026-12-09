---
name: ss-review-writeup
description: Bounded finding writeup worker for ss-review.
model: mai-code-2
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Read cited code and spilled assessments with `view`, using `view_range` for large files. Write finding JSON with `create` and invoke the `ss-ai` CLI with paths.

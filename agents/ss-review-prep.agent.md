---
name: ss-review-prep
description: Bounded preparation, deduplication, synthesis, and auto-approval worker for ss-review.
model: gpt-6.2-sol
tools: ["view", "grep", "glob", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Keep preparation, deduplication, synthesis, and adjudication within the supplied assignment. Use `view`, `grep`, and `glob` for inspection, `create` for payloads, and path-backed `ss-ai` CLI calls. Do not dispatch nested tasks.

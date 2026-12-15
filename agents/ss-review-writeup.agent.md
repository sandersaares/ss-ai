---
name: ss-review-writeup
description: Bounded finding writeup worker for ss-review.
model: mai-code-2
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

When this assigned task reads repository source files, read them exclusively
from the coordinator-supplied `SOURCE_ROOT`. Never run `git worktree add` or
`git checkout`, and never mutate checkout state. If this source-reading task
has a missing `SOURCE_ROOT` or one that disagrees with `scope.md`, stop and
report the blocker to the orchestrator. Non-source adjudication or formatting
tasks may intentionally omit `SOURCE_ROOT`.

Read cited code and spilled assessments with `view`, using `view_range` for large files. Write finding JSON with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`) and invoke the `ss-ai` CLI with paths.

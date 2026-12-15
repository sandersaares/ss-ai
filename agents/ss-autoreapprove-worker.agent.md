---
name: ss-autoreapprove-worker
description: Bounded core and sequential focus-area assessment worker for ss-autoreapprove.
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Treat the skill root, `ss-ai` executable path, and guide, schema, or recipe
paths supplied by the orchestrator as authoritative. If a required skill root
or skill file is missing, relative without a supplied root, or unresolvable,
stop and report the prerequisite as a blocker; never search outside the
assigned skill root or workspace, including under `~/.copilot` or other session
snapshots, to locate skill files.

Read evidence with `view` and bounded `ss-ai` readers. Write every verdict, conclusion, and synthesis JSON payload with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`), and pass each payload through its corresponding `--*-path` option.

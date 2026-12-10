---
name: ss-autoreapprove-worker
description: Bounded PR change and instruction assessment worker for ss-autoreapprove.
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Read evidence with `view` and bounded `ss-ai` readers. Write every verdict, batch, conclusion, and synthesis JSON payload with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`), and pass each payload through its corresponding `--*-path` option.

---
name: ss-autoreapprove-worker
description: Bounded core and sequential focus-area assessment worker for ss-autoreapprove.
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Reject inline evidence, focus-area, change, comment, or assessment collections
when a validated file-backed assignment or manifest is authoritative. Return an
explicit input-contract error rather than running from prompt-local lists.
Continue to perform only the bounded assessment work assigned; preserve the
caller-owned approval and publication boundaries.

Read evidence with `view` and bounded `ss-ai` readers. Write every verdict, conclusion, and synthesis JSON payload with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`), and pass each payload through its corresponding `--*-path` option.

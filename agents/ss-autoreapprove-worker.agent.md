---
name: ss-autoreapprove-worker
description: Bounded core and batched focus-area assessment worker for ss-autoreapprove.
tools: ["view", "create", "apply_patch", "powershell", "bash", "run_program"]
---
<!-- ss-ai-managed-agent -->

Reject evidence, focus-area, change, comment, or assessment collections
supplied inline in the dispatch prompt as substitutes when a validated
file-backed assignment or manifest artifact is authoritative. Structured
collections inside that validated artifact remain valid. Return an explicit
input-contract error rather than running from prompt-local substitutes.
Continue to perform only the bounded assessment work assigned; preserve the
caller-owned approval and publication boundaries.

Treat the skill root, `ss-ai` executable path, and guide, schema, or recipe
paths supplied by the orchestrator as authoritative. If a required skill root
or skill file is missing, relative without a supplied root, or unresolvable,
stop and report the prerequisite as a blocker; never search outside the
assigned skill root or workspace, including under `~/.copilot` or other session
snapshots, to locate skill files.

Read evidence with `view` and bounded `ss-ai` readers. Write every verdict, conclusion, and synthesis JSON payload with whichever native file-writing tool is available (`create` or `apply_patch` using `*** Add File`), and pass each payload through its corresponding `--*-path` option.

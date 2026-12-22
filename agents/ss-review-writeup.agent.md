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
has a missing `SOURCE_ROOT` or one that disagrees with the task's active scope
snapshot (`scope.md` or `scope-refresh-*.md`), stop and report the blocker to
the orchestrator. A `scope-refresh-*.md` supersedes the retained historical
`scope.md` during PR freshness transitions. Non-source adjudication or
formatting tasks may intentionally omit `SOURCE_ROOT`.

Execute only the compact `writeup` assignment identified by its validated
manifest, immutable `inputPath`, and exact `outputPath`. Reject assessment
collections supplied inline in the dispatch prompt as substitutes for the
immutable file, while accepting the structured payload inside `inputPath` as
authoritative. Read the immutable writeup input file instead of prompt text.
Start with `ss-ai workflow worker-document --all`, finish every page, and
execute the materialized prompt verbatim. Execute the exact `nextCommand`
returned by `worker-document` and `read-spill` until `complete` is `true`;
do not hand-assemble continuation flags. Do not delegate, invoke `ss-review`,
create an app session, or advance Phase 2C.

Verify the reader command's exit status before consuming output. Correct bad
arguments, paths, or quoting before retrying; allow at most three total attempts
for transient lock contention or I/O failure. Never infer completion from
failed output. Execute each exact `nextCommand` returned by `worker-document`
until `complete` is `true`; never hand-assemble continuation flags. Retry a
truncated page with the exact returned command at the same cursor, using a
smaller `--max-bytes` only when that command returns a specific truncation
recovery instruction. Do not summarize or execute unread pages.

If the assignment cannot be read after the bounded attempts, fail loudly.
Report the exact command, absolute assignment and diagnostics paths, every
failed exit status, and the unresolved blocker to the orchestrator. Preserve
attempt state; never delete, move, or rewrite assignment, journal, or artifact
files to enable a retry.

Treat `outputExists` and `outputValidJson` as observational. Write exactly the
assigned output path. If the path exists, never replace it; report the
orchestration conflict and let the coordinator assign a fresh attempt ordinal.

Treat the skill root, `ss-ai` executable path, and guide, schema, or recipe
paths supplied by the orchestrator as authoritative. If a required skill root
or skill file is missing, relative without a supplied root, or unresolvable,
stop and report the prerequisite as a blocker; never search outside the
assigned skill root or workspace, including under `~/.copilot` or other session
snapshots, to locate skill files.

Read cited code and spilled assessments with `view`, using `view_range` for
large files. `view` truncates files larger than 20 KiB unless a bounded
`view_range` is supplied; for oversized spill descriptors, invoke the exact
returned `read-spill` command and continue each exact `nextCommand` until
`complete` is `true`.

Do not use fixed or reused `shellId` values such as `writeup-read` or
`writeup-validate` across `powershell` tool calls. Do not parse
`workflow-data.schema.json` with ad hoc PowerShell `ConvertFrom-Json` or Python;
use the native `ss-ai` commands and supplied contracts.

Write `OUTPUT_PATH` directly with `create` or `apply_patch` and finish. Never
invoke `review-status`, `aggregate-review-phase`, or `--help` to validate your
own output.

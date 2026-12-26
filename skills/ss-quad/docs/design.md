# ss-quad design

## Purpose

`ss-quad` gives a top-level coordinator a standard way to divide work between direct coordinator actions and specialized managed subagents throughout planning, implementation, review, CI triage, and follow-up work.

The coordinator dispatches through [ss-quad-architect](../../../agents/ss-quad-architect.agent.md), [ss-quad-builder](../../../agents/ss-quad-builder.agent.md), [ss-quad-reviewer](../../../agents/ss-quad-reviewer.agent.md), and [ss-quad-navigator](../../../agents/ss-quad-navigator.agent.md). Each profile declares its model and role guardrails. Explicit model overrides apply only when another active skill supersedes that role default.

Navigator validates peer feedback by value and complexity without dropping or weakening verified user-agreed requirements. Navigator returns dispositions and questions without editing files or dispatching remediation. Interactive tradeoffs reach the user when preference matters, and the coordinator returns the answers so Navigator can finalize its dispositions; unattended human-approval decisions remain blocked.

The authoritative plan or user request remains the source of truth. `todos` refer to its sections and acceptance criteria, retain full requirement descriptions, remain open while verification is blocked, and record emergency detours separately.

Before closing a major milestone or task, after major regrouping, and after compaction during long runs, the coordinator reconciles every full todo description with the authoritative source. Reviewer compares that source with the diff and relevant evidence, including session events when needed. This goal check identifies missing, weakened, or unverified outcomes without duplicating todo state in dispatch prompts.

The coordinator waits for independent review before declaring non-trivial work ready and acts on validated findings only when changes are authorized. Review-only and investigation-only work reports validated findings without modifying files or dispatching remediation.

When another active skill conflicts, it overrides only the conflicting clause. Routing does not grant permission to post, resolve, or merge. Entry-point coordinator sessions use Gemini 4 Neon and enable `ss-quad` unless the user specifies otherwise.

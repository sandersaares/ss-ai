# ss-quad implementation

The coordinator applies the routing, todo, and verification rules in [`SKILL.md`](../SKILL.md). The skill has no native runtime component.

The managed profiles under `agents/` provide persistent role instructions and model defaults:

* [ss-quad-architect](../../../agents/ss-quad-architect.agent.md)
* [ss-quad-builder](../../../agents/ss-quad-builder.agent.md)
* [ss-quad-reviewer](../../../agents/ss-quad-reviewer.agent.md)
* [ss-quad-navigator](../../../agents/ss-quad-navigator.agent.md)

The coordinator dispatches these profiles by `agent_type` and overrides a model only when another active skill requires it. It materializes variable-sized payloads, verbatim command templates, and cross-phase identity or root metadata in immutable session-state files, then passes authoritative artifact paths rather than copying todo rows or large values into runtime prompts. Short, bounded advisory dispatches remain direct and self-contained when they have no variable-sized data.

Todo state stores references to the authoritative plan or request and full descriptions. The coordinator queries `id, status, description` before closure or compaction recovery, keeps incomplete verification open or blocked, and tracks detours separately.

Milestone, regrouping, and post-compaction checks split responsibility: the coordinator reconciles each full todo description against the authoritative source locally; Reviewer independently compares that source, the diff, and only the verification evidence needed to classify implemented, locally tested, live-verified, blocked, or unknown outcomes.

Planning-only items do not imply implementation dispatch. Recurring guards or special cases route to Architect so plans can fix the underlying abstraction, and plan regrouping preserves every agreed blocking requirement and verification check unless the user approves a change. Across compaction or later ticks, the coordinator resumes active assignments and pending decisions rather than duplicating dispatches.

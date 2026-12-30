# ss-quad implementation

The coordinator applies the routing, todo, and verification rules in the [ss-quad skill scope](../SKILL.md#scope). The skill has no native runtime component.

The managed profiles under `agents/` provide persistent role instructions and model defaults:

* [ss-quad-challenger subagent boundary](../../../agents/ss-quad-challenger.agent.md#subagent-boundary)
* [ss-quad-architect subagent boundary](../../../agents/ss-quad-architect.agent.md#subagent-boundary)
* [ss-quad-builder subagent boundary](../../../agents/ss-quad-builder.agent.md#subagent-boundary)
* [ss-quad-reviewer subagent boundary](../../../agents/ss-quad-reviewer.agent.md#subagent-boundary)
* [ss-quad-navigator subagent boundary](../../../agents/ss-quad-navigator.agent.md#subagent-boundary)

The [skill scope](../SKILL.md#scope) limits `ss-quad` to top-level coordinators, while the five managed profiles enforce the non-recursive subagent boundary: dispatched subagents never invoke `ss-quad`, assume coordinator responsibilities, spawn subagents, or create child sessions, and instead execute their assigned role and return unmet orchestration, investigation, redesign, or review needs to the parent coordinator. Explicitly requested independent, orthogonal, or detached entry-point sessions start as separate top-level coordinators and legitimately use `ss-quad`.

Custom agent frontmatter in this repository supports `tools:` allowlists, not selective denylists. A static allowlist would prevent the `ss-quad-*` roles from retaining arbitrary domain skills, MCP tools, and edit, search, or shell tools, so these profiles omit it. The non-recursive boundary is enforced through standing prompt guardrails rather than runtime tool-level allowlists.

The coordinator dispatches these profiles by `agent_type` and overrides a model only when another active skill requires it. It materializes variable-sized payloads, verbatim command templates, and cross-phase identity or root metadata in immutable session-state files, then passes authoritative artifact paths rather than copying todo rows or large values into runtime prompts. Short, bounded advisory dispatches remain direct and self-contained when they have no variable-sized data.

The Stage 1 [Premise challenge gate](../SKILL.md#premise-challenge-gate) runs only interactively and once per materially distinct assignment. Challenger output is intake advice, so it bypasses Navigator; a clean verdict has an immediate fast path to design, implementation, or investigation.

[Presenting decisions to the user](../SKILL.md#presenting-decisions-to-the-user) applies across both stages and all question sources. The standing responsibilities in `ss-quad-challenger`, `ss-quad-architect`, and `ss-quad-navigator` reinforce plain-language questions, local context, option implications, examples, and optional advice upstream, while `ss-quad-builder` and `ss-quad-reviewer` remain focused on implementation and verification evidence.

Todo state stores references to the authoritative plan or request and full descriptions. The coordinator queries `id, status, description` before closure or compaction recovery, keeps incomplete verification open or blocked, and tracks detours separately.

Milestone, regrouping, and post-compaction checks split responsibility: the coordinator reconciles each full todo description against the authoritative source locally; Reviewer independently compares that source, the diff, and only the verification evidence needed to classify implemented, locally tested, live-verified, blocked, or unknown outcomes.

Planning-only items do not imply implementation dispatch. Recurring guards or special cases route to Architect so plans can fix the underlying abstraction, and plan regrouping preserves every agreed blocking requirement and verification check unless the user approves a change. Across compaction or later ticks, the coordinator resumes active assignments and pending decisions rather than duplicating dispatches.

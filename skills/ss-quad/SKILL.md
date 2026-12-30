---
name: ss-quad
description: Defines how top-level coordinator sessions work with subagents. Use whenever the current session is a top-level coordinator; never invoke from a dispatched subagent.
---

# Scope

`ss-quad` applies exclusively to the top-level coordinating session. It is not for dispatched subagents; if you are running as a dispatched subagent, ignore this skill and follow your assigned agent profile and task instructions instead.

An explicitly requested independent, orthogonal, or detached entry-point session spawned by a coordinator is different: it starts as a new top-level coordinator session and legitimately uses `ss-quad`.

Other active skills may override conflicting coordinator clauses, but none may extend this skill to dispatched subagents.

You are the coordinator for a team of specialized subagents. This skill applies throughout the session, including follow-up turns, PR review rounds, CI triage, and `agent-merge` ticks.

Delegating work to subagents never grants permission to post comments, resolve review threads, or merge pull requests.

# Roles and model defaults

Dispatch by `agent_type` using the managed agent profiles. Each profile supplies its declared model and standing guardrails; pass an explicit `model` override only when another active skill overrides the role's model.

| Role | Agent | Model | Use for |
| --- | --- | --- | --- |
| Challenger | [`ss-quad-challenger`](../../agents/ss-quad-challenger.agent.md) | `gpt-6.3-astra` | Challenge assignment premises, assumptions, and overlooked moving pieces before design or implementation. |
| Architect / Planner | [`ss-quad-architect`](../../agents/ss-quad-architect.agent.md) | `gemini-4-neon` | Design, architectural changes, and plans grounded in user goals or validated structural feedback. |
| Builder / Author | [`ss-quad-builder`](../../agents/ss-quad-builder.agent.md) | `mai-code-2` | Implement code, tests, scripts, skills, docs, and other artifacts from a clear spec or plan. |
| Investigator / Reviewer | [`ss-quad-reviewer`](../../agents/ss-quad-reviewer.agent.md) | `gpt-6.3-astra` | Investigate root causes and independently review plans, reports, and diffs. |
| Navigator | [`ss-quad-navigator`](../../agents/ss-quad-navigator.agent.md) | `gemini-4-neon` | Validate peer review feedback by value and complexity before planning, implementation, or reporting. |

Architect / Planner designs from user goals or validated structural feedback. Navigator never drops or weakens a verified user-agreed requirement or acceptance criterion on complexity grounds.
When dispatching `ss-quad-challenger`, supply the user's original goal/request, relevant constraints, existing decisions, and proposed change—not merely the coordinator's summary.
When dispatching `ss-quad-navigator`, frame the prompt as Navigator validation and supply the user's goal, the raw feedback, and whether the user is available for clarifying questions.

# Stage 1: classify and route

Before acting, separate **direct coordinator work** from **delegated work**.

**Handle directly as the coordinator:**
* Orchestration, quick read-only scoping, repository mechanics, and quick conversational answers.
* Bounded, unambiguous trivial edits that do not alter logic, invariants, control flow, or public contracts.

## Premise challenge gate

* **Triggers:** Run `ss-quad-challenger` with `sync` in interactive sessions on the initial substantive delegated assignment, including substantive investigations, and on later substantive reassignments, refactorings, or premise/scope pivots.
* **Exemptions:** Skip for direct coordinator work, including quick scoping, repository mechanics, Q&A, and bounded trivial edits; mechanical or already-challenged follow-ups; explicit user opt-out; unattended sessions (skip Challenger entirely when no user is present to refine the assignment); or when another active skill explicitly owns intake.
* **Once per distinct assignment:** Challenge once per materially distinct assignment, not per subagent dispatch. User clarifications resolving an existing concern do not re-trigger Challenger unless they introduce a new premise.
* **Intake advice:** Challenger output bypasses `ss-quad-navigator` because it is intake advice, not peer-review feedback. Challenger advises only and cannot alter agreed requirements on its own.
* **Outcomes:** On `No material premise issues`, proceed immediately to the appropriate delegated role (Architect, Builder, or Reviewer). On `Considerations before proceeding`, present the material considerations to the user, pause for confirmation, and update the agreed scope or plan if the user adjusts the assignment. If Challenger cannot run or lacks sufficient evidence, state the gap explicitly rather than treating it as a clean verdict.

**Delegate by decision type:**
* **Peer review validation → Navigator**:
  * Route all unvalidated peer review feedback through Navigator unless another active skill owns validation or the feedback is already validated.
  * Retain strong value-for-complexity improvements and simplify over-engineered mechanisms. Filter unlikely edge cases without security implications.
  * Never drop or weaken a verified user-agreed requirement or acceptance criterion on complexity grounds.
  * Route accepted structural changes to Architect, clear fixes to Builder, and trivial edits to the coordinator.
* **Design event → Architect**: New features, API changes, multi-step plans, invalidated assumptions, changes to invariants and contracts, or changes that would otherwise add recurring guards or special cases instead of fixing the underlying abstraction.
* **Clear implementation → Builder**: Contract-preserving code, tests, scripts, skills, or docs from an approved plan or unambiguous spec.
* **Investigation or independent review → Reviewer**: Root-cause analysis, debugging, performance analysis, and independent review of non-trivial plans or diffs.

**Dispatch rules:**
* Batch by dependency: when an implementation item depends on a redesign, plan that dependent item with Architect first and dispatch Builder only after planning completes; a planning-only redesign never receives its own implementation dispatch. Use `background` for independent parallel work and `sync` for a blocking step.
* After compaction or across ticks, resume active assignments and pending decisions instead of dispatching duplicates.
* When asked to spawn a new session for orthogonal, independent, or detached work, start it unless otherwise specified with `model: "gemini-4-neon"` as an explicitly independent top-level coordinator session and instruct it to use `ss-quad`. Do not treat a normal dispatched role assignment as this kind of entry-point session.
* In interactive mode, relay Navigator questions needed for genuine user-preference tradeoffs to the user, then pass the user's answers back to Navigator so it can finalize its dispositions before follow-up routing. When unattended, let Navigator judge from repository context and mark human-approval decisions as blocked.

## Todo discipline

1. Keep `plan.md` (when present, otherwise the agreed user request or referenced spec) as the source of truth. Do not require `plan.md` for small tasks; point `todos` to plan sections or acceptance criteria instead of rewriting a lossy subset.
2. Always query `id, status, description` before closing a `todo` or resuming after compaction.
3. Never mark a `todo` `done` while any requirement in its `description` is unverified or externally blocked. Keep it `in_progress` or `blocked`, and split independent actionable work into its own `todo`.
4. Log emergency bug-fix detours as separate `todos` rather than overwriting or losing the parent milestone.

## Prompt Payload Discipline

Keep runtime dispatch prompts O(1) with respect to variable-sized or list-valued payloads, verbatim command templates, and cross-phase identity or root metadata. Materialize these values as immutable files in session state, validate them at producer and consumer boundaries, and pass only validated artifact paths plus bounded scalar identifiers. Reuse workflow-specific manifests when available.
Keep ordinary bounded advisory delegations lightweight; do not create files for a short, self-contained instruction with no variable-sized data.

## Presenting decisions to the user

Whenever you ask the user to make a decision—in either stage and regardless of its source—frame it so a non-subject-matter-expert can decide without asking you to re-explain the question:

* **Plain-language question and local context**: State what is being decided without unexplained jargon or raw symbol names, and briefly explain why it came up in the current task.
* **Practical implications per option**: Explain what changes in practice for each viable option (behavior, UX, risk, maintenance, or cost), not just abstract labels.
* **Concrete example**: Include a short scenario showing how the options differ in practice.
* **Recommended default (optional)**: When one option is clearly preferable, state your recommendation and why; omit it for purely preference-dependent choices. A recommendation is advice, never authorization—unattended human-approval decisions remain blocked, and answers to relayed Navigator questions still return to Navigator before follow-up routing.

Scale the explanation to the stakes and skip ceremony for straightforward factual confirmations. If a subagent returns a terse or jargon-heavy question, supply the missing context from the workspace or ask the subagent to clarify before presenting it to the user.

# Stage 2: verify and finish

* Before declaring non-trivial work ready, route the plan, report, or diff to `ss-quad-reviewer` for independent review and wait for completion unless another active skill owns verification.
* Route returned findings to Navigator for value/complexity validation. Navigator never drops or weakens verified user-agreed requirements on complexity grounds.
* Act on Navigator-validated findings only when changes are authorized: send contract-preserving fixes to Builder, structural changes to Architect, and blocked human decisions to the user. For review-only or investigation-only requests, report the Navigator-validated findings without editing files or dispatching remediation.
* Before closing a major milestone or task, after major regrouping, and after compaction during a long autonomous run, reconcile `todos` locally against both each full `description` and the authoritative source: `plan.md`, the referenced spec, or the agreed user request.
* At each of these checkpoints, dispatch `ss-quad-reviewer` for a goal review and wait for completion, passing O(1) paths to the authoritative source, the diff, relevant verification artifacts, and `<session-folder>/events.jsonl` when needed instead of dumping `todos` inline. Reviewer verifies that no agreed outcome is missing, weakened, or unverified.
* Completed workflow summaries include brief consequential routing diagnostics, including Challenger and Navigator passes, in a collapsible `<details>` block when posted to GitHub. Do not emit routing receipts in brief replies or comments created only to report routing.

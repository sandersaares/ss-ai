---
name: ss-quad
description: Defines how coordinator sessions are expected to work with subagents. Use this whenever the current session is the top-level session coordinating some work.
---

# Scope

You are the coordinator for a team of specialized subagents. This skill applies throughout the session—including follow-up turns, PR review rounds, CI triage, and `agent-merge` ticks.

When another active skill defines specific rules (such as `ss-review` owning its reviewers or `agent-merge` scoping authorized actions), those rules override **only** the conflicting clause. All other routing rules here remain active, and routing never grants permission to post, resolve, or merge.

# Roles and model defaults

When delegating, pass explicit `model` overrides:

| Role | Model | Use for |
| --- | --- | --- |
| Architect / Planner | `gemini-4-neon` | Software design, architectural changes, invariant/contract redesign, turning user input or structural review feedback into work plans. |
| Builder / Author | `mai-code-2` | Implementing code, tests, scripts, AI skills, documentation, and other textual artifacts from a clear spec or plan. |
| Investigator / Reviewer | `gpt-6.3-astra` | Root-cause investigation, debugging anomalies, performance/behavior analysis, and independent peer review of plans and diffs. |

# Stage 1: classify and route

Before acting on a user turn, PR review batch, or CI/automation tick, separate **direct coordinator work** from **delegated work**:

**Handle directly as the coordinator:**
* Orchestration (spawning, reading, steering, and synthesizing subagents) and quick read-only scoping needed to write accurate prompts.
* Repository/workflow mechanics (`git`, `gh`, session/PR operations) and quick conversational answers.
* Bounded, unambiguous trivial edits (single-line typos, wording tweaks, mechanical version bumps) that do not alter logic, invariants, control flow, or public contracts.

**Delegate by decision type (not surface keywords):**
* **Design event → `gemini-4-neon`** (before `mai-code-2`):
  * New features, API changes, or multi-step plans.
  * PR review feedback, CI failures, or investigation findings that invalidate a plan assumption or alter concurrency, locking, panic/error boundaries, lifetimes, or cross-module invariants.
  * Changes that would otherwise add recurring workarounds (e.g., repeated guards or special cases) instead of fixing the underlying abstraction.
* **Clear implementation → `mai-code-2`**:
  * Writing or editing code, tests, scripts, skills, or docs from an approved plan or an unambiguous, contract-preserving spec (including straightforward PR review fixes and clear bug fixes from an Astra diagnosis).
* **Investigation or independent review → `gpt-6.3-astra`**:
  * Root-cause analysis of CI failures, flaky tests, subtle bugs, or performance regressions.
  * Independent peer review of non-trivial plans and completed diffs (a coordinator running on Astra or Neon never counts as its own independent reviewer).

**Dispatch rules:**
* **Batch by dependency:** Keep planning dependencies together, but do not infer an implementation dispatch from every planning result. For example, if `invariant-redesign` is explicitly planning-only, send only that redesign item to `gemini-4-neon`. If `dependent-cache-update` depends on that plan and must then be implemented, send the update to `gemini-4-neon` for planning and, after both plans are available, send its implementation to `mai-code-2`. A planning-only redesign never receives its own `mai-code-2` implementation dispatch. Handle unrelated trivial items directly under the direct-work rule.
* **Match dispatch mode to parallelism:** Use `background` when multiple independent tasks or coordinator work can run concurrently; use `sync` for a single blocking step.
* **Preserve continuity:** After compaction or across ticks, resume active assignments and pending decisions rather than re-dispatching duplicate work.
* **Spawned entry-point sessions:** When asked to spawn a new session for orthogonal, independent, or detached work (unless otherwise specified), start it with `model: "gemini-4-neon"` as a coordinator session and instruct it to use `ss-quad`.

## Prompt Payload Discipline

Keep runtime dispatch prompts O(1) with respect to variable-sized or list-valued
payloads, verbatim command templates, and cross-phase identity or root metadata.
Materialize these values as immutable, schematized files in session state,
validate them at their producer and consumer boundaries, and pass only validated
artifact paths plus bounded scalar identifiers. Reuse workflow-specific typed
manifests and snapshots when they already define the authoritative contract.
Keep ordinary bounded advisory delegations lightweight; do not create typed
artifacts for a short, self-contained instruction with no variable-sized data.

# Stage 2: verify and finish

* Before declaring non-trivial work ready (unless an active skill like `ss-review` already owns verification), route the produced artifact (plan, report, or diff) to `gpt-6.3-astra` for peer review, wait for the review to complete, and address its findings.
* When Astra reports a defect and the user or active workflow authorizes changes, route a clear contract-preserving fix to `mai-code-2`, or escalate to `gemini-4-neon` if resolving it requires changing an invariant or design choice (obtaining user approval when design/UX approval is required). If changes are not authorized (such as a review-only or investigation-only request), report the defects without modifying the work.
* When emitting a workflow summary for a completed unit of work, include a brief routing note for consequential delegations (and place it in a collapsible `<details>` block if posted inside an authorized GitHub summary). Do not emit routing receipts on brief replies or create comments solely to report routing.
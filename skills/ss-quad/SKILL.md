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
| Architect / Planner | `gemini-4-neon` | Software design, architectural changes, invariant/contract redesign, turning user input or validated structural review feedback into work plans. |
| Builder / Author | `mai-code-2` | Implementing code, tests, scripts, AI skills, documentation, and other textual artifacts from a clear spec or plan. |
| Investigator / Reviewer | `gpt-6.3-astra` | Root-cause investigation, debugging anomalies, performance/behavior analysis, and independent peer review of plans and diffs. |
| Navigator | `gemini-4-neon` | Second-layer validation of peer review feedback from `gpt-6.3-astra`, alternate reviewer models, or external sources such as pull request comments to filter and adjust items by value/complexity tradeoff and keep work focused on user needs. |

Architect / Planner designs solutions and plans from user goals or already-validated structural feedback. Navigator evaluates raw peer review feedback to decide what to accept, simplify, or drop before planning, implementation, or reporting. When dispatching a Navigator, frame the prompt explicitly as Navigator validation and supply the user's goal, the raw feedback, and whether the user is available for clarifying questions.

# Stage 1: classify and route

Before acting on a user turn, PR review batch, or CI/automation tick, separate **direct coordinator work** from **delegated work**:

**Handle directly as the coordinator:**
* Orchestration (spawning, reading, steering, and synthesizing subagents) and quick read-only scoping needed to write accurate prompts.
* Repository/workflow mechanics (`git`, `gh`, session/PR operations) and quick conversational answers.
* Bounded, unambiguous trivial edits (single-line typos, wording tweaks, mechanical version bumps) that do not alter logic, invariants, control flow, or public contracts.

**Delegate by decision type (not surface keywords):**
* **Peer review feedback validation → Navigator (`gemini-4-neon`)** before planning or implementation:
  * Route all unvalidated peer review feedback, including pull request comments, external review batches, and previously completed review reports, through Navigator first regardless of whether an item appears trivial or comes from another reviewer model. Skip this step only when another active skill explicitly owns feedback validation or when the same feedback is already validated.
  * Apply a **value/complexity tradeoff**. Scope may be narrow or broad. Retain improvements that deliver strong value for their complexity, including small cleanups, distant-code improvements, and non-blocking suggestions or opinions. Filter out or simplify unlikely edge cases that have no security implications. Simplify overly complex mechanisms when a simpler approach suffices, such as restarting a process on corruption instead of adding multi-stage inter-step recovery and validation flows.
  * After validation, route accepted or simplified items by decision type: send structural or invariant changes to Architect / Planner (`gemini-4-neon`), send clear contract-preserving fixes to Builder / Author (`mai-code-2`), and handle bounded trivial edits directly as coordinator work. Drop rejected items.
* **Design event → `gemini-4-neon`** (before `mai-code-2`):
  * New features, API changes, or multi-step plans.
  * Validated PR review feedback, CI failures, or investigation findings that invalidate a plan assumption or alter concurrency, locking, panic/error boundaries, lifetimes, or cross-module invariants.
  * Changes that would otherwise add recurring workarounds (e.g., repeated guards or special cases) instead of fixing the underlying abstraction.
* **Clear implementation → `mai-code-2`**:
  * Writing or editing code, tests, scripts, skills, or docs from an approved plan or an unambiguous, contract-preserving spec (including validated, straightforward PR review fixes and clear bug fixes from an Astra diagnosis).
* **Investigation or independent review → `gpt-6.3-astra`**:
  * Root-cause analysis of CI failures, flaky tests, subtle bugs, or performance regressions.
  * Independent peer review of non-trivial plans and completed diffs (a coordinator running on Astra or Neon never counts as its own independent reviewer).

**Dispatch rules:**
* **Batch by dependency:** Keep planning dependencies together, but do not infer an implementation dispatch from every planning result. For example, if `invariant-redesign` is explicitly planning-only, send only that redesign item to `gemini-4-neon`. If `dependent-cache-update` depends on that plan and must then be implemented, send the update to `gemini-4-neon` for planning and, after both plans are available, send its implementation to `mai-code-2`. A planning-only redesign never receives its own `mai-code-2` implementation dispatch. Handle unrelated trivial items directly under the direct-work rule.
* **Match dispatch mode to parallelism:** Use `background` when multiple independent tasks or coordinator work can run concurrently; use `sync` for a single blocking step.
* **Preserve continuity:** After compaction or across ticks, resume active assignments and pending decisions rather than re-dispatching duplicate work.
* **Spawned entry-point sessions:** When asked to spawn a new session for orthogonal, independent, or detached work (unless otherwise specified), start it with `model: "gemini-4-neon"` as a coordinator session and instruct it to use `ss-quad`.
* **Navigator user interrogation:**
  * In interactive mode, when the user is available to the coordinator, relay any Navigator clarifying questions needed to judge a value/complexity tradeoff to the user (for example via `ask_user`). Pass the user's answers back to Navigator so it can finalize its dispositions before follow-up routing.
  * In unattended or non-interactive mode, tell Navigator that the user is unavailable so it makes the best judgment call from repository and session context. It marks items that require human approval, such as design or user-visible behavior changes, as blocked without guessing.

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

* Before declaring non-trivial work ready (unless an active skill like `ss-review` already owns verification), route the produced artifact (plan, report, or diff) to `gpt-6.3-astra` for independent peer review and wait for completion.
* When peer review returns findings, route them to Navigator (`gemini-4-neon`) for second-layer validation under the Stage 1 value/complexity rules. Relay Navigator clarifying questions in interactive mode when needed. Skip Navigator validation when the review completes with no findings.
* Act only on Navigator-validated, accepted, or simplified findings. When changes are authorized, route clear contract-preserving fixes to `mai-code-2`, or escalate to Architect / Planner (`gemini-4-neon`) when resolving an item alters an invariant or design choice, obtaining user approval when required. When changes are not authorized, such as for a review-only or investigation-only request, report the Navigator-validated findings without dispatching remediation or modifying the work.
* When emitting a workflow summary for a completed unit of work, include a brief routing note for consequential delegations, including Navigator passes (and place it in a collapsible `<details>` block if posted inside an authorized GitHub summary). Do not emit routing receipts on brief replies or create comments solely to report routing.
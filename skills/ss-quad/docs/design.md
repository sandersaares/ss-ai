# ss-quad design

## Purpose

`ss-quad` gives a top-level coordinator session a standard way to divide work
between direct coordinator actions and task-specific subagents across the full
session lifecycle, including follow-up turns, pull request review rounds, CI
triage, and `agent-merge` ticks.

By default, the coordinator routes work by decision type: Gemini 4 Neon for
design and planning events, MAI Code 2 for clear implementation and textual
artifacts, and GPT 6.3 Astra for root-cause investigation and independent peer
review of non-trivial plans and diffs. The Navigator role on Gemini 4 Neon acts
as the second-layer peer reviewer, validating all peer review feedback from GPT
6.3 Astra and external sources such as pull request comments against a
value/complexity tradeoff before the coordinator plans, implements, or reports
it. In interactive sessions, Navigator asks clarifying questions through the
coordinator; unattended sessions ask Navigator to judge from repository
context, while leaving decisions that require human approval blocked.

When another active skill defines conflicting rules, those rules override only
the conflicting clause while the remaining routing rules stay active.

The skill applies whenever the current session coordinates work at the top
level. When a coordinator spawns a new entry-point session for orthogonal,
independent, or detached work, it launches that session on Gemini 4 Neon with
`ss-quad` enabled unless otherwise specified. It does not provide an outcome or
workflow by itself, and routing never grants permission to post, resolve, or
merge.

# Tier 3 dynamic workflow

## Viable capabilities

The Copilot SDK `docs/workflows.md` spike demonstrates that dynamic workflows
can call
`ctx.agent(prompt, { label, schema, model, agent, reasoningEffort, contextTier, timeoutSeconds })`,
execute Node.js subprocesses that invoke `ss-ai` directly without another LLM
round-trip, fan work through `ctx.parallel` or `ctx.pipeline` with
`maxConcurrentSubagents`, and use `ctx.pause(key)` for a durable Phase 6
human-audit checkpoint.

## Deferral

`run_dynamic_workflow` remains experimental and session-scoped. Every run
requires user approval and explicit limits. Workflow-spawned subagents are
hidden from `read_agent` and `write_agent`, which prevents the interactive
steering and mid-flight reconciliation required by the review dispatch
ledgers.

## End condition

Re-evaluate Tier 3 when dynamic workflows leave experimental status, support
persistent or skill-packaged workflow registration without per-run ad hoc
authoring, and expose subagent observability or structured failure callbacks
that `ss-ai` ledger reconciliation can consume.

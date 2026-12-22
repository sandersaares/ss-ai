# Stage 1: materialize the approved learning plan

```text
ss-ai workflow build-learning-plan --proposals-path "{{PROPOSALS_PATH}}" --output-path "{{APPROVED_PLAN_PATH}}" [--proposal-id "{{PROPOSAL_ID}}"] [--adjustments-path "{{ADJUSTMENTS_PATH}}"] [--replace]
```

| Placeholder | Description |
| --- | --- |
| `PROPOSALS_PATH` | Absolute validated `learning-proposals.json` path. |
| `APPROVED_PLAN_PATH` | Absolute destination for `approved-learning-plan.json`. |
| `PROPOSAL_ID` | Repeatable proposal identifier approved verbatim by the user. |
| `ADJUSTMENTS_PATH` | Optional strict JSON array containing exact user-adjusted proposal fields and required adjustment summaries. |

Select at least one proposal. The native command binds the exact proposal
digests and instruction-target authority; do not copy those digests or the
selected target fields into a hand-written plan. Use `--replace` only to
materialize an explicitly refreshed approval.

Require the receipt's `proposalsPath` and `planPath`, then continue with
[`pwsh-calls/validate-learning-plan.md`](validate-learning-plan.md). Any error leaves the learning phase
blocked; it does not authorize a partially hand-authored plan.

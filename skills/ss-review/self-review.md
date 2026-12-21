# Self-review delivery

Use this procedure only after Phase 2B detection verification
(`validate-review-work --phase detection`), Phase 2C writeup verification
(`validate-review-work --phase writeups`), phase 3 deduplication, phase 4
synthesis and unchanged-content or PR freshness verification, and phase 5
classification (`isComplete: true`). It delivers analysis to the local caller,
not an approved review for publication. A progress update or partial summary
during earlier phases is never a terminal outcome and does not substitute for
this delivery.

# Stage 1: verify classification

Use the phase 5 result from [`pwsh-calls/poll-classification.md`](pwsh-calls/poll-classification.md) and require `isComplete: true`. Retain `auditFindingIds` as the findings whose audit is skipped. Resume incomplete classification through phase 5; never infer that a missing decision means approval.

Keep those findings and their `needs-audit` records unchanged. Do not build an approved set: it intentionally cannot include undecided findings, whereas this delivery must include them.

# Stage 2: render local findings

Execute the command in [pwsh-calls/render-self-review.md](pwsh-calls/render-self-review.md). It validates the phase 5 classification journal and renders the complete consolidated artifact, including findings requiring audit, without applying PR publication-anchor filtering. In both the per-finding Markdown files and the combined report, it applies its defined low-confidence warning to each non-autoapproved finding.

On failure, apply [`error-recovery.md`](error-recovery.md) without asking questions or performing remote writes. Report an unrecoverable blocker and the paths of any available artifacts; do not claim successful delivery.

# Stage 3: deliver and finish

Use the renderer's emitted `findings` entries as the authoritative mapping of finding identifiers to absolute Markdown filesystem paths. Verify that every current finding has an emitted file, and that each file exists and contains its rendered finding. Every rendered finding begins with its unique `F<n>` identifier in `Title: F<n>: <title>`. Use `auditFindingIds` and that emitted identifier-to-path mapping to verify the warning defined by [pwsh-calls/render-self-review.md](pwsh-calls/render-self-review.md) in each individual file and its corresponding combined-report section: the warning must be the first paragraph of the prose for IDs in `auditFindingIds` and must be absent for every auto-approved ID. Associate combined sections by the finding identifier and mapped content. Do not enumerate stale files from earlier runs.

Deliver those paths directly in the current session, grouped as **Policy-approved findings** and **Audit skipped (not approved)** according to `auditFindingIds`. Include each finding identifier with its path. The second group is informational: the caller may choose to act on it, but the workflow has neither audited nor approved it. Do not omit that group or present it as rejected.

Report the absolute `combinedPath` as the complete Markdown report, explicitly noting that it also contains any unaudited findings. Include the local content-overview path. When there are no findings, deliver the empty combined report and explicitly state that the review found none; when all findings require audit, state that none were policy-approved rather than calling the review clean.

Include concise diagnostics: self-review mode, reviewed scope, policy-approved count, skipped-audit count, and that no audit or remote writes occurred. Use `SESSION_STATE` for the absolute directory containing this review's artifacts. Report cache Hit/Miss next to `userInstructionFileCount` from `{{SESSION_STATE}}/focus-area-cache-diagnostics.json`, including zero when no user-scoped instruction files were discovered. Retain applicable phase 4 freshness diagnostics. Finish here without merge approval, publication, or learning.

After delivery verification and reporting are complete, run
[`pwsh-calls/cleanup-source-checkout.md`](pwsh-calls/cleanup-source-checkout.md). Do not run it earlier while source
verification, rendering, or artifact repair can still require the source. Then
run [`pwsh-calls/verify-complete.md`](pwsh-calls/verify-complete.md) with `--mode self-review`, `--expected-state
completed`, and the emitted `combinedPath`. Do not finish before it returns
`verified: true` with no incomplete phases.

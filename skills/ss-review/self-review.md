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

Use the phase 5 result from `pwsh-calls/get-next-auto-approval-finding.md` and require `isComplete: true`. Retain `auditFindingIds` as the findings whose audit is skipped. Resume incomplete classification through phase 5; never infer that a missing decision means approval.

Keep those findings and their `needs-audit` records unchanged. Do not build an approved set: it intentionally cannot include undecided findings, whereas this delivery must include them.

# Stage 2: render local findings

Execute the command in [pwsh-calls/render-self-review.md](pwsh-calls/render-self-review.md). It validates the phase 5 classification journal and renders the complete consolidated artifact, including findings requiring audit, without applying PR publication-anchor filtering. It prepends `Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.` at the top of each non-autoapproved finding in both the per-finding Markdown files and the combined report.

On failure, apply `error-recovery.md` without asking questions or performing remote writes. Report an unrecoverable blocker and the paths of any available artifacts; do not claim successful delivery.

# Stage 3: deliver and finish

Use the renderer's emitted `findings` entries as the authoritative mapping of finding identifiers to absolute Markdown filesystem paths. Verify that every current finding has an emitted file, and that each file exists and contains its rendered finding. For non-autoapproved findings, verify the low-confidence warning is present in the individual file and combined report: `Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.` Do not enumerate stale files from earlier runs.

Deliver those paths directly in the current session, grouped as **Policy-approved findings** and **Audit skipped (not approved)** according to `auditFindingIds`. Include each finding identifier with its path. The second group is informational: the caller may choose to act on it, but the workflow has neither audited nor approved it. Do not omit that group or present it as rejected.

Report the absolute `combinedPath` as the complete Markdown report, explicitly noting that it also contains any unaudited findings. Include the local content-overview path. When there are no findings, deliver the empty combined report and explicitly state that the review found none; when all findings require audit, state that none were policy-approved rather than calling the review clean.

Include concise diagnostics: self-review mode, reviewed scope, policy-approved count, skipped-audit count, and that no audit or remote writes occurred. Use `SESSION_STATE` for the absolute directory containing this review's artifacts. Report cache Hit/Miss next to `userInstructionFileCount` from `{{SESSION_STATE}}/focus-area-cache-diagnostics.json`, including zero when no user-scoped instruction files were discovered. Retain applicable phase 4 freshness diagnostics. Finish here without merge approval, publication, or learning.

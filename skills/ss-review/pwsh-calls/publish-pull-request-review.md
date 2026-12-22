```text
ss-ai review publish-final-review --approved-findings-path "{{SESSION_STATE}}/approved-findings.json" --context-path "{{CONTEXT_PATH}}" --cache-diagnostics-path "{{SESSION_STATE}}/focus-area-cache-diagnostics.json" --repository-path "{{REPOSITORY_PATH}}" --output-directory "{{SESSION_STATE}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `CONTEXT_PATH` | Absolute path to the latest checked capture bound to `approved-findings.json`. The pull request target is inferred from this capture. |
| `REPOSITORY_PATH` | Local checkout of the repository under review. The reviewed commits must be present in it, because the diff the findings are anchored against is computed locally. |
| `TENANT` | Optional Azure tenant from the invocation or proactor handoff. |

For Azure DevOps, append `--tenant "{{TENANT}}"` when a tenant was supplied.

The command accepts `--discard-pending-review`, `--resume-pending-publication`,
`--resume-discarded-publication`, `--publish-to-closed-pull-request`,
`--merge-approval-path`, `--tenant`, and `--now-utc`.
Use the switches only under the authority described in phase 8.

`--cache-diagnostics-path` names the pre-existing
`focus-area-cache-diagnostics.json` input file. It is not an output path; the
command reads it when summarizing cache behavior.

To resume a compatible stalled GitHub publication, execute the same command
with `--resume-pending-publication`:

```text
ss-ai review publish-final-review --approved-findings-path "{{SESSION_STATE}}/approved-findings.json" --context-path "{{CONTEXT_PATH}}" --cache-diagnostics-path "{{SESSION_STATE}}/focus-area-cache-diagnostics.json" --repository-path "{{REPOSITORY_PATH}}" --output-directory "{{SESSION_STATE}}" --resume-pending-publication
```

Replace the placeholders from the table above and inspect standard output before
continuing. On success, continue with the phase-8 status; on failure, apply
[`error-recovery.md`](../error-recovery.md) without starting an ordinary replay. The native command
reports `recoveryArchivePath` for the timestamped archive of the prior journal.

`--resume-pending-publication` applies only to an existing output directory and
is mutually exclusive with `--discard-pending-review` and
`--resume-discarded-publication`. Use the exact approved inputs from the failed
run. The native publisher accepts a schema-v4 journal, recomputes
`publicationIntentDigest`, verifies live PR and draft authority, and reconciles
completed batches before continuing a stalled batch. It accepts an ambiguous
`startReview` when the review ID is absent and every finding remains pending,
or a clean finding prefix with at most one ambiguous or in-flight next finding.
Read-only live reconciliation adopts a matching receipt, including after a
cooldown and immediate pre-replay recheck, without discarding valid findings.
Invoke the resume at most twice for one stalled batch without forward progress
and at most `K + 2` times for a `K`-batch review. Stop and escalate when a limit
is exhausted.

Use `--resume-discarded-publication` only when the existing journal records a
failed GitHub batch whose draft was confirmed deleted and contains no
attempted reply, possible submission, in-flight operation, or other state that
escaped that draft. The batch-local resume preserves completed earlier batches
and restarts only the discarded batch. The native command validates this
condition, saves the exact previous journal to a timestamped sibling, and
reports its path as `recoveryArchivePath`. Do not move, edit, or delete
`publication-result.json` manually.

Do not use either resume switch for legacy, incompatible, or genuinely
non-resumable journals. In particular, never replay schema-v3 journals,
multiple ambiguous finding writes in one batch, contradictory receipts, or
conflicting live state. Preserve `publication-result.json` and guide the user
to inspect and submit or discard the pending review in the GitHub UI, or
reconcile an already submitted review manually.

The command consumes the full refreshed capture programmatically. Any agent inspection of its metadata or discussion uses [`query-pr-context.md`](query-pr-context.md); do not open the capture or substitute query results for `--context-path`. Handle the publication status and errors as phase 8 describes, without blindly replaying a write.
For GitHub, `MAX_GITHUB_COMMENTS_PER_REVIEW` is 20; reviews above that limit
publish in sequential batches. GitHub mutations are intentionally paced at two
seconds, with adaptive doubling to at most 30 seconds after throttling.
Sequential batches pause for 60 seconds, or 120 seconds after throttling, before
the command revalidates live PR authority.
Earlier batches submit as `COMMENT`; the final batch carries the remaining
findings, summary, and authorized verdict. GraphQL submission uses batched
`nodes(ids:)` thread readback, bounded delayed-commit polling with one `REVIEW_STATE` read per
poll, and submit-only retries on the same review ID with live authority and staged-draft
revalidation. Ambiguity remains sticky, and an accepted receipt is never
submitted again. The command reconciles the submitted summary, verdict,
findings, and thread identities, then performs reopen follow-ups after the
final batch without reopening when external comments follow our reply. Do not
ask the user to inspect the review or threads unless the command reports that
all supported recovery and reconciliation failed.
Explicit GraphQL throttles, including a secondary `was submitted too quickly`
refusal with a null mutation field, slow down and retry automatically in
process. Missing receipts for `startReview` or a finding write are reconciled
read-only against the pending review; after a cooldown, the command checks
again immediately before deciding whether to replay.

The last preflight read checks both live commits and discussion before any remote write. Changed evidence refuses publication; return to phase 7, revalidate the intervening delta and renew human approval when required. Never replace the checked capture just to satisfy this guard.

When a merge-decision record exists, append `--merge-approval-path "{{SESSION_STATE}}/merge-approval.json"`. The command validates the record's schema and binding to the PR and approved source commit before deriving the merge verdict. A true decision submits a GitHub approval or an approving ADO vote. Omit this argument only when no merge decision exists; resolve malformed or stale records rather than bypassing the check.

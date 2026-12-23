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

The command accepts `--publish-to-closed-pull-request`, `--merge-approval-path`,
`--tenant`, and `--now-utc`.
Use the switches only under the authority described in phase 8.

`--cache-diagnostics-path` names the pre-existing
`focus-area-cache-diagnostics.json` input file. It is not an output path; the
command reads it when summarizing cache behavior.

To recover a compatible interrupted GitHub publication, rerun the same command
without additional switches. Use the exact approved inputs from the failed
run, inspect standard output, and apply the phase-8 status. The native publisher
accepts a schema-v5 journal, recomputes `publicationIntentDigest`, reconciles
submitted and possibly submitted batches, and rebuilds unsubmitted batches.
It archives the prior journal to a timestamped sibling and reports the path as
`recoveryArchivePath` after freshness checks pass. Run it at most twice for one
stalled batch without forward progress and at most `K + 2` times for a
`K`-batch review. In a proactor handoff, repeat the destination-specific
`review check` ownership check before every re-run. Do not move, edit, or
delete `publication-result.json` manually.

Azure DevOps partial publications fail closed because comments and votes are
already visible and cannot be discarded. A GitHub re-run also fails closed for
an incompatible journal, a terminal result, contradictory live state, or a
different intent after any batch was submitted or may have been submitted.

The command consumes the full refreshed capture programmatically. Any agent inspection of its metadata or discussion uses [`query-pr-context.md`](query-pr-context.md); do not open the capture or substitute query results for `--context-path`. Handle the publication status and errors as phase 8 describes, without blindly replaying a write.
For GitHub, `MAX_GITHUB_COMMENTS_PER_REVIEW` is 20; reviews above that limit
publish in sequential batches. GitHub mutations are intentionally paced at two
seconds, with adaptive doubling to at most 30 seconds after throttling.
Sequential batches pause for 60 seconds, or 120 seconds after throttling.
Earlier batches submit as `COMMENT`; the final batch carries the remaining
findings, summary, and authorized verdict. GraphQL submission uses batched
`nodes(ids:)` thread readback, bounded delayed-commit polling with one `REVIEW_STATE` read per
poll, and submit-only retries on the same review ID. Ambiguity remains sticky,
and an accepted receipt is never
submitted again. The command reconciles the submitted summary, verdict,
findings, and thread identities, then performs reopen follow-ups after the
final batch without reopening when external comments follow our reply. Do not
ask the user to inspect the review or threads unless the command reports that
all supported recovery and reconciliation failed.
Explicit GraphQL throttles, including a secondary `was submitted too quickly`
refusal with a null mutation field, slow down and retry automatically in
process. During staging, ambiguous or transient failures can trigger bounded
clean rebuilds that discard only pending reviews authored by the authenticated
user. GitHub has no separate pre-submit finding-verification mutation. Once
submission starts, the publisher does not discard the draft during that run.

The last preflight read checks both live commits and discussion before any remote write. Changed evidence refuses publication; return to phase 7, revalidate the intervening delta and renew human approval when required. Never replace the checked capture just to satisfy this guard.

When a merge-decision record exists, append `--merge-approval-path "{{SESSION_STATE}}/merge-approval.json"`. The command validates the record's schema and binding to the PR and approved source commit before deriving the merge verdict. A true decision submits a GitHub approval or an approving ADO vote. Omit this argument only when no merge decision exists; resolve malformed or stale records rather than bypassing the check.

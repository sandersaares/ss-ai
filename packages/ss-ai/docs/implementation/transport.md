# Transport and authentication

## Responsibility

Transport executes provider requests without exposing credentials to workflow
records. The provider adapter supplies routes and payloads; transport controls
authentication, byte handling, and whether a request may be repeated.
See the [architecture](../implementation.md) for the surrounding boundaries.

## Native process and HTTP boundaries

GitHub runs `gh api` with explicit argument lists and UTF-8 byte capture.
Credentials remain inside `gh`. Query variables and write payloads travel
through stdin.

Azure CLI supplies only an OAuth access token for the Azure DevOps resource,
optionally forwarding the configured tenant. Native HTTP reads and writes
UTF-8 JSON so Azure CLI cannot alter Unicode content. Collection and repository
coordinates use escaped URL segments.

Isolated Azure Git fetches use the same OAuth acquisition and tenant binding.
The native process supplies a repository-URL-scoped bearer header through
invocation-only Git configuration in the child environment, not argv or files.
Fetches disable redirects and credential helpers; failure diagnostics redact
the token. GitHub fetches retain the GitHub CLI credential helper. Source
inventories never inherit the user's Git configuration or execute reviewed code.

Native processes have explicit working directories, environments, and
arguments. Windows command shims require the platform command processor;
untrusted payloads stay on stdin rather than in shell syntax. Output and error
pipes drain while stdin is written so large documents cannot deadlock.

## Recovery and replay

Read retries are bounded for transient faults. Explicit service rate-limit
refusals honor recovery guidance separately. Claim writes never retry an
ambiguous response. OAuth refresh applies only where repeating a request is
permitted.

HTTP replies retain status, normalized headers, and raw bytes until transport
classifies them. GitHub failures use captured CLI diagnostics and explicit
rate-limit evidence. GraphQL mutation errors retain bounded, credential-scrubbed
provider details for recovery. Neither path treats an uncertain write as permission to
try again; journal reconciliation belongs to the calling workflow.
GraphQL mutation responses with execution data, conflicting errors, or an
unreadable nonempty body remain ambiguous even when an HTTP status or diagnostic
reports a rate-limit refusal.
When an Azure retry-authorized write receives HTTP 429 and the wait is
interrupted, its journal retains the refusal because no next attempt began.

GitHub initial overview writes retry a rate-limit refusal only when a failed
response includes an HTTP refusal status and no partial-write evidence. An
unreadable nonempty body is uncertain. An interrupted wait retains the refusal
in the journal; a later uncertain response requires reconciliation instead of
replay.

Approval publication uses explicit single-attempt methods for both providers,
including ADO's reviewer PUT. The approval request is the final remote action:
a successful response finishes the operation, and request errors are reported
without automatic resend in that attempt. These methods do not wait and replay
a rate-limit refusal. ADO's vote request has no source-commit precondition.

Final review publication performs live capture and evidence checks before
remote writes and persists each effect's intent and outcome in the schema-v5
journal. GitHub treats pending drafts authored by the authenticated user as
disposable staging state. The publisher lists only that user's pending reviews
and may delete them before staging a clean batch rebuild. Ambiguous or
transient staging failures permit at most two rebuilds after the initial
attempt. GitHub does not verify staged findings before submission.

A lost or invalid GitHub submission response enters bounded read-only
`REVIEW_STATE` polling and reconciliation: the completed review must prove the
exact planned result before the command accepts it. A confirmed pending draft
authorizes a bounded submit retry on the same review. An accepted receipt
switches later recovery to verification-only mode. GraphQL execution errors and
partial responses remain ambiguous. Only an uncontradicted HTTP 422 is a
validation refusal; HTTP 403 retains the separate permission classification.
Once submission begins, the current run never discards the draft.

An ordinary re-run reconciles submitted, possibly submitted, and unsubmitted
GitHub batches without caller-selected recovery modes. It verifies submitted
batches, polls possibly submitted batches, and discards and rebuilds only
confirmed unsubmitted drafts. The prior journal is archived after freshness
checks pass. A different intent can proceed only when no prior batch submitted
or may have submitted. Azure DevOps fails closed after any attempted remote
write because its effects are immediately visible. GitHub follow-up reopening
uses read-only reconciliation and refuses automatic reopening after external
comments follow the set of journaled owned replies. Pending capture
reconciliation restores a thread's audited resolved fields only when a
journaled self-reopen accounts for the complete difference. Azure DevOps
approval is a separate journaled reviewer update that preserves `isRequired`;
its findings are already visible before the summary is posted.

# Journal transactions and selection

## Responsibility

The journal records selection intent and outcome so an interrupted command
cannot silently repeat a remote write. The selection state machine owns
transitions; storage owns transaction exclusion and complete publication.
See the [selection design](../design/review-selection.md) for user-visible rules.

## Wire records and workflow stages

The journal uses the current wire schema and ownership fields defined in the
[README journal schema](../../README.md#journal-and-result-schema). Typed validation checks
both structural and state-dependent requirements at read and write boundaries.
The workflow converts validated wire records to a private stage enum: claim
intents carry ownership and target data, while created reservations also carry
remote identifiers and a parsed deadline. The selection mode, claim
announcement, and optional Azure tenant remain part of that immutable persisted
scope across confirmation and replacement. Transitions change stages as
complete values; persistence converts them back to the current wire schema.
Attempts and diagnostics use nonzero PR identifiers while retaining numeric
JSON fields.

Confirmation, pre-publication checks, and completion derive reservation scope
from the validated journal at `--state-path` and verify the authenticated
identity before any claim effect. Ownership uses remote
comment/thread identifiers, author, session, and UUID, not surrounding prose.

`selecting` records precede enumeration; `claiming` precedes creation;
`claimed` contains identifiers and a check deadline; `activating` precedes the
activation update; `confirmed` records the sole-live-claim decision;
`abandoning` precedes deleting an active claim after its target closes;
`abandoned` records the closed-target abandonment;
`completing` precedes the completion update; and `completed` records the
observable completion marker. `discarding` precedes deletion. `noCandidate` is a
successful completed search, not an error fallback. `targetClosed` is an
output-only `review check` status and is never persisted as a journal status.
Only `claimed` can enter confirmation. Only `confirmed` can enter publication
verification, abandonment, or completion. Interrupted update or cleanup states
require human reconciliation.

Confirmation evaluates current candidate eligibility before activating a
reservation. Publication verification instead checks target availability and
active-claim ownership, without evaluating selection-only evidence such as
reviewer state or commit recency. Abandonment requires a closed target and
deletes only the ownership-checked active claim comment when present, leaving no
completion marker. Completion continues from the same owned reservation and
likewise does not reapply candidate eligibility.

## Transaction lifetime and publication

Acquire a retained sibling lock before checking whether the journal exists.
Keep it until the operation returns, including the preparation wait and all
remote side effects. Never unlink the lock. Persist through a unique
same-directory staging file and atomic replacement, permitting delete-sharing
readers on Windows. Retry only lock/sharing contention, never an entire
transaction. Each file operation allows 6,000 attempts at 50-millisecond
intervals, providing approximately five minutes for queued transactions.
Exhaustion remains an explicit contention failure. A failed staging write
leaves the old complete journal intact.

Holding the same lock across validation, waiting, and provider effects prevents
two local invocations from acting on the same journal concurrently. Remote
claims remain cooperative reservations rather than service-side locks.

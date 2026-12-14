# Runtime boundaries

## Responsibility

The runtime boundaries keep external effects explicit across all functional
areas. The executable supplies process, HTTP, and time implementations to the
command dispatcher. Tests supply fakes through the same interfaces; no
environment variable or compilation mode changes production decisions.
See the [architecture](../implementation.md) for the responsibility split.

## Time and waits

The clock boundary supplies wall-clock timestamps and waits. Selection uses
timestamps for commit recency, claim lifetime, and preparation deadlines.
Transport uses the same boundary for rate-limit recovery, and journal storage
uses it for contention waits. Tests control observations and advance time
without real sleeps, preserving the production decision paths.

Offset-bearing service timestamps represent instants. Normalize them before
comparison and persist preparation deadlines in a form that another invocation
can parse. Round remaining preparation time upward so confirmation cannot run
before its deadline.

Jiff `Timestamp` represents instants; fixed `std::time::Duration` values express
elapsed policy intervals rather than calendar arithmetic. The service parser
checks the RFC 3339 shape before Jiff parses the timestamp because the broader
ISO syntax accepted by Jiff is not the service evidence contract. Wire deadlines
use an explicit UTC offset for schema-3 interoperability.

The production clock obtains timestamps through Jiff and delays through `tick`.
A local current-thread Tokio runtime drives each delay, keeping the command and
its injectable clock interface synchronous. This confines the asynchronous
timer driver to the wait boundary rather than introducing a runtime requirement
into the selection state machine or its fakes.

## Shared files

Retained sibling locks coordinate file and multi-file transactions with
PowerShell consumers. Resource locks support shared readers, exclusive writers,
and nonblocking acquisition for optional maintenance. Owners keep the lock
through the complete operation and never remove its file. Contention retries
are bounded and do not replay a transaction. Resource locks use the review
workflow's short contention budget; file transactions retain the longer budget
needed for provider operations.

Creation commands use the standard `open` entry points to establish missing
parents. Continuation, read-only, and existing-state commands use
`open_existing_parent` on resource locks and file transactions so a mistyped
path cannot create unrelated state. `require_existing_directory` provides the
same fail-fast check when an operation must inspect or canonicalize a directory
before it acquires a lock or transaction.

## Errors and command output

Errors preserve contextual causes through `ohno`. A classified failure carries
the strongly typed `ErrorKind` recovery category independently of its human
explanation. `ErrorKind` serializes to camelCase for CLI stderr prefixes and
JSON diagnostics. Human-readable details and backtraces are not structured
handoff data.

The assessment package uses distinct internal error types for rejected source
and judgment invariants. Its aggregate preserves classified causes when review
operations convert failures to application errors. Wrapped internal error types
are implementation details, not API contracts. Tests assert the outer recovery
category, public error shape, and preserved observable state rather than
inspecting a wrapped source type.

The command dispatcher returns the entire result only after its operation
completes. The executable writes that result to stdout, while failures go to
stderr with a failing exit status. Help and version output bypass JSON
serialization. Credentials never belong in results, journals, or diagnostics.

Commands emit compact JSON within the shared output budget. Larger values use
atomic, pretty-printed spill files whose descriptors report byte and line
limits. The spill reader pages source bytes without splitting UTF-8 scalar
values, then shrinks a page until its serialized response also fits the budget.
This keeps ordinary line ranges useful while handling one-line JSON values.

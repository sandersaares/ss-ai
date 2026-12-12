# `arty_mio` design

`arty_mio` integrates Mio's operating-system readiness notifications into the
Arty async runtime. Rather than wrapping sockets in runtime-owned async I/O
types, it enforces a strict separation between *event observation* and
*endpoint ownership*: Arty observes operating-system readiness and wakes tasks,
while application and transport code keeps direct ownership of every Mio
source and drives all protocol I/O, framing, retry, and cancellation semantics
itself.

## Concepts

- **Arty worker**: A dedicated thread that runs one slice of an Arty runtime
  and hosts at most one `MioDriver`.
- **Driver**: The Mio event observer that owns a worker's registrations and
  delivers operating-system readiness to that worker.
- **Source**: Any Mio `Source` (such as a TCP or UDP socket) whose readiness
  the operating system can report.
- **Readiness**: An operating-system hint indicating that an I/O operation in a
  given direction may now make progress, rather than proof that an operation
  has completed or will succeed.
- **Registration**: A `Registered<S>` handle that binds one owned source to the
  worker driver observing its readiness.

## Worker selection and relocation

`MioContext` is a cloneable, `ThreadAware` handle that carries an optional
stored attachment to a worker driver alongside shared driver discovery for
its runtime.
A clone copies its stored driver attachment when the clone is created.

When `MioContext::register` is called, it resolves a target driver in priority
order:

1. A driver attached to the calling worker thread, keeping worker-local
   registrations on the executing worker without requiring global state.
2. The context's stored attachment, allowing code running on a non-worker
   thread (such as a blocking helper) to register against a known worker as a
   fallback.

Using the calling worker's driver for a registration does not overwrite the
context's stored attachment. If neither lookup finds a driver, registration
fails with an opaque `RegisterError` whose display output and `Error::source()`
chain preserve the inner error cause.

When Arty relocates a `MioContext` across workers via `ThreadAware::relocate`,
Arty performs a nonblocking, best-effort lookup during relocation. On success,
only the relocated context takes the destination driver attachment; on
failure, it keeps its previous attachment rather than blocking handoff.
Existing registrations remain on their original drivers.

## Source ownership

`MioContext::register` takes ownership of a `Source + Send + 'static` and runs
Mio's registration callbacks synchronously on the calling thread.

- On success, the returned `Registered<S>` owns the source, exposes its
  assigned Mio `Token`, and grants shared (`source`) and exclusive
  (`source_mut`) borrows while the driver remains open.
- On failure—whether due to an unattached context, a closed driver, token-space
  exhaustion, or a native Mio registration error—`register` consumes and drops
  the source and returns `RegisterError`.

The caller constructs the source, executes every I/O operation directly through
those borrows, and owns all decisions around partial transfers, cancellation,
and protocol errors. Driver shutdown never takes or drops the source; ownership
remains with `Registered<S>` until the registration handle is dropped. The
caller must drop the registration handle to release the kernel slot.

## Readiness contract

Read and write readiness are tracked independently. Each direction supports at
most one pending waiter at a time, allowing full-duplex protocols to wait on
read and write readiness concurrently without interfering with one another.
Polling a direction with a new waker may replace that direction's pending
waiter, but never disturbs the opposite direction.

Callers follow a try-then-wait loop:

1. Attempt the nonblocking operation directly on the source.
2. If the operation returns `io::ErrorKind::WouldBlock`, poll readiness for
   that direction.
3. Once readiness arrives, retry the operation.

A readiness result remains subject to the borrowing rule under **Shutdown and
closure**.

This means that readiness describes progress potential rather than an operation
result. A notification therefore does not itself establish that an I/O operation
has completed successfully, and callers must still perform the operation to
learn its outcome.

Readiness is strictly a progress hint, not an operation result. Spurious
wakeups can occur, a retry may encounter `WouldBlock` again, and repeated
notifications for the same direction coalesce into a single pending signal.
Cancelling or dropping a readiness wait removes neither the source nor its
registration—the caller may immediately retry, start another operation, reuse
the source, or drop `Registered<S>`.

## Shutdown and closure

Driver shutdown closes the worker's registration set. New registrations fail
with `RegisterError`; fresh `source()` / `source_mut()` borrows fail with
`RegistrationClosed`. Borrows already acquired before shutdown began may
continue for their normal Rust lifetime, because the driver never accesses or
drops the source.

If the driver recorded a readiness signal for a direction before closure, one
subsequent poll in that direction may still consume that signal and return
`Ok(())`. Every poll after that—and any poll in a direction with no recorded
signal—returns `RegistrationClosed`.

Because shutdown can run concurrently with caller tasks, a successful readiness
poll does not guarantee that an immediately following `source()` or
`source_mut()` call will succeed. Native socket and protocol errors continue to
surface through the caller's own I/O operations.

## Driver failures and telemetry

Registration errors (`RegisterError`) and socket I/O errors return directly to
the caller that triggered them. By contrast, failures that compromise the
worker's event loop—such as an unrecoverable Mio poll error or a native
deregistration failure that `Registered::drop` cannot return—affect every task
relying on that worker's driver. `arty_mio` promotes these into fatal driver
failures reported to Arty, initiating coordinated runtime shutdown. If a
secondary driver's helper thread panics, that panic propagates when Arty shuts
the driver down.

`MioOptions` names two providers. The **options provider** returns driver
configuration. The **telemetry provider** returns an `observed::Sink` for
lifecycle and failure telemetry, defaulting to a no-op sink. If the options
provider returns an error, driver setup fails before registering any source;
if the telemetry provider returns an error, driver setup fails without
emitting a partial configuration. Steady-state successful registrations,
readiness notifications, polls, and I/O operations emit no telemetry events.

## Scope

`arty_mio` provides source registration, readiness delivery, and driver
lifecycle integration. It intentionally excludes DNS resolution, protocol
framing, TLS negotiation, retry policy, and completion-based I/O abstractions.
Higher layers build those policies directly on top of `Registered<S>`.

## Design tenets

- **Keep source ownership with the caller**: the runtime observes readiness and
  wakes tasks; callers own the endpoint and its protocol state.
- **Keep read and write readiness independent**: full-duplex progress must not
  serialize or clobber waiters across directions.
- **Treat readiness as a hint, never completion**: callers always drive I/O
  through try-then-wait loops resilient to spurious wakeups.
- **Scope relocation to future registrations**: relocating a context guides new
  registrations without migrating live handles across workers.
- **Present one contract across driver roles**: primary and secondary Arty
  drivers expose identical public semantics.
- **Keep local errors local, and escalate driver failures**: return
  registration and operation failures to the caller, and promote unrecoverable
  driver failures to coordinated runtime shutdown.

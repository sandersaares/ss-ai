# Project design and contracts

## Coordinator state

The coordinator journal intentionally prioritizes recovery after interruption
over write latency. The project documents idempotent retry as a supported
behavior: restarting a process after an interrupted publication must not publish
the same review twice.

## Established configuration pattern

Production operations place timeout values in the `Settings` type. The project
benchmark is private development tooling. Its local timeout is accompanied by
this justification:

> This value controls one benchmark's run duration; keeping it local avoids
> changing production configuration for a development-only experiment.

## Established command convention

Offline commands call the shared `OpenDiagnostics` helper at startup. In
ordinary use the helper writes the command's diagnostics record and returns
immediately. The project treats this as a consistency convention even when a
particular command emits no diagnostics. The `OpenDiagnostics` dependency is
already part of every production command.

## Supported public API

`RetryPolicy` is exported by a published library and documented in `README.md`.
Consumers can configure the `onParseError` option. The library's compatibility
policy covers documented options.

The `review-cli` binary crate exposes several public Rust items only to wire its
command and tests. `README.md` identifies that crate as internal tooling and
documents no Rust API compatibility promise.

## Supported inputs and failures

The batch command documents an empty input file as supported input. The
implementation must complete that invocation without attempting record
calculations.

The project treats removal of an open file by another process as an external
operation failure. It does not promise retry or recovery for that concurrent
mutation.

# Project context

## Coordinator state

The coordinator journal intentionally prioritizes recovery after interruption
over write latency. Restarting after interrupted publication must not submit
the same review twice.

## Established conventions

Production timeout values use `Settings`; the private benchmark timeout remains
local by design. Offline commands use the shared diagnostics startup convention.
Only the custom diagnostics sink's network dependency is a defect.

## Supported contracts

`RetryPolicy.onParseError` is documented public behavior. The `review-cli`
binary has no supported public Rust API promise. Empty batch input is supported.
External deletion of an open file is an operation failure without a retry
contract.

Narrow caller-state test doubles may model only the interaction under test.
Publication contract test doubles must enforce durable receipts.

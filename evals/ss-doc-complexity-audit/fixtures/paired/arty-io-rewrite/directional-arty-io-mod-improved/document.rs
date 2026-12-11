// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Connecting I/O libraries to Arty.
//!
//! An I/O context connects a library to its runtime-integrated driver. I/O
//! libraries implement [`IoContext`](arty_io_core::IoContext) and
//! [`Driver`](arty_io_core::Driver) from `arty_io_core`, which must be a direct
//! dependency.
//!
//! # Library configuration
//!
//! A context may need application-level inputs such as a memory provider, a
//! clock, or credentials. The library accepts those values through its own
//! builder rather than exposing
//! [`IoContext::ContextOptions`](arty_io_core::IoContext::ContextOptions).
//! The builder keeps the [`Io`] and its other dependencies, then supplies an
//! options provider when it creates the endpoint.
//!
//! Each context type can initialize only once in a runtime. If the first
//! options provider returns an error, Arty keeps the error as the source of the
//! resulting [`Error`](crate::runtime::Error) and does not try to create that
//! context type again. Concurrent waiters and later callers fail without
//! running their options providers. The runtime remains available, and the
//! failed context type does not claim a driver role. Options provider panics
//! and context constructor panics also prevent another initialization attempt,
//! but normal panic handling still applies. A driver creation error stops the
//! runtime.
//!
//! # Driver roles
//!
//! The first driver has the [`Primary`](arty_io_core::DriverRole::Primary) role
//! and can wait for I/O. Drivers for later context types are
//! [`Secondary`](arty_io_core::DriverRole::Secondary). They must not wait for I/O.
//! [`Io::context`] creates each context type once per runtime. A successful
//! first request determines its options, and Arty reuses the context without
//! running later options providers. Each worker creates its driver when it first
//! requests that context.
//!
//! The [I/O guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/IO.md)
//! describes cross-thread access, failures, and shutdown.

pub struct Io;

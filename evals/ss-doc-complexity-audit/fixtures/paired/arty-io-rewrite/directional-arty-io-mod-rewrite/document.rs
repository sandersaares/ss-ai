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
//! The builder retains the [`Io`] and its other dependencies, then supplies an
//! options provider when it creates the endpoint.
//!
//! Each context type has one initialization attempt per runtime. The first
//! provider either establishes the context options or exhausts initialization
//! for that type. If the provider returns an error, Arty preserves the error as
//! the source of the resulting [`Error`](crate::runtime::Error). Concurrent
//! waiters and later callers then fail without invoking their providers, while
//! the runtime remains healthy and the failed type does not claim a driver
//! role. Provider and constructor panics also exhaust initialization. A driver
//! creation error stops the runtime.
//!
//! # Driver roles
//!
//! The first driver has the [`Primary`](arty_io_core::DriverRole::Primary) role
//! and can wait for I/O. Drivers for later context types have the
//! [`Secondary`](arty_io_core::DriverRole::Secondary) role and must not wait for I/O.
//! [`Io::context`] creates each context type once per runtime. A successful
//! first attempt determines its options, and Arty reuses the context without
//! invoking later providers. Each worker creates its driver when it first
//! requests that context.
//!
//! The [I/O guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/IO.md)
//! describes cross-thread access, failures, and shutdown.

pub struct Io;

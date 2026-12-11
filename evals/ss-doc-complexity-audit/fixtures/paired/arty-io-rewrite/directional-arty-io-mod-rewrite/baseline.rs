// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Connecting I/O libraries to Arty.
//!
//! An I/O context gives an I/O library access to its driver, and the driver processes the I/O
//! requests of that library. I/O libraries implement [`IoContext`](arty_io_core::IoContext) and
//! [`Driver`](arty_io_core::Driver) from `arty_io_core`, and must add that crate as a direct
//! dependency.
//!
//! # Library configuration
//!
//! A context can need inputs such as a memory provider, a clock, or credentials. The library
//! accepts them through its own builder as application-level values, such as `OpaqueMemory`,
//! instead of exposing [`IoContext::ContextOptions`](arty_io_core::IoContext::ContextOptions).
//! The builder keeps the [`Io`] and the other dependencies. When it builds the endpoint, it
//! passes a provider that assembles the context options to [`context`](Io::context). Arty calls
//! the provider only if it needs to initialize the context. The provider returns
//! options or a boxed error. An options error does not stop the runtime, claim a
//! driver role, or cache failure. A later call can try again. A driver creation
//! error stops the runtime.
//!
//! # Driver roles
//!
//! The first driver has the [`Primary`](arty_io_core::DriverRole::Primary) role
//! and can wait for I/O. Drivers for later context types have the
//! [`Secondary`](arty_io_core::DriverRole::Secondary) role and must not wait for I/O.
//! [`Io::context`] creates each context type once per runtime.
//! The first successful initialization determines the context's options.
//! Arty skips the options provider when it reuses the initialized context.
//! Each worker creates its driver when it first requests that context.
//!
//! The [I/O guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/IO.md)
//! describes cross-thread access, failures, and shutdown.

pub struct Io;

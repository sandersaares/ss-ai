// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Provides access to an Arty runtime's I/O contexts.
///
/// Obtain this value from [`Context`](crate::task::Context) and pass it to an
/// I/O library's endpoint builder. The library keeps the concrete context and
/// options types private. The worker assignment of a clone is frozen when it
/// is created. [Relocation](crate::core::ThreadAware) updates that assignment
/// within the same runtime. Access fails when the assigned worker is no
/// longer available. A non-worker thread can call [`context`](Self::context),
/// which blocks while the assigned worker handles the request.
#[derive(Clone)]
pub struct Io {
    runtime: IoRuntime,
}

impl Io {
    /// Resolves the runtime's context of type `C`.
    ///
    /// An I/O library calls this method internally, and keeps `C` and its options out of its
    /// public API.
    ///
    /// The first request for a context type runs its `options_provider`.
    /// Success sets the options for every worker in the runtime. If the options
    /// provider returns an error, Arty keeps it as the source of the returned
    /// [`Error`].
    ///
    /// An options provider failure is permanent for that context type, and Arty
    /// will not try to create it again in this runtime. The runtime continues
    /// to run. Concurrent waiters and later callers receive a non-fatal error
    /// without running their options providers, and the context type does not
    /// claim the primary driver role. An options provider panic or context
    /// constructor panic also prevents another initialization, but the panic
    /// still follows the normal panic handling policy. Calls that reuse a
    /// ready context do not run their options providers.
    ///
    /// While Arty runs the options provider, a nested context request can reuse
    /// a driver that is ready on the worker identified by this `Io` value's
    /// thread coordinate. It can also observe an already-failed context type
    /// without stopping the runtime. A nested request that must initialize
    /// another driver returns an error and requests runtime shutdown.
    ///
    /// Arty moves the options provider to the worker identified by this `Io`
    /// value's thread coordinate. For a call from a thread that does not run an
    /// Arty worker, this call blocks until the assigned worker finishes the
    /// request.
    ///
    /// # Errors
    ///
    /// - The runtime is shutting down.
    /// - This `Io` value does not belong to an active worker.
    /// - Another Arty async worker, of this or a different runtime, calls this method.
    /// - A nested context request needs to initialize another driver. Arty then
    ///   also requests runtime shutdown.
    /// - `options_provider` returns an error, or initialization for this context
    ///   type already failed. Neither case stops the runtime.
    ///
    /// A driver error stops the runtime. When a call from outside an Arty worker
    /// reaches a panicking options provider or context constructor, the worker
    /// and runtime stop, and the call returns an error instead of the panic
    /// payload. That path does not use the task panic hook.
    ///
    /// # Panics
    ///
    /// Panics from `options_provider`, context construction, and broken internal
    /// assumptions propagate when this call runs directly on the assigned Arty
    /// worker. An uncaught task panic then follows the runtime's task-panic
    /// policy.
    pub fn context<C>(
        &self,
        options_provider: impl FnOnce() -> Result<C::ContextOptions, Box<dyn std::error::Error + Send + Sync>> + Send + 'static,
    ) {
        unimplemented!()
    }
}

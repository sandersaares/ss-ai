// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Access to the I/O contexts of an Arty runtime.
///
/// Get it from [`Context`](crate::task::Context), and pass it to the endpoint builder of an I/O
/// library, which keeps its concrete context and option types private. A clone keeps the worker
/// assignment. [Relocation](crate::core::ThreadAware) to another worker of the same runtime moves
/// the assignment there. If the thread of the assigned worker attaches again, a clone reaches the
/// new worker, unless the thread now records another NUMA node. Context access then fails, as it
/// does after the worker is gone. A thread outside Arty can call [`context`](Self::context) on a
/// clone. The call blocks that thread until the assigned worker responds.
#[derive(Clone)]
pub struct Io {
    runtime: IoRuntime,
}

impl Io {
    /// Returns the runtime's context of type `C`, creating it on the first request.
    ///
    /// An I/O library calls this method internally, and keeps `C` and its options out of its
    /// public API.
    ///
    /// `options_provider` creates the configuration for a new context. It
    /// returns the options or a boxed, thread-safe error. Arty preserves that
    /// error as the source of the returned [`Error`]. Arty calls the provider
    /// only when it attempts the runtime's first initialization of `C`.
    ///
    /// Arty creates each context type once per runtime. The first successful
    /// initialization determines that context's options. Calls that reuse an
    /// initialized context do not call their options providers.
    ///
    /// # Errors
    ///
    /// - `options_provider` returns an error. This does not stop the runtime, does
    ///   not claim the primary driver role, and a later call can retry.
    ///
    /// A driver error stops the runtime. When a call from outside an Arty worker
    /// reaches a panicking options provider, the worker stops and the call
    /// returns an error instead of the provider's panic. That path does not use
    /// the task panic hook.
    ///
    /// # Panics
    ///
    /// Panics from `options_provider` and broken internal assumptions propagate
    /// when this call runs directly on the assigned Arty worker.
    pub fn context<C>(
        &self,
        options_provider: impl FnOnce() -> Result<C::ContextOptions, Box<dyn std::error::Error + Send + Sync>> + Send + 'static,
    ) {
        unimplemented!()
    }
}

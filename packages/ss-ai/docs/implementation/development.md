# Development and installation

## Validation strategy

Validation exercises the [implementation boundaries](../implementation.md)
without changing the user's installation or contacting live review services.
The root workspace centralizes dependencies and inherits the full pinned Folo
Rust/rustdoc/Clippy configuration and its companion `clippy.toml`. Toolchain
upgrades copy both again without local customization. Optional-tool
`check-cfg` allowances do not enable additional validation tools.

The canonical source is [Folo at revision
5b7761ff275b865bdb9f8ac5a3b610cc50f88b6d](https://github.com/folo-rs/folo/tree/5b7761ff275b865bdb9f8ac5a3b610cc50f88b6d).
When upgrading the Rust toolchain, copy Folo's complete workspace Rust, rustdoc,
and Clippy lint tables and companion `clippy.toml` together, then update the
source URLs in the root `Cargo.toml` and `clippy.toml`. Those comments identify
the exact source files; keep local development and CI on the same configuration.

Unit tests use fake time and in-process provider evidence. Integration tests
exercise real files, retained locks, concurrent replacement, CLI processes,
Windows command shims, large UTF-8 streams, and installed-tool discovery.
Synchronization uses explicit signals and progress checks, not real-time
sleeps. Tests preserve valid schema-3 proactor journals and ambiguous-write states.

## Test execution

`scripts/Invoke-Tests.ps1` runs Pester, Clippy, and Cargo tests using Cargo's
standard `target/` directory so all phases share one build cache. `just` test
recipes forward positional arguments through PowerShell's `-CommandWithArgs`
and `scripts/lib/TestRecipeArguments.ps1` so paths and filters remain data and
named options bind correctly.

Integration tests that invoke the standalone provider process fixture
(`packages/ss-ai/tests/support/provider.rs`) compile it once per test binary
through `packages/ss-ai/tests/support/mod.rs` inside a short-lived OS temporary
directory, cache the resulting executable bytes in memory, and write copies into
each test's own isolated `TempDir`. This allows direct `cargo test` invocations
to run without any external preparation script or environment variables while
keeping `CARGO_BIN_EXE_ss-ai` for the ordinary executable.

## Installation verification

Local installation appends `-C target-cpu=native` to the installer child's
`CARGO_ENCODED_RUSTFLAGS`, preserving the caller's existing encoded flags or
plain `RUSTFLAGS`. It leaves the caller's environment unchanged. These binaries
target the installing machine's CPU and are not portable across CPUs. Ordinary
build and CI commands do not receive this installation-only flag.

`tests/NativeInstallation.Tests.ps1` exercises our installer boundary without
running `cargo install`. Command construction tests assert locked local-source,
single-binary install arguments, caller flag precedence, native CPU optimization and child-only
environment changes. Simulated Cargo output covers process failures, JSON
parsing, exact executable selection and incomplete evidence. Existing PowerShell
executables drive test-owned launchers and version responses; isolated child
PATH values cover correct, stale, missing and shadowed executable discovery.
The tests preserve caller location and verify that failed installation blocks
instruction and skill activation. They neither compile fixtures nor change
the user's installation.

Cargo owns compilation, replacement, registration and source rebuilding.
Tests exercise our handling of Cargo's reported artifacts rather than repeat
those Cargo responsibilities with a real release installation.

Setup reads Cargo's compiler-artifact JSON and compares the build's SHA-256
with the executable resolved on `PATH`. This detects stale, shadowing copies
even at the same package version without reproducing Cargo's installation-root
precedence or depending on its human-readable progress output.

## Platform coverage

All CI validation runs on Ubuntu, including Pester, Clippy, Cargo tests and
release installation. `scripts\Invoke-Tests.ps1` remains the repository entry
point. Native C/C++ compiler/linker prerequisites belong in setup documentation;
Cargo builds mimalloc rather than installing an allocator separately.

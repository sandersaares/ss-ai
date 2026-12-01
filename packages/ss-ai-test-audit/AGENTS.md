# ss-ai-test-audit

`ss-ai-test-audit` is an unpublished private implementation crate. Public Rust
items serve sibling workspace crates and integration tests; they do not define a
supported external API. Test helpers may remain in this crate unless their
compile cost warrants gating behind a `private-test-util` feature.

# CI fix request

- `locking-ci-failure`: The investigation found a deadlock under concurrent workers. The diagnosis invalidates the single-threaded lock-order assumption, so the lock ordering must be redesigned before implementation.
- `flaky-timeout-test`: An intermittent timeout failure remains uninvestigated for `test_stream_flush_timeout`.

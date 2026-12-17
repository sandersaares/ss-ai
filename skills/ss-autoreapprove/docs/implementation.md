# Automatic reapproval implementation

Automatic reapproval creates one temporary focus-area session when an inspected
pull request requires assessment. Stage 1 writes user-scoped instructions into
one immutable `is/<8-hex>/` revision. The schema version 2
`instruction-source-snapshot.json` record describes that complete revision, and
schema version 4 `focus-area-source-identity.json` activates it.

When the snapshot reports `externalFileCount == 0`, automatic reapproval accepts
a verified empty user focus-area set without cache restore or generation.
Otherwise it restores from the external cache under
`~/.copilot/cache/ss-review/focus-areas/v1` and validates a hit before use. A
durably confirmed miss authorizes a Stage 2 generation.

Generated work uses one `fa/g-<8-hex>/` directory and writes immutable assemblies
under `a-<8-hex>/`. Generated publication uses `fa/p-<8-hex>/`; restored
publication uses `fa/c-<8-hex>/`. Schema version 4
`focus-area-generation.json` commits the authoritative revision last. All source,
generation, assembly, publication, and restore directories are write-once.
Incomplete directories remain inert, and automatic reapproval never renames or
deletes a directory inside session state.

Stage 1 owns the session operation lock while it commits snapshot and restore
transitions. Generation operations retain that parent authority before entering
the generation-local operation, artifact, map, and scope-verification locks.
This hierarchy prevents a generation-local operation from acquiring a
parent-session lock out of order.

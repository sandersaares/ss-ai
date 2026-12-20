# Worker inputs

Each prepare command publishes a manifest-scoped directory. The directory binds
verified `SOURCE_ROOT`, `PINNED_COMMIT`, `SOURCE_GENERATION`, the upstream sealed
artifact digest, and all item paths in `manifest.json`.

Assignments reference immutable `inputs/<item-id>.json` files and one private
`outputs/<item-id>/` directory. They also carry the installed skill root and the
absolute `ss-ai` executable. Workers do not read shared queue claims or mutate a
runtime dispatch ledger.

A normal phase worker writes exactly one private manifest-bound
`outputs/<item-id>/attempt-<n>.json`. An adjudication worker writes its
merge-only draft to the assignment's `outcome.json`, then the coordinator
passes that exact draft path to ingestion or consolidation. Ordinals are unique
for each launch. Exclusive publication rejects a duplicate path instead of
overwriting an earlier attempt.

The coordinator runs the phase status command and then the aggregate command.
Status reports completed, missing, and invalid item IDs. Aggregation selects the
first valid attempt for each item and publishes its phase output once. Existing
aggregates remain authoritative during resume and late worker files have no
effect.
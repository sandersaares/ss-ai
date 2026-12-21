# Panic policy

Production Rust may not panic for recoverable input failures.

# Panic propagation

When a caller relies on the panic policy, preserve the error through every
operation in the batch.

# Batch state consistency

The batch state must change atomically with each accepted item.

# Record progress durability

After durable state advances, preserve enough progress to resume without
reprocessing an accepted item.

# Normative linkage

Apply the [normative API requirement](normative/reference.md) to public paths.

# Operational notes

Use the local build cache for fast experimentation. This section configures
the development machine and does not define reviewable product policy.

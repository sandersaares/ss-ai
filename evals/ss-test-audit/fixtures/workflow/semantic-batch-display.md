# Classification batch

Audit: `semantic-evidence-audit`
Fingerprint: `1111111111111111111111111111111111111111111111111111111111111111`

Subject scope `library` governs the repository root. Each exported test is an
external consumer of that subject; preserve that pair in `testPerspectives`.

Contract authority rule `publicRuntimeDocs` accepts public runtime behavior
wording and rejects private implementation choices as promises.

## A000001 — round trip

```rust
assert_eq!(parse(emit(values)), values)
```

Evidence `E0123456789ab-1`: emit followed by parse preserves the ordered set
of input values.

## A000002 — exact spelling

```rust
assert_eq!(emit(values), "0-3")
```

Evidence `E0123456789ab-2`: the emitter may use any nonempty parseable spelling
that represents the input.

## A000003 — compound predicate

```rust
assert!(parse(emit(values)) == values && emit(values) == "0-3")
```

This one source predicate independently observes the round trip governed by
`E0123456789ab-1` and the spelling family governed by
`E0123456789ab-2`.

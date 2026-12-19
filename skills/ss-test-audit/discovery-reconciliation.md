# Discovery and reconciliation guide

Use this guide during Stage 2, candidate review, or scanner diagnostics. The always-loaded stop gates and runner procedure remain in [SKILL.md](SKILL.md#stage-2-inspect-inventory-and-cross-check-discovery).

# Scanner inventory rules

Reconcile native records against the audited runner list:

Run discovery in a checkout or isolated copy whose bytes match the immutable
snapshot. The live worktree may differ from a pinned Git head. If no matching
environment is available, record a limitation rather than discover a different
revision.

Select a platform-matched runner manifest. Use WSL for Linux-specific scope from
Windows when available. Verify the runner and invoke list or discovery mode;
do not execute arbitrary suites or install a missing tool.

| Source form | Inventory rule |
| --- | --- |
| Rust parser-backed attributes and predicates | Include `#[test]`, recognized test attributes, assertions, panic expectations, test-owned `static_assertions` checks including `assert_eq_size!`, and direct failure branches. |
| Compile-only generic helper | Count the call site that instantiates an empty helper with trait bounds, not the helper declaration. |
| Fallible value access | Export `fallibleValueCheck` and judge individually. A standalone `.expect(...)` on an extracted API value can observe presence; lock, pointer, join, ownership, and fixture extraction remain setup. |
| Candidate callback or control flow | Use `candidateRole: "observation"` for a genuine observation; native code derives its included disposition. Exclude `fixtureSetup`, `faultInjection`, or `cleanup` through correction. Do not count a consumed injected fault twice. |
| Discarded `unwrap_err()` or `expect_err(...)` | Count once at extraction, including a named binding followed immediately by `drop` or `std::mem::drop`. Do not add another site when later code consumes the error. |
| Test-local trait or callback implementation | Review deliberately. A failure stimulus for the subject requires correction; callback argument or behavior checks remain observations. |
| Public trait method example | Treat public trait structure as provenance, then independently judge whether source wording is normative and applicable. |
| Ordinary `.unwrap()` | Treat it as setup. Rustdoc display-only `.unwrap()` never contributes a site. |
| Rustdoc example | Preserve complete `rustExample` or `rustPublicExample` evidence but exclude the example from test and assertion inventory. |
| Panic helper such as `assert_panics` | Count once; do not count the deliberately triggered inner panic again. |
| Mock `.withf(...)` | Export `mockArgumentCheck`; export explicit `.times(...)` separately as `mockCallCount`. Unconditional return setup creates no predicate and argument matching does not imply cardinality. |
| `mockPredicateCrossCheck` | Any source-marker versus inventoried-predicate count mismatch is an inventory omission blocker. |
| C#, Java, JavaScript, TypeScript, Python, Go, Kotlin, PowerShell | Apply deliberately narrow native text patterns; do not infer broader syntax. |
| Multiline synchronization extraction | Recognize a proven `Mutex`, `RwLock`, or `JoinHandle` receiver, including fields typed in the current impl, and exclude it with diagnostics. |
| Unsupported language | Keep source text searchable but omit test and assertion inventory. |
| Rust parse rejection | Use the Rust text fallback and retain the parser diagnostic. |
| Test-owned `Drop` panic | Exclude a panic that only drives expected unwind; keep assertions in the callback and confirm callers semantically when static links cannot. |

The native scanner links shared Rust assertions only through direct
AST-visible free-function or qualified-path calls. It does not infer callers
from declarations, method calls, trait callbacks, comments, or substring
matches. Preserve native links and use agent-owned `callingTestIds` only after
confirming an indirect caller.

# Traversal, symlinks, and conditional assertions

Ordinary traversal skips generated and tool-state directories such as `target`, `node_modules`, and build output. An explicit source scope can select such directories. `.git` is administrative data and cannot be selected.

Reject a symbolic link supplied as the scope. Do not follow nested symbolic links; retain the native omission diagnostic as a coverage limit.

Treat `conditionalAssertion` as coverage metadata and continue classification. Record effective `cfg` or `cfg_attr(..., cfg(...))` only when it changes interpretation. `cfg_attr(coverage_nightly, coverage(off))` does not gate the owner and does not produce `conditionalAssertion`.

# Candidate disposition and initialization corrections

Review every candidate page before semantic batching:

| `candidateRole` | `candidateDisposition` | Action |
| --- | --- | --- |
| `observation` | `included` (derived) | Keep in the denominator and classify semantically. |
| `fixtureSetup` | `excluded` (derived) | Write a correction for the active revision and reinitialize. |
| `faultInjection` | `excluded` (derived) | Write a correction for the active revision and reinitialize; preserve downstream recovery observations. |
| `cleanup` | `excluded` (derived) | Write a correction for the active revision and reinitialize. |

Bind each strict [inventory-corrections.schema.json](schemas/inventory-corrections.schema.json) entry to the exact path, line range, and scanner expression. Native code derives the active repository revision and excluded disposition. State why the source is not an audited predicate. Corrections remove exact ambiguous assertion candidates only; they cannot add missing tests or reinterpret an existing inventory.

Native `reinitialize` reuses the source profile, repository, scopes, and pinned
selection. It replays only classifications and caller IDs with source-identical
test identities. Review excluded accepted rows and remaining work in its
receipt. Source-mismatched work requires new classification with fresh
evidence.

Do not change a fixture false positive into `Incidental` to finish a batch.

# Inventory discrepancy recovery

Confirm an ordinary runner-only test without a native row before treating it as a missing test. Do not mistake an untouched neighboring test, deleted-test provenance, or Rustdoc runner row for a selected-inventory omission.

| Discrepancy | Required recovery |
| --- | --- |
| Confirmed missing test row, phantom test, or phantom assertion | Preserve the state, stop before classification or report, and wait for a corrected scanner. Run a fresh `initialize` at the same source revision and reselect evidence for every listed source key. |
| Confirmed `mockPredicateCrossCheck` mismatch | Preserve the state and stop as an inventory omission, even when runner test lists match. |
| Proven fixture false positive | Preserve state, create an exclusion correction, run `reinitialize` into a new empty state directory, and replay only source-identical semantic work with fresh evidence handles. |
| Ambiguous or unsupported form that does not prove an omission | Record the diagnostic or limitation and continue. |

For each discrepancy, keep an immutable free-form Markdown or text note in
session state. Describe the affected file, line range, expression or source
construct, old test or assertion identity when available, and why the item is
discrepant. The note is an LLM-to-LLM handoff and has no rigid schema or
pre-validation step. Re-run semantic judgment for every affected source after a
corrected initialization; do not submit old IDs, handles, citations, or batch
files.

If a persisted snapshot has the wrong count, preserve the directory as
evidence. Build a new state at the same immutable revision with the corrected
utility and correction record. Never migrate, edit, or reinterpret the old
inventory.

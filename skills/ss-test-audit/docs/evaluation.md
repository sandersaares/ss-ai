# Test-audit evaluation

## Purpose

Evaluation distinguishes input drift, scanner drift, and judgment drift. It uses immutable audit records and does not designate one run as the answer.

## Native evidence

Completed audits retain the repository revision, scope, tool version, rubric
version, checkout-independent content digest, index digest, and
contract-profile identity. The `compare` command requires complete
classification on both sides and reports:

- matched and unmatched source-site identities;
- classification transition counts and exact-label agreement;
- changed rationale and evidence-status counts;
- authority-rule use and policy transitions;
- active and corrected denominator membership;
- decisive-clause, observation-strength, and passing-counterexample drift;
- candidate stimulus, setup, cleanup, and observation role drift;
- effective native and agent-confirmed caller-set differences;
- tests with no counted assertion; and
- incidental-only test membership.

Resolve contract-profile mismatches and denominator drift before interpreting
classification transitions. Compare rates only for the common active set.
Investigate unmatched sites before interpreting a transition matrix. A higher
net agreement is not sufficient evidence that a particular judgment is correct.

## Deterministic acceptance cases

The native regression suite covers:

- alias, qualified cross-module, same-name decoy, and unresolved callback caller resolution;
- complete contiguous documentation ranges, qualifiers and negation on continuation lines, public examples, and marker-only rejection;
- Rustdoc fences retained as searchable API-documentation examples while all
  their code and execution flags remain outside test inventory and predicates;
- production compile-time guards excluded while the same syntax in `cfg(test)`
  modules and integration targets remains inventoried;
- mock argument matcher and explicit call-count constraints separated from
  unconditional return setup;
- standalone `unwrap_err` and `expect_err` observations, including a simple
  named error immediately passed to `drop`, without duplicating error
  extraction inside another predicate;
- preceding rejection extractions named in batch cards even when they remain
  setup outside the assertion denominator;
- example-only decisive clauses rejected unless a separately admissible
  normative source states the exact promised behavior;
- exact equality to an unspecified valid spelling contrasted with round-trip,
  compound semantic/lexical, and explicitly documented empty-output cases;
- `Some(...)`-backed fixture holders through `Rc`/`Arc` clones and `RefCell` borrow guards, with independent API values inside callbacks retained;
- exact initialization corrections and refusal to reinterpret incompatible state;
- explicit profile authority for public design versus private implementation,
  interface-specific CLI help versus runtime behavior,
  weak-observation counterexamples, independently evidenced overlapping labels,
  intentional-incidental comment evidence, and candidate eligibility;
- explicit incomplete and continuation receipts, including post-retry progress;
- consistency warnings for reused rationale, conflicting identical predicates, and broad or conflicting citation reuse; and
- checkout-independent content identity and prioritized policy, denominator,
  caller, and test-gap comparison.

## Human-adjudicated cases

Use a small paired set when changing the scanner, schemas, or rubric:

1. A helper invoked across modules through an import, alias, and qualified path alongside a same-name decoy, plus an indirect callback that remains unresolved.
2. A multiline public sentence whose qualifier or negation is on the continuation line, a blank rustdoc line, and a private same-name item.
3. A public operation that explicitly calls a closure once for every previously registered item, contrasted with an internal counter with no promised cardinality.
4. Separate fixture panic text and public post-unwind cleanup guarantees.
5. A public endpoint with promised `Send` behavior, followed by a private backing type with the same bound.
6. One source predicate combining an explicitly promised trait with an undocumented trait, contrasted with two source sites for the same traits.
7. A public example payload compared with independent prose that makes a general claim.
8. A fixture-holder `expect` and an independently produced optional API value.
9. A public exported type's trait conjunction contrasted with the same bound on a private helper.
10. A hand-constructed generated error compared with an error obtained through a public parsing operation.
11. Equal endpoints, oversized steps, zero steps, and descending ranges under the documented stepping rule.
12. Callback-local address inequality as a proxy for regional storage.
13. An intentionally documented white-box dependency contrasted with a private
    implementation dependency whose authors left no rationale.
14. The same predicate with an explicit documentation-clarification request,
    a genuinely undecidable request, and no request.

Current maintainer adjudication supports the following transfer precedents:

- A visibility assertion that breaks the documented causal schedule is
  `Incidental`; changing regions severs the same-region guarantee.
- A homogeneous loop with one supported iteration and unsupported iterations
  takes the disposition of the loop's unsupported universal expectation,
  rather than gaining another label merely because one iteration is guaranteed.
- Callback-local address inequality remains `Incidental` unless the public
  contract explicitly promises that observable address or lifetime
  relationship. Different callback-local addresses alone do not establish
  region-local storage, cross-call persistence, or lifetimes promised by a
  public API.
- A getter can establish a fixture-supplied value when the fixture independently
  defines that value and public wording promises the getter result; the getter
  evidence does not prove production parsing selected that fixture value.
- A callee's documented postcondition does not become the tested caller's public
  promise through an internal call alone. `Documented` requires caller-owned
  wording that explicitly delegates or otherwise binds the caller to that
  postcondition. Genuine public delegation remains supported.
- A caller safety precondition is not a panic guarantee for violating that
  precondition. Treating a defensive panic assertion as `Implicit` requires
  independent public evidence beyond the safety clause.
- The same public assertion in `tests/` and a private crate remains governed
  by the same public clause. Private detail beside it receives a separate
  `Incidental` label only when the predicate independently observes that
  detail.
- A captured `--help` option is `Documented` for the help-surface claim only.
  Parser acceptance remains `Implicit` or otherwise unsupported until
  behavioral authority supplies that premise.
- Path-predicted or template-shaped submissions remain review blockers.
  A legitimately undocumented case retains its non-documented label but must
  record inspected authority and the missing premise, with counterexample
  review before semantic completion.
- A label attaches to what its own source predicate newly distinguishes after
  setup, not to a prerequisite or implication already established elsewhere.
  An extraction `unwrap_err()` can establish rejection before a later subtype
  predicate; the subtype site does not repeat generic rejection unless that
  predicate independently observes it.
- A whole sequence assertion can carry multiple labels when its predicate
  independently distinguishes promised flag presence, delimiter position, and
  relative ordering. String equality alone is not proof that every component
  is an independently meaningful fact; bind each label to a distinct claim and
  applicability condition.

Treat these as adjudicated examples, not package-specific label rules. Transfer
the reasoning conditions to another package only when the source facts match.

Permit equivalent citation ranges and rationale wording. Keep debatable cases separate from expected deterministic outcomes. Review every changed classification against its applicability condition before using agreement as evaluation evidence.

## Rollout

Validate deterministic caller, range, correction, and arithmetic behavior first. Re-run a bounded human-adjudicated set before changing the judgment rubric. Add heavier AST or semantic analysis only when measured transition drift identifies a concrete gap that the bounded mechanisms cannot resolve.

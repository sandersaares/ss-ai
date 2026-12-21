Audit 115ba6b930120511d44c929b snapshot a860ef8a84765a2af959f66cbf6c752ae9afa89a3b9582b8d160908f98383b81 completed 0 remaining 4
batchFingerprint: d393bf46952253a13f12295d91c6400930e7090ee9dc480cb5cfb91be34c3bed
contract profile: policy-compiler | interface: library | audience: library consumers | digest: 2e2688783fecf121d1bb93ce950c9f48c581968e6965759ececc071abf5def9e
  entry points: policy compiler
  internal surfaces: src/
  subject library: governed path=.
  authority publicErrorContract: docs/policy.md | interface=library | purpose=behavioralDesign | documentationScope=External | subjects=library | admissible=true | roles=markdownDocumentation | authority=public error behavior wording | scope=policy compiler observations
  authority boundedEvidence: docs/environment.md | interface=library | purpose=behavioralDesign | documentationScope=External | subjects=library | admissible=true | roles=markdownDocumentation | authority=bounded fixture evidence | scope=environment-dependent observations
  unresolved authority: Authority does not state whether invalid policy graphs are rejected or treated as inactive.
A000001 | assertion | src/tests.rs:7-7 | test=private_slot | helper=- | callers=
  expression: assert_eq!(fixture.internal_slot, 7)
  perspective hint: caller=T000001 | subject=library | perspective=Internal | basis=Caller path 'src/tests.rs' is in the subject's Rust src directory; this suggests an internal perspective when the tested operation exercises this subject
  context src/tests.rs:4-4 [sourceLine] owner=: #[test]
  context src/tests.rs:5-5 [sourceLine] owner=fn private_slot(): fn private_slot() {
  context src/tests.rs:6-6 [sourceLine] owner=: let fixture = Fixture { internal_slot: 7 };
  context src/tests.rs:7-7 [sourceLine] owner=: assert_eq!(fixture.internal_slot, 7);
  context src/tests.rs:8-8 [sourceLine] owner=: }
A000002 | assertion | tests/cyclic-rule.rs:6-6 | test=cyclic_rule_graph | helper=- | callers=
  expression: assert!(compile_policy(cyclic_rule_graph).is_err())
  perspective hint: caller=T000002 | subject=library | perspective=External | basis=Caller path 'tests/cyclic-rule.rs' is in the subject's Rust tests or benches directory; this suggests an external perspective when the tested operation exercises this subject
  context tests/cyclic-rule.rs:3-3 [sourceLine] owner=: #[test]
  context tests/cyclic-rule.rs:4-4 [sourceLine] owner=fn cyclic_rule_graph(): fn cyclic_rule_graph() {
  context tests/cyclic-rule.rs:5-5 [sourceLine] owner=: let cyclic_rule_graph = false;
  context tests/cyclic-rule.rs:6-6 [sourceLine] owner=: assert!(compile_policy(cyclic_rule_graph).is_err());
  context tests/cyclic-rule.rs:7-7 [sourceLine] owner=: }
A000003 | assertion | tests/environment.rs:5-5 | test=host_probe | helper=- | callers=
  expression: assert!(probe_state().is_err())
  perspective hint: caller=T000003 | subject=library | perspective=External | basis=Caller path 'tests/environment.rs' is in the subject's Rust tests or benches directory; this suggests an external perspective when the tested operation exercises this subject
  context tests/environment.rs:1-1 [sourceLine] owner=fn probe_state() -> Result<(), ()>: fn probe_state() -> Result<(), ()> { Err(()) }
  context tests/environment.rs:3-3 [sourceLine] owner=: #[test]
  context tests/environment.rs:4-4 [sourceLine] owner=fn host_probe(): fn host_probe() {
  context tests/environment.rs:5-5 [sourceLine] owner=: assert!(probe_state().is_err());
  context tests/environment.rs:6-6 [sourceLine] owner=: }
A000004 | assertion | tests/missing-rule.rs:6-6 | test=missing_root_rule | helper=- | callers=
  expression: assert!(compile_policy(missing_root_rule).is_err())
  perspective hint: caller=T000004 | subject=library | perspective=External | basis=Caller path 'tests/missing-rule.rs' is in the subject's Rust tests or benches directory; this suggests an external perspective when the tested operation exercises this subject
  context tests/missing-rule.rs:3-3 [sourceLine] owner=: #[test]
  context tests/missing-rule.rs:4-4 [sourceLine] owner=fn missing_root_rule(): fn missing_root_rule() {
  context tests/missing-rule.rs:5-5 [sourceLine] owner=: let missing_root_rule = false;
  context tests/missing-rule.rs:6-6 [sourceLine] owner=: assert!(compile_policy(missing_root_rule).is_err());
  context tests/missing-rule.rs:7-7 [sourceLine] owner=: }

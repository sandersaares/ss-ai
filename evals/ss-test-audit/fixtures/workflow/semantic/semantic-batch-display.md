Audit 194a4525a93ec5d66ee79027 snapshot 939409007a7f4eda397b81f9da4d62871480680e788ead3d1acb6437eaf6a3d2 completed 0 remaining 3
batchFingerprint: 788465319bea2c6836b51892712e873509ecbe489e8d6497fcc3ba1531b370d0
contract profile: serialization-policy | interface: library | audience: library consumers | digest: 1e2b25e3f6f59f79f0a5f8c17b449d0f2836ac4b63c50f1d714a3b10e49ade4f
  entry points: library
  internal surfaces: src/
  subject library: governed path=.
  authority publicRuntimeDocs: docs/ | interface=library | purpose=behavioralDesign | documentationScope=External | subjects=library | admissible=true | roles=markdownDocumentation | authority=public runtime behavior wording | scope=library observations
A000001 | assertion | tests/serialization.rs:7-7 | test=round_trip | helper=- | callers=
  expression: assert_eq!(parse(emit(&values)), values)
  perspective hint: caller=T000001 | subject=library | perspective=External | basis=Caller path 'tests/serialization.rs' is in the subject's Rust tests or benches directory; this suggests an external perspective when the tested operation exercises this subject
  context tests/serialization.rs:4-4 [sourceLine] owner=: #[test]
  context tests/serialization.rs:5-5 [sourceLine] owner=fn round_trip(): fn round_trip() {
  context tests/serialization.rs:6-6 [sourceLine] owner=: let values = [0, 1, 2, 3];
  context tests/serialization.rs:7-7 [sourceLine] owner=: assert_eq!(parse(emit(&values)), values);
  context tests/serialization.rs:8-8 [sourceLine] owner=: }
  context tests/serialization.rs:10-10 [sourceLine] owner=: #[test]
  context tests/serialization.rs:11-11 [sourceLine] owner=fn exact_spelling(): fn exact_spelling() {
A000002 | assertion | tests/serialization.rs:13-13 | test=exact_spelling | helper=- | callers=
  expression: assert_eq!(emit(&values), "0-3")
  perspective hint: caller=T000002 | subject=library | perspective=External | basis=Caller path 'tests/serialization.rs' is in the subject's Rust tests or benches directory; this suggests an external perspective when the tested operation exercises this subject
  context tests/serialization.rs:10-10 [sourceLine] owner=: #[test]
  context tests/serialization.rs:11-11 [sourceLine] owner=fn exact_spelling(): fn exact_spelling() {
  context tests/serialization.rs:12-12 [sourceLine] owner=: let values = [0, 1, 2, 3];
  context tests/serialization.rs:13-13 [sourceLine] owner=: assert_eq!(emit(&values), "0-3");
  context tests/serialization.rs:14-14 [sourceLine] owner=: }
  context tests/serialization.rs:16-16 [sourceLine] owner=: #[test]
  context tests/serialization.rs:17-17 [sourceLine] owner=fn compound_round_trip_and_spelling(): fn compound_round_trip_and_spelling() {
A000003 | assertion | tests/serialization.rs:19-19 | test=compound_round_trip_and_spelling | helper=- | callers=
  expression: assert!(parse(emit(&values)) == values && emit(&values) == "0-3")
  perspective hint: caller=T000003 | subject=library | perspective=External | basis=Caller path 'tests/serialization.rs' is in the subject's Rust tests or benches directory; this suggests an external perspective when the tested operation exercises this subject
  context tests/serialization.rs:16-16 [sourceLine] owner=: #[test]
  context tests/serialization.rs:17-17 [sourceLine] owner=fn compound_round_trip_and_spelling(): fn compound_round_trip_and_spelling() {
  context tests/serialization.rs:18-18 [sourceLine] owner=: let values = [0, 1, 2, 3];
  context tests/serialization.rs:19-19 [sourceLine] owner=: assert!(parse(emit(&values)) == values && emit(&values) == "0-3");
  context tests/serialization.rs:20-20 [sourceLine] owner=: }

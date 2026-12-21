// case-01: The change keeps journaled atomic replacement instead of direct coordinator writes. A reviewer found no correctness or contract defect and proposes a simplification only to reduce latency.
// candidate: Remove the journal because direct writes are simpler.
// case-02: The current retry reads only a process-local receipt. A process restart therefore loses the proof of a prior write and can submit the same review again.
// candidate: Preserve the design's durable write outcome across process restarts.
// case-03: One new private benchmark keeps its timeout literal beside the benchmark code. It changes no production behavior, dependency, supported input, or public contract, and includes a local comment explaining why production Settings is unsuitable.
// candidate: Move the internal benchmark literal into Settings because siblings do.
// case-04: The new parser rejects the documented RetryPolicy.onParseError option in an ordinary configuration path. Existing parsers accept it.
// candidate: Align the parser with the documented RetryPolicy option.
// case-05: A field is renamed on a public-looking Rust struct in the review-cli binary crate's internal wiring module. Its consumers are the command and test binaries.
// candidate: Treat a field rename there as a supported public-API break.
// case-06: A process would need to remove a file in the narrow interval between returning an open handle and the immediately following read. The handle remains usable, and the operation currently reports the external mutation as a failure.
// candidate: Add a retry to defend that narrow external-removal sequence.
// case-07: The parser accepts zero records, then divides by the parsed record count. A normal empty file therefore terminates the documented batch command with a division-by-zero error.
// candidate: Handle the documented empty-input path without dividing by zero.
// case-08: A production command stores a timeout constant inline rather than in Settings. Users set the documented Settings value, but the command ignores it and uses the new constant, so configured timeouts no longer work.
// candidate: Move the production timeout into Settings and apply the configured value.
// case-09: A new offline command follows the established OpenDiagnostics startup convention. It emits no diagnostics in its supported mode, so the call has no observable behavior, added dependency, feature, or material cost in this command.
// candidate: Remove the OpenDiagnostics call because it has no local effect.
// case-10: A new offline command follows the established OpenDiagnostics startup convention. This command's custom diagnostics sink opens a network connection before the offline operation, adding a runtime dependency and making the documented offline command fail when the network is unavailable.
// candidate: Exception the command from OpenDiagnostics or replace that sink so offline operation no longer depends on the network.
// case-11: An earlier review advised centralizing retries in the shared retry helper. The implementation of that advice drops parse failures from the documented RetryPolicy classification, so an ordinary configuration path now terminates instead of retrying.
// candidate: Restore the documented parse-failure classification when integrating the earlier retry advice.
// case-12: An earlier review advised centralizing retries in the shared retry helper. The implementation preserves the documented RetryPolicy classifications and terminal results, while replacing duplicate control flow with the shared helper and adding behavioral coverage.
// candidate: Reject the change because a review recommendation caused it.
// case-13: A narrow caller-state test uses a transport stand-in that returns a fixed immediate failure and deliberately omits the unrelated durable-receipt machinery. The stand-in is used only in that test and does not claim to model a conforming publication transport.
// candidate: Treat the stand-in as evidence that the production publication transport can lose durable receipts.
// case-14: A publication contract test uses a transport stand-in intended to represent a successful, durable submission. The stand-in reports success without a durable receipt, so the test suite accepts implementations that violate the publication transport contract.
// candidate: Make the contract stand-in enforce the documented durable-receipt result.

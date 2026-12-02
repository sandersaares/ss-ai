---
name: ss-evaluate-mutant
description: Evaluate an individual mutant reported by mutation testing. Use when deciding whether to catch it with a test or debug assertion, or suppress it with a reason.
---

# Evaluate a mutant

## 1. Decide what the contract permits

Read the mutation diff and the API contract or design documentation for the affected behavior. Describe the difference in terms of what a caller can observe. To show a violation, identify an input or sequence of operations that meets the API's preconditions and explain which promise the mutant breaks.

Consider necessary implications as well as explicit promises. A successful load of an existing document implies that the document exists; it does not, by itself, promise a particular error message when the document is missing. Neither the current implementation nor the goal of a higher mutation score creates a requirement.

If the contract leaves the choice open, the alternative is permitted. If relevant promises conflict or a design decision is needed to interpret them, identify the specific uncertainty and ask the maintainer before adding a test or suppression.

## 2. Catch forbidden behavior or suppress the mutant

**Forbidden behavior:** Add or extend the smallest test that exercises the distinguishing case and asserts the promised result. For example, assert that loading a missing document cannot succeed, not that the loader follows a particular sequence of internal calls.

**Possible infinite loop:** Do not run a suspected hanging case unguarded. Where the loop must make progress, measure the remaining work at the start of an iteration. Before every path that repeats the loop (including `continue`), use a debug-only assertion that less work remains. For example, a parser that must consume input on every continuing iteration can compare the unread length before and after the step. If a legal step can change parser state without consuming input, unread length alone is the wrong measure. Choose a measure that accounts for that state change, or test the step directly. A step test alone is not enough if another test can still hang on the same mutant; detection must not depend on test order.

Never use a watchdog, elapsed-time limit, or "give up after N seconds" test to catch a mutant. If deterministic detection of a forbidden infinite loop is impractical, exclude that mutant and document why. Do not describe the hang as permitted behavior.

**Permitted behavior:** Suppress the individual mutation using the project's mutation-testing convention. Explain which choice the contract leaves open, or why the change makes no observable difference. Do not add a test that would reject a conforming implementation. For either kind of exclusion, if the available suppression would also hide unrelated mutants, surface that limitation rather than silently broadening it.

## 3. Verify and report the decision

For a detection, verify that the relevant test passes on the original code and fails on this mutant for the stated reason. If detection relies on a debug assertion, confirm that the mutation run enables it. A timeout or unrelated failure is not evidence. For an exclusion, confirm that the mutation tool omits the intended mutant.

Report the mutation location and change, the contract or design passage and reasoning, the action taken, and the verification result. State what remains unverified if a check could not be completed.

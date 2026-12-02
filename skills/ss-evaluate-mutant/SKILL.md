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

**Forbidden behavior:** Prefer a debug assertion in the implementation when there is a clear point where a condition must hold for the code to be correct. Put the assertion there so every debug run that reaches that point checks the condition. If existing tests already exercise the path, no new test is needed; if not, add coverage that reaches it.

When there is no natural place for an implementation assertion, add or extend a focused test of the promised behavior. For example, check that loading a missing document cannot succeed, not that the loader follows a particular sequence of internal calls.

**Possible infinite loop:** Put the progress check inside the implementation loop, not in a test. In debug builds, measure the remaining work at the start of the iteration and assert that it has decreased on every path that starts another iteration, including `continue`. For example, a parser that must consume input on each iteration can compare the unread length before and after the step. If a legal step can change parser state without consuming input, choose a measure that recognizes that transition. Do not run a suspected hanging case unguarded or rely on another test noticing the defect first.

Never use a watchdog, elapsed-time limit, or "give up after N seconds" test to catch a mutant. If deterministic detection of a forbidden infinite loop is impractical, exclude that mutant and document why. Do not describe the hang as permitted behavior.

**Permitted behavior:** Suppress the individual mutation using the project's mutation-testing convention. Explain which choice the contract leaves open, or why the change makes no observable difference. Do not add a test that would reject a conforming implementation. For either kind of exclusion, if the available suppression would also hide unrelated mutants, surface that limitation rather than silently broadening it.

## 3. Verify and report the decision

For a detection, exercise the same case on the original code and on the mutant. The original must pass. If using an implementation assertion, confirm the mutation run enables debug assertions and this assertion fires on the mutant. If using a test of promised behavior, confirm the mutant fails that test for the stated reason. A timeout or unrelated failure is not evidence. For an exclusion, confirm that the mutation tool omits the intended mutant instead.

Report the mutation location and change, the contract or design passage and reasoning, the action taken, and the verification result. State what remains unverified if a check could not be completed.

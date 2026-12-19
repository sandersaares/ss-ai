```text
ss-ai workflow prepare-repository-schedule --output-path "{{REPOSITORY_SCHEDULE_PATH}}" {{REPOSITORY_ARGUMENTS}}
ss-ai review select --repository-url "{{REPOSITORY_URL}}" --session-id "{{SESSION_ID}}" --state-path "{{STATE_PATH}}" --claim-message-path "{{CLAIM_MESSAGE_PATH}}" --selection-mode "{{SELECTION_MODE}}"
ss-ai workflow prepare-proactor-handoff --journal-path "{{STATE_PATH}}" --checkout-path "{{CHECKOUT_PATH}}" --review-state-path "{{REVIEW_STATE_PATH}}" --cycle-id "{{CYCLE_ID}}" --claim-message-path "{{CLAIM_MESSAGE_PATH}}" --selection-mode fifo --loop-mode "{{LOOP_MODE}}" --output-path "{{HANDOFF_PATH}}" {{OPTIONAL_LOOP_INSTRUCTION_ARGUMENT}}
ss-ai workflow prepare-proactor-prompt --handoff-path "{{HANDOFF_PATH}}" --decision-id "{{DECISION_ID}}" --stage "{{STAGE}}" --presentation-path "{{PRESENTATION_PATH}}" --question "{{QUESTION}}" {{CHOICE_ARGUMENTS}} {{OPTIONAL_FREEFORM_ARGUMENT}} --output-path "{{PENDING_PROMPT_PATH}}"
ss-ai workflow record-proactor-response --prompt-path "{{PENDING_PROMPT_PATH}}" --answer-file "{{ANSWER_PATH}}" --output-path "{{PROMPT_RESPONSE_PATH}}"
ss-ai review confirm --state-path "{{STATE_PATH}}"
ss-ai review check --state-path "{{STATE_PATH}}"
ss-ai review complete --state-path "{{STATE_PATH}}" --reviewed-source-commit "{{REVIEWED_SOURCE_COMMIT}}"
```

Materialize a multi-repository schedule before using it. Single-repository
scalar invocations omit `REPOSITORY_SCHEDULE_PATH` and this command. A valid
schedule is nonempty, strictly ordered, duplicate-free, and returns
`repositoryCount` and `dryRun`; stop on validation failure.

Run `review select` once for the active repository in the ordered repository list.
The native command remains single-repository; the skill owns list advancement.
After a completed review, keep using the same repository. On `noCandidate`,
advance to the next repository and issue a fresh command with its URL and a
fresh state path.

`review select` persists the repository URL, session ID, selection mode, claim
announcement, and optional Azure tenant in `STATE_PATH`. Subsequent commands
(`review confirm`, `review check`, and `review complete`) infer those values
from `STATE_PATH` and do not accept them again.

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `REPOSITORY_SCHEDULE_PATH` | Absolute output path of the optional strict v1 multi-repository `repository-schedule-plan`. |
| `REPOSITORY_URL` | Active GitHub or Azure DevOps repository browser URL resolved in stage 1 of `SKILL.md`: an entry from the explicit invocation/schedule list, or the invocation's Git repository by default. Not a clone or pull request URL. Required only for `review select`. |
| `SESSION_ID` | Identifier of the primary user-facing session executing this invocation. Required only for `review select`. |
| `STATE_PATH` | Fresh absolute path to a JSON journal in the current cycle's session-state subdirectory. Reuse this exact path for confirmation, check, and completion, never for a new cycle or selection run. |
| `CLAIM_MESSAGE_PATH` | Absolute path of a text file written with whichever native file-writing tool is available (`create` or `apply_patch`, using `*** Add File` for a new file), containing the stage 2 announcement adapted to the current user's communication policy, without protocol markers. Required only for `review select`. |
| `SELECTION_MODE` | Resolved mode for the complete invocation: `available` by default, or `assigned` to require an assignment without an active submitted review. Accepted only by `review select`. |
| `HANDOFF_PATH` | Absolute output path of `{{REVIEW_STATE}}/proactor-handoff.json`, which references the active selection journal and claim-message file. |
| `PENDING_PROMPT_PATH` | Absolute path of `{{REVIEW_STATE}}/proactor-decisions/<decisionId>.prompt.json`. |
| `PROMPT_RESPONSE_PATH` | Absolute path of `{{REVIEW_STATE}}/proactor-decisions/<decisionId>.response.json`. |
| `REVIEWED_SOURCE_COMMIT` | Exact final source revision the review evaluated, retained from its maintained artifacts. Required only for `review complete`. |
| `TENANT` | Optional Azure tenant for the active repository, resolved from an explicit value or the authenticated Azure CLI account in stage 1. Accepted only by `review select`. |

For Azure DevOps, append `--tenant "{{TENANT}}"` to `review select` when stage
1 resolved a nonempty tenant. If tenant discovery was unavailable, omit this
optional argument so Azure CLI uses its authenticated default. Use the same
resolved tenant, including the absence of one, during `ss-review`. Do not ask
the user to supply a tenant solely because discovery did not produce one.

For stage 3, run `ss-ai review confirm --state-path "{{STATE_PATH}}"`.
The helper reads the journal
after checkout preparation and any user interaction, waits only the remaining
portion of the claim's 60-second interval, and checks the claim once. A
`confirmed` result proceeds directly to `ss-review`; a replacement `claimed`
result needs its own preparation before confirmation.

Immediately before `ss-review` publishes, run
`ss-ai review check --state-path "{{STATE_PATH}}"`. The command verifies the
active reservation and returns `confirmed` without extending a deadline. When
the pull request is closed and `--publish-to-closed-pull-request` is omitted,
`review check` returns `targetClosed` while leaving the persisted journal
`confirmed`. If the pull request closed and the user explicitly authorized closed-PR
publication in `ss-review`, append `--publish-to-closed-pull-request` only for this check.
After interruption or compaction before final review publication, also run this
read-only check before resuming any retained review artifact or dispatching a
review worker. First require the checked `target.webUrl` to match the
active-cycle checkpoint; a mismatch is not a resumption or abandonment signal.
For a matching `targetClosed` result, follow the stage-4 and stage-5 closeout
gates in `SKILL.md` to decide whether to keep an unanswered user question or
active worker paused, resume phase 8's destination choice or publication
recovery, or hand the confirmed cycle to stage 5 for abandonment. Otherwise
require `confirmed`.

Before any delegated review, materialize `HANDOFF_PATH`. Stop on a nonzero exit.
Pass the returned path, not these variable-sized or
identity-bearing values inline, to the delegate.

For a delegated human decision, materialize `PENDING_PROMPT_PATH` before
presenting it. Run `review check` and require the matching active target before
presentation or replay. After the real user answers, use the native response
command to create `PROMPT_RESPONSE_PATH`; it verifies the same cycle, unique
decision, prompt bytes, presentation digest, and ordered choice. Relay only
that returned path to the delegate. Parse native prompt and response envelopes
directly. Do not resume a prompt, response, or review from stale retained
files. The decision-state transaction retains one active decision and the
consumed prompt/response digests in
`{{REVIEW_STATE}}/proactor-decisions/state.json`; exact replay is idempotent,
while stale or reused decision identities are rejected.

When abandoning a confirmed reservation whose pull request closed before
publication, run `ss-ai review abandon --state-path "{{STATE_PATH}}"`. The
command infers the persisted reservation scope from `STATE_PATH`, verifies the
pull request is closed, deletes the owned active claim comment if still
present, and transitions the journal to `abandoned`. Do not select another pull
request until this command succeeds.

Do not run this check to resume phase 9 or any later post-publication work. A
submitted review or later commit age does not change the established
reservation, but publication has already ended. Validate the established cycle
against the exact selection journal, review-state paths, and durable phase-8
outcome instead. A maintained checkpoint entry that records the matching cycle
identity, final source commit, destination, `nothingToPublish` outcome, and
reason satisfies that evidence requirement when no remote write was needed.
For successful tracker publication, use the completion checkpoint that binds
`tracker-publication-result.json` to the matching cycle identity and final
checked source commit.
After learning, `review complete` validates the active reservation and its
ownership without reapplying candidate eligibility.

After `ss-review` completes phase 9, run
`ss-ai review complete --state-path "{{STATE_PATH}}" --reviewed-source-commit "{{REVIEWED_SOURCE_COMMIT}}"`.
Resolve that placeholder from the final checked review capture or publication
result; never use the live provider head at completion. The command changes the
active marker to `completed` and returns `completed`. Do not select another
pull request until this command succeeds.

The command writes the journal and emits one JSON object. Read `status`,
`target`, and `diagnostics` as described in `SKILL.md`. On a nonzero exit or error,
apply the shared [error-recovery policy](../../ss-review/error-recovery.md).
Correct invocation mistakes and retry safe transient failures only when no
remote write was attempted and the journal lifecycle permits re-entry.
Never reinterpret an error as `noCandidate` or automatically repeat a possibly
successful write. A journal in `claiming` or another uncertain write state
still requires human reconciliation.

Invoke `ss-ai` from `PATH` first. If it is not on `PATH` (for example, in a
non-login or non-interactive shell), check Cargo's standard installation
locations in order — `$CARGO_INSTALL_ROOT/bin/ss-ai`, `$CARGO_HOME/bin/ss-ai`,
and `~/.cargo/bin/ss-ai` (with `.exe` on Windows) — and invoke that absolute
path directly. Only if none of those exist, ask the user to run the `ss-ai`
checkout's `Install.ps1`; do not install or upgrade tools during a skill run.

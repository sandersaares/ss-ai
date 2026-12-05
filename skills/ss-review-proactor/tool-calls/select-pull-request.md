```text
ss-ai review select --repository-url "{{REPOSITORY_URL}}" --session-id "{{SESSION_ID}}" --state-path "{{STATE_PATH}}" --claim-message "{{CLAIM_MESSAGE}}" --selection-mode "{{SELECTION_MODE}}"
```

Run this command once for the active repository in the ordered repository list.
The native command remains single-repository; the skill owns list advancement.
After a completed review, keep using the same repository. On `noCandidate`,
advance to the next repository and issue a fresh command with its URL and a
fresh state path.

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `REPOSITORY_URL` | Active GitHub or Azure DevOps repository browser URL resolved in stage 1 of `SKILL.md`: an entry from the explicit invocation/schedule list, or the invocation's Git repository by default. Not a clone or pull request URL. |
| `SESSION_ID` | Identifier of the primary user-facing session executing this invocation. |
| `STATE_PATH` | Fresh absolute path to a JSON journal in the current cycle's session-state subdirectory. Reuse this exact path for confirmation, never for a new cycle or selection run. |
| `CLAIM_MESSAGE` | Standard announcement from stage 2 of `SKILL.md`, adapted to the current user's communication policy, without protocol markers. Pass it as one literal string argument, escaping for the invoking shell if one is used. Reuse it for confirmation. |
| `SELECTION_MODE` | Resolved mode for the complete invocation: `available` by default, or `assigned` to require an assignment without an active submitted review. |
| `REVIEWED_SOURCE_COMMIT` | Exact final source revision the review evaluated, retained from its maintained artifacts. Required only for completion. |
| `TENANT` | Optional Azure tenant for the active repository, resolved from an explicit value or the authenticated Azure CLI account in stage 1. |

For Azure DevOps, append `--tenant "{{TENANT}}"` when stage 1 resolved a
nonempty tenant. If tenant discovery was unavailable, omit this optional
argument so Azure CLI uses its authenticated default. Use the same resolved
tenant, including the absence of one, during `ss-review`. Do not ask the user to
supply a tenant solely because discovery did not produce one.

For stage 3, replace `review select` with `review confirm` and preserve all
argument values from stage 2.
The helper reads the journal
after checkout preparation and any user interaction, waits only the remaining
portion of the claim's 60-second interval, and checks the claim once. A
`confirmed` result proceeds directly to `ss-review`; a replacement `claimed`
result needs its own preparation before confirmation.

Immediately before `ss-review` publishes, replace `review select` with
`review check` and preserve all argument values. The command verifies the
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

When abandoning a confirmed reservation whose pull request closed before
publication, replace `review select` with `review abandon` and preserve
`--repository-url`, `--session-id`, `--state-path`, `--selection-mode`, and any
`--tenant` (`--claim-message` and `--publish-to-closed-pull-request` are not
needed). The command verifies the pull request is closed, deletes the owned
active claim comment if still present, and transitions the journal to
`abandoned`. Do not select another pull request until this command succeeds.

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

After `ss-review` completes phase 9, replace `review select` with
`review complete`, preserve all argument values except the closed-PR switch,
and append `--reviewed-source-commit "{{REVIEWED_SOURCE_COMMIT}}"`. Resolve
that placeholder from the final checked review capture or publication result;
never use the live provider head at completion. The command changes the active
marker to `completed` and returns `completed`. Do not select another pull
request until this command succeeds.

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

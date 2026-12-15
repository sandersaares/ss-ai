Your task is to publish a set of `focus-areas/*.md` files in the review session, each file specifying a small set of related topics that another agent will later explore.

`SESSION_STATE` is the real review session used for source discovery, cache
operations, and published artifacts. On a cache miss, a native begin command
returns a separate `PREPARATION_STATE` for one preparation attempt. Keep the
returned identities and path together; all work in stages 2 and 3 uses that
preparation directory until publication. Pass its exact path to nested workers.

This document defines focus-area preparation. The owning orchestrator
(`ss-review` or `ss-autoreapprove`) always executes Stage 1 before dispatching
an owner. This worker runs as the `ss-review-prep-nested` Phase 1 Stage 2/3
focus-area preparation owner only after a durably confirmed cache miss, and it
never executes `snapshot-instructions` or `restore-focus-area-cache`. Use
installed `ss-review-prep` agents for every authorized reference-expansion,
chapter-categorization, and scope-verification leaf task. Leaf workers execute
their assigned stage directly; they never dispatch nested tasks or emit
`NESTED_TASK_DISPATCH_REQUIRED`.

Pass `reasoning_effort: "medium"` on every native `task` call, including retries,
or in the orchestrator hand-back envelope. Never put this spawn setting inside a
leaf prompt.

# Internal task dispatch contract

Reference expansion, categorization, and scope verification are internal
runtime task work. Use the current runtime's native task tool for each
permitted subagent. Do not create an app project/chat session, call `create_session`, use `workspace_type`, message an existing app session, or use any other session primitive as a substitute. An explicitly authorized
whole-review handoff belongs to the review orchestrator and does not authorize
this worker to create sessions.

Before a dispatch, inspect the current task tool's actual contract and preserve
the phase's exact model, `reasoning_effort: "medium"`, context-tier choice, and
dispatch mode. Do not try a downgraded model or reasoning setting, omit a
required setting, use a probe dispatch, or execute the child's work inline.

If the task tool cannot express the required call or is unavailable to this
worker, stop immediately at that nested-task gate. Return one
`NESTED_TASK_DISPATCH_REQUIRED` hand-back to the owning review orchestrator.
Keep the hand-back in two distinct parts. The orchestrator-only `envelope`
contains the `agent_type` (`ss-review-prep`), exact model,
`reasoning_effort: "medium"`, context tier, mode (prefer `"background"`),
expected command result or artifact, accepting validator, skill root, session
state, preparation identity, generation ID, `PREPARATION_STATE`, source
mappings, every input/output/staging path, `continuationGate`, continuation
stage, and the reason the native call was unavailable. The
`verbatimLeafPrompt` contains only the self-contained instructions needed to
perform the leaf work. It must not contain this document's path, hand-back
markers, spawn directives, retained-owner state, or owner continuation
instructions.

Every `verbatimLeafPrompt` and direct `ss-review-prep` leaf dispatch includes
the authoritative absolute `SKILL_ROOT`, resolved absolute `ss-ai` executable
path, and absolute paths under `SKILL_ROOT` for every referenced guide, schema,
and `pwsh-calls/` recipe, never bare relative filenames. The leaf treats those
paths as authoritative and reports a missing prerequisite rather than
searching outside the assigned root or workspace.

Request only one missing child task per hand-back. Do not proceed with dependent
work, publish partial generation, restart discovery, begin another generation,
or retry through a different primitive. The owning orchestrator forwards only
`verbatimLeafPrompt` to a `ss-review-prep` leaf, prefers a background launch,
and waits for durable output to pass the continuation gate before dependent
work continues. The mode does not define readiness; validation does.

After validation, call `write_agent` on the retained owner only when its handle
is confirmed live and resumable. If it is synchronous, terminated, or otherwise
non-resumable, dispatch a fresh `ss-review-prep-nested` owner with the retained
identity, generation state, validated result, and exact continuation stage.
A leaf hand-back or unvalidated leaf output is invalid. Before any leaf
replacement, rule out a live writer, reconcile and validate durable output,
and apply the stage's restart and idempotency rules below. The first leaf
launch counts toward three total attempts.

Generating this data set consists of three stages:

1. The orchestrator materializes direct instruction sources and attempts to restore cached artifacts.
2. On a cache miss, preparing expanded raw inputs in `instruction-set-raw/`.
3. Processing the raw inputs by categorizing them into related focus areas, and copying the relevant content verbatim into `focus-areas/*.md`.

# Scope and source provenance

Derive scope from the materialized source files, not from instructions already injected into agent context: user-scoped instructions may be concatenated without file boundaries. In a source declaration, "this file" means that original instruction or focus-area source file, never a generated group file or a file under review. Carry its source path with the declaration when moving content.

Every guideline must retain its effective scope: the conditions under which it applies to reviewed content. Read these conditions together, not just lines labelled `Scope:`:

* File-level frontmatter, including the complete `applyTo` glob list and any other applicability metadata.
* File-wide prose before the first guideline heading, inherited by every section in that file.
* Scope in the guideline's heading or body and in any enclosing section, including exceptions and qualifications.

Preserve the original scope declarations and frontmatter values verbatim alongside the interpreted effective scope. Combine inherited constraints with section-specific constraints; do not let a narrower section silently lose its file-wide restrictions. Preserve explicit exceptions and overrides as written. Alternatives within an `applyTo` list remain alternatives, not cumulative requirements. Interpret globs against paths in the reviewed repository, not paths in the instruction-source or session-state trees; retain any declared path base and the governing directory of authorized nested repository instructions.

Do not invent scope from a source filename or category title. When no restriction is stated, declare `Effective scope: No explicit restriction; interpret the guideline in context.` When applicability is ambiguous or declarations conflict without an explicit resolution, record that uncertainty and its source text; it is not grounds for excluding reviewed content.

Metadata describes applicability, not an additional guideline to categorize separately. Keep it attached through reference expansion, chapter splitting, category merging, deduplication, and final assembly. A category may contain different scopes; its title does not override them.

# Stage 1: materialize sources and restore cached artifacts

The owning orchestrator always executes this entire stage. `ss-review-prep-nested`
never executes it. The orchestrator passes Stage 1 bindings to Stage 2 only
after the cache restore outcome durably confirms a miss or a cache-hit
validation confirms `ValidationFailed`. The handoff contains
the original real `SESSION_STATE`, `SKILL_ROOT`, `PREPARATION_IDENTITY`, the
snapshot's `sourceDirectory`, all `roots`, optional `repositoryRoot`, and the
same `workflowData` document. The handoff identifies this preparation recipe
and starts the worker at `begin-focus-area-generation`.

For an `ss-autoreapprove` handoff, Stage 1 uses
`--user-instructions-only`: the snapshot contains only configured
`COPILOT_CUSTOM_INSTRUCTIONS_DIRS` sources and omits the built-in focus-area
file and repository instructions. A successful snapshot binds an identity even
when it contains no files. `restore-focus-area-cache` rejects empty restore
inputs. Only
`ss-autoreapprove` treats `externalFileCount == 0` as a verified empty
focus-area set and skips cache restore and generation. `ss-review` always
retains the built-in `skill/focus-areas.md`, so it continues through Stage 1.
A nonzero source set can still yield no applicable chapters after Stage 2
removes reviewer-operation guidance; Stage 3 records that as a verified empty
map, not as generation failure.

Before fetching or expanding any external reference, select any authorized
repository instructions as described below, then execute
`pwsh-calls/copy-instruction-sources.md`. It publishes
`instruction-set-source/` in the real session as a complete byte-preserving snapshot:

* The skill's `focus-areas.md` under `skill/focus-areas.md`.
* Every `AGENTS.md` and `*.instructions.md` recursively discovered under each root in `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`, including linked instruction directories and hidden `.github/instructions/` trees, under `external/<root-identity>/` with original relative paths. The root identity binds the configured path and resolved source locations; keep the command's root mapping for resolving original local references and identifying instruction ownership.

The environment variable is a comma-separated directory list on every platform, not a platform PATH list. Surrounding whitespace and empty entries are ignored; relative entries resolve against the command's working directory. Repeated identical absolute roots are included once. There is no shell-variable or tilde expansion. An unset or empty list uses only the built-in focus areas. Existing empty roots are allowed; configured missing or unreadable roots and link cycles are errors, never grounds for silently reducing coverage. Do not require particular instruction filenames or fall back to a co-located instruction checkout.

Discovery excludes the current review's session-state tree, including links into its descendants, so generated copies do not become user instruction sources on a later snapshot.

ONLY IF EXPLICITLY AUTHORIZED (default no), identify each repository instruction
file (e.g. `AGENTS.md`) that governs the reviewed content. Supply the reviewed
repository root and every selected repository-relative path to the snapshot
command, which copies them under `instruction-set-source/review-repository/<root-identity>/`
within the same coordinated snapshot. The root identity binds the selected
absolute path and resolved source locations. Retain the returned repository root mapping
to resolve original local references. Explicitly configured external roots
remain sources even if they overlap the reviewed repository; do not discover
additional repository instructions implicitly. Never copy or edit files in the
published source tree separately from that command.

Treat each direct source as an indivisible verbatim input. Do not summarize, categorize, split, rename based on content, or otherwise transform it before the cache lookup. Topic extraction happens only after a cache miss.

Do not include any other files. Instruction files governing reviewed content are included even when they are also within the review scope.

Use these values in the cache recipes:

* `SKILL_ROOT` is the directory containing this prompt.
* `SESSION_STATE` is the absolute directory containing this review's artifacts.

Retain the snapshot's `sourceDirectory`. The source-root
mappings are all entries in `roots` and, when present, the separate
`repositoryRoot` entry. Retain both for reference expansion and the worker
handoff; `roots` alone does not include selected repository instructions.
Execute `pwsh-calls/restore-focus-area-cache.md` with that source directory; it
infers the active snapshot identity from `SESSION_STATE` and persists the
resolved cache options and `preparationIdentity`. Retain
`preparationIdentity` for the Stage 2 handoff.

The command writes exactly one compact JSON object to standard output. Interpret its `status` field:

* `Hit`: the complete artifacts were restored.
* `Miss`: no reusable complete entry was available; `reason` provides diagnostics.

On `Hit`, validate the restored artifacts by executing the command in `pwsh-calls/validate-focus-area-artifacts.md`.

A successful command returns JSON with `status: "Valid"`. If artifact validation
fails, confirm that the current validation attempt invalidated readiness and
recorded `cache: "Miss"` with reason `ValidationFailed` in
`focus-area-cache-diagnostics.json` before continuing with Stage 2. For any
other failure or an unconfirmed transition (such as a lock or state error),
retain the command diagnostic and follow `error-recovery.md` instead of
starting generation. If validation succeeds, skip the remaining stages. Retain the restored focus
areas and the source-root mappings, including `repositoryRoot` when present, in
the orchestrator checkpoint for later instruction ownership and learning. The
command checks artifact structure, not scope semantics.
Scope verification happens before storage in Stage 3; the cache key includes
this generation recipe and the source contents, and restoration preserves the
verified artifacts byte-for-byte.

On `status: "Miss"`, the orchestrator prepares the Stage 2 assignment and
dispatches `ss-review-prep-nested`; the remaining stages belong to that owner.
The default seven-day freshness window intentionally causes periodic misses so
external references are refreshed. Use `--refresh` only when the user
explicitly requests regeneration.

The restore result and `{{SESSION_STATE}}/focus-area-cache-diagnostics.json` report `userInstructionFileCount` alongside cache Hit/Miss. This counts discovered user-scoped files in the current snapshot, including zero when only built-in guidance is present, on both hits and misses. It excludes the built-in focus areas and separately authorized repository sources.

# Stage 2: prepare expanded raw inputs

Every initial `ss-review-prep-nested` dispatch enters directly at Stage 2 from
a durably confirmed Stage 1 miss or `ValidationFailed` invalidation. Verify
that the assignment binds the original `SESSION_STATE`, `SKILL_ROOT`,
`PREPARATION_IDENTITY`, `sourceDirectory`, `roots`, optional `repositoryRoot`,
and `workflowData`. Treat those values as immutable. Run
`begin-focus-area-generation` with `--preparation-identity`; do not
rediscover sources, restore the cache, or begin a second source snapshot. On a
missing identity or mapping, report an incomplete handoff rather than
reconstructing Stage 1 state.

A replacement owner carrying retained continuation state is already inside an
active generation. It consumes `validatedLeafResult`, uses `preparationState`,
and resumes directly at `continuationStage`. It must skip Stage 1 discovery and
cache restore and must not execute `begin-focus-area-generation`.

Execute `pwsh-calls/begin-focus-area-generation.md` using `--session-state` and `--preparation-identity`.
Retain its returned `sessionState` as `PREPARATION_STATE`. Begin infers the
confirmed restore from `SESSION_STATE` and creates isolated source and raw trees
from the bound snapshot. Do not remove, copy over, or edit the real session's
preparation files. If begin fails, stop and report the blocker to the owning
orchestrator so it can restart Stage 1. Do not rerun Stage 1 in this worker.

All paths in the remaining preparation stages refer to `PREPARATION_STATE`
unless explicitly identified as real-session paths. Pass this exact directory
and the relevant recipes to every nested worker; workers must not use the real
session for generation writes.

Before splitting or editing a raw source, read its frontmatter, file-wide scope, and any enclosing section's scope and retain that context for each chapter. Leave `instruction-set-source/` unchanged so original boundaries and declarations remain available for verification.

Before registering raw source spans, remove chapters that govern only the reviewing agent's operation or publication from `instruction-set-raw/`; enforce those chapters in orchestration instead. Do not remove review criteria for authored agent workflows or their scripts merely because their scope is "agent workflows". Preserve file-wide scope for every retained chapter even when a neighboring operational chapter is removed.

The raw inputs may contain references to other files in the same repo or to external materials (e.g. statements like "Follow the guidelines at [Some API guidelines](https://example.com/some-api-guidelines)"). Materialize referenced guidance into `instruction-set-raw/`; the manifest records the local targets, so later workers do not fetch the links again.

When a local reference resolves to a file already materialized in `instruction-set-raw/`, record its relative path or targeted section's inclusive line range in `outputs` directly without dispatching a nested expansion subagent. For each remaining reference found in `instruction-set-raw/`, instruct an
`ss-review-prep` leaf worker to follow the reference. When a reference targets a specific fragment or section of a newly fetched raw-only file absent from `instruction-set-source`, instruct the worker to select and materialize only the targeted fragment and its required scope context before registering spans, unless other reference claims cover the remaining guidance in that file. Otherwise, instruct the worker to extract any guidelines it finds into one or more categorized `instruction-set-raw/reference-name/*.md` files. Pass the applicable source-root mapping (`roots` entry or `repositoryRoot`) to the worker. Resolve local references relative to their original source file: use the mapping's original path and the source path relative to its snapshot prefix, never this skill's checkout. Instruct the subagent to recurse into the guidelines to extract multiple layers of categorized guidelines that may exist, as well as to follow redirects and try API-based alternate access methods for web apps that do not render as basic HTML (e.g. Azure DevOps Wiki pages, which require API access to load content). Instruct the subagent to watch out for duplicates - if the same URL is reached via different paths, it should only be expanded once. Also have it watch out for pre-expanded content - some references may already contain embedded versions of other references, so title-based matching may also offer opportunities to deduplicate. Some references may also offer links to historical versions of themselves - only keep the latest version of content is multiple versions are offered.

The preparation agent owns reference deduplication and scope merging. Collect known referrers before dispatch and assign only one writer to each expanded target. Pass that worker every known referring source path, section, and inherited scope declaration. Expansion workers report additional referring contexts or duplicate targets to the preparation agent instead of overwriting another worker's output.

Expanded guidance inherits the scope of its referring instruction together with restrictions in the referenced material. Record referrers with the `referenceInput` contract from `data-guides/focus-areas.md`, included in your assignment's `workflowData` document, and `pwsh-calls/update-focus-area-expansion.md`. Pass reference-expansion workers the authoritative absolute `SKILL_ROOT`, resolved absolute `ss-ai` executable path, and absolute paths under that root to `workflow-data.md`, `data-guides/focus-areas.md`, `error-recovery.md`, and `pwsh-calls/update-focus-area-expansion.md`, not unrelated phase guides. Parent reference IDs preserve recursive inheritance; use Read for every expanded target before categorization to obtain all current alternative chains, including later-discovered referrers. Preserve distinct chains as alternatives, never intersect unrelated references or broaden them to unrestricted guidance. Apply the same rules to same-repository references.

For fragment- or section-scoped references into a multi-section file (including an already-loaded instruction file), record the targeted section's inclusive line range (`{ "path", "startLine", "endLine" }`) in `outputs` rather than claiming the whole file so unrelated chapters do not inherit the referral. For newly fetched raw-only files absent from `instruction-set-source`, materialize only the targeted fragment and its required scope context unless other reference claims cover the remaining guidance. See `data-guides/focus-areas.md#reference-expansion` for the output shape, `counterpart` span mapping for edited direct files, and validation rules.

Keep registered source spans stable: direct referrers name the unchanged materialized sources, and nested referrers name frozen expanded outputs. Do not rewrite links in these files; the manifest maps referrers to their expanded local outputs. A failed reference remains as a failure record, not silently deleted guidance. Remove reviewer-only operational chapters from raw inputs before registering spans into those inputs; never mutate a registered expanded source afterward.

Before expansion, initialize `focus-area-expansion-status.json` with `pwsh-calls/update-focus-area-expansion.md`. Register each reference before fetching it. Workers return `referenceResult` drafts; the preparation agent records Complete or Fail outcomes and registers additional referrers. Finalize only after discovery and all attempts finish. The command derives Complete or Degraded and refuses pending references. The current review may use degraded guidance, but the cache-save command derives its input state from the validated manifest and never caches degraded inputs.

Immediately before `finalize`, perform a normative prose-only referral sweep
over all of `instruction-set-raw/`. Inspect prose that imports policy without a
Markdown link or an explicit path, including phrases such as "follow", "apply",
"governed by", "as required by", and named policy documents or standards. A title
or topic match is only a discovery lead; it does not prove an import. Confirm
that the referring span incorporates normative guidance, then register the
actual incorporating span and the referenced target. When only a section or
exception is incorporated, use a fragment-qualified target URI such as
`target#section` and claim that section's inclusive line range so a whole-file
referral keeps its full output. Preserve an `uncertainties` entry for genuinely
ambiguous prose. Do not register incidental topical mentions, examples, or
comparisons as policy imports.

# Stage 3: generate and store focus areas

The external references we expanded into `instruction-set-raw/` are not well categorized, as they just follow the schema of the external documentation. Some of the external references may be large libraries of content, potentially uncategorized.

Read `focus-area-format.md` and use its schema for every categorization handoff. Freeze the raw inputs after expansion, scope merging, and operational-chapter removal. Assign stable chapter IDs and complete raw line ranges before dispatch.

Divide the chapters between `ss-review-prep` leaf workers. Each worker writes one `focus-area-parts/<worker-id>.json` under `PREPARATION_STATE` using exactly the schema in `schemas/focus-area-map.schema.json`. Pass the preparation directory, format document, assigned chapter IDs and ranges, original source paths, enclosing scope declarations, complete frontmatter, reference provenance, authoritative absolute `SKILL_ROOT`, resolved absolute `ss-ai` executable path, and absolute paths under that root to `focus-area-format.md`, `schemas/focus-area-map.schema.json`, `workflow-data.md`, `data-guides/focus-areas.md`, `error-recovery.md`, and `pwsh-calls/update-focus-area-map.md`; a detached chapter alone is insufficient. Workers contribute category assignments and scope judgments, not assembly code. Require detailed categories rather than over-summarization.

Workers append typed one-chapter drafts using `pwsh-calls/update-focus-area-map.md`. Validate each returned worker map with `pwsh-calls/validate-focus-area-map.md` before accepting it, and check its chapter IDs against the assignment. Repair malformed drafts at the producer; do not add aliases, defaults, or replacement patches. Use the same prepared Append command to combine validated maps into `focus-area-map.json`, retaining every assigned chapter exactly once. Use Regroup to resolve category collisions or merge similar categories without rewriting chapter metadata.

If filtering reviewer-operation chapters leaves `instruction-set-raw/` with
zero non-blank lines and expansion is `Complete`, record the verified empty
outcome with `update-focus-area-map --operation empty`. This operation writes
one map with empty `categories` and `chapters`; it does not treat a missing,
degraded, or failed generation as empty. Do not append chapters afterward.
Assembly publishes the explicit empty marker and an empty `focus-areas/`
directory through the normal transaction.

Inspect the merged map. If it contains more than 128 categories or some categories with only one chapter, merge similar categories. Aim for similarly-sized categories (by chapter count) of at least 2-3 chapters each (or more, if required to fit into the 128 categories limit). Prefer grouping similarly-scoped guidelines when topics fit, but mixed scopes are allowed. Keep mutually constraining chapters from the same source file (such as panic policy, panic propagation, and non-suppression rules) in the same focus area rather than splitting them across separate reviewers. Change category assignments only; preserve each chapter's scope rather than replace it with a category-wide approximation.

Execute `pwsh-calls/assemble-focus-areas.md` to validate complete raw-input coverage and mechanically render `instruction-set-categories.md` and `focus-areas/*.md`. A failure must be repaired in the map or source preparation before retrying. Do not create a session-local assembler or manually edit the generated Markdown.

The assembler copies headings and bodies from source ranges, retaining their text and heading levels with normalized LF line endings. It adds separated per-chapter `Effective scope:`, `Scope declarations:`, and `Source:` metadata, with complete alternative referring contexts, verbatim declarations, and explicit uncertainty evidence. Source paths resolve from the named source root, never the generated group file.

For example, `applyTo: "**/*.ps1,**/*.psm1"` together with a file preamble limiting instructions to agent workflows and a section limited to published scripts yields an effective scope requiring an agent-workflow script that is published and matches either glob. Other sections in that group need not share those restrictions. A general documentation guideline placed in that group remains general.

Supply `pathScope` as defined in `focus-area-format.md`. Use null unless the
complete effective scope is solely a set of explicit path alternatives. The
example above requires null because publication and workflow roles are semantic
conditions. Do not infer a path-only scope from titles or discard exceptions to
obtain a filter. The assembler preserves the complete section map in
content-bound metadata so the semantic precursor can compare every alternative
applicability context with each file group.

For mixed author/reviewer file-wide preambles, preserve the preamble verbatim
in `declarations`. State only the authored-artifact applicability in the
chapter's `effectiveScope`; reviewer-only session or publication obligations do
not become reviewed-content findings. Use `pathScope: null` when author/reviewer
role or any cross-file semantic condition contributes to applicability. Keep
the canonical provenance, fragment, and mixed-preamble rules concise by
following `focus-area-format.md` rather than restating variants in each
assignment.

The assembler does not deduplicate. Preserve separate raw chapter contributions even when their text is identical. Deduplicate references during expansion instead, retaining all source attribution and distinct applicability contexts as alternatives associated with their respective sources.

## Scope verification

A session must have only one live preparation attempt from verification through
publication. Stop any previous preparation attempt completely before starting a
replacement, and finish or abandon an existing attempt rather than starting an
overlapping one in the same session.

An owner assignment carrying retained continuation state is already inside an
active generation. Consume its `validatedLeafResult`, use its `preparationState`,
and resume directly at `continuationStage`. Do not rerun Stage 1 discovery or
cache restore and do not execute `begin-focus-area-generation`.

Stage 3 applies to every generated map, including a verified empty map. A zero
chapter generation is publishable only after its scope-verification record
confirms that no applicable guidance was omitted.

Run `inspect-focus-area-map --mode summary` to obtain the `mapSha256`,
chapter count, and category chapter assignments. For an empty map or a map with
one category, use the single-leaf fast path: dispatch one `ss-review-prep`
leaf with `model: "gpt-6.1-terra"` and `reasoning_effort: "medium"` to verify and
finalize the record. Give it the same authoritative skill root, resolved
`ss-ai` executable path, and absolute guide and recipe paths required below for
each shard leaf. The owner may not synthesize `clean`. An empty-map leaf must
confirm `emptyMapConfirmed: true`.

For two or more categories, partition categories without splitting one
category across shards. Use one category per shard when the category count is
at most 16; otherwise bin-pack by descending chapter count into at most 16
balanced shards. Before launch, persist every shard's `shardId`, `categoryIds`,
discoverable `attemptName`, distinct `inputPath`, dispatch state, and null
agent identifier. Use
`{{PREPARATION_STATE}}/scope-verification-shard-<n>.json` for each concurrent
input so no two leaves share one draft path. Launch the category leaves in
parallel as `ss-review-prep`, `gpt-6.1-terra`, `reasoning_effort: "medium"`,
passing the exact attempt name as `name`, then record every agent identifier.
If nested runtime dispatch is unavailable, emit one
`NESTED_TASK_DISPATCH_REQUIRED` hand-back per shard.

Each shard leaf receives `PREPARATION_STATE`, the generation identifier, its
category identifiers, distinct input path, authoritative absolute `SKILL_ROOT`,
resolved absolute `ss-ai` executable path, and absolute paths under that root
to `pwsh-calls/inspect-focus-area-map.md`,
`pwsh-calls/update-focus-area-verification.md`, `workflow-data.md`,
`data-guides/focus-areas.md`, and `error-recovery.md`. For every assigned
category it:

1. Pages `--mode chapters --category-id <id> --include-text` through
   `complete: true` and semantically verifies every chapter's effective scope,
   declarations, uncertainties, path scope, and provenance.
2. Pages `--mode compare --category-id <id>` through `nextAfter: null` and
   verifies that the staged category artifact matches the rendered map.
3. Records current-digest `verified` or `defect` chapter observations with
   `update-focus-area-verification --operation record`. It uses
   `appendOmissions` for omissions. It omits `verdict` for a neutral shard and
   uses `needsRepair` only alongside at least one defect or omission. It never
   submits `clean`.

Drain and reconcile all live or uncertain shard attempts before any repair or
finalization. A late neutral record must not demote a clean result to progress.
Then run status paging until `nextAfter` is `null` and validate each assigned
category: every chapter is either absent from `remainingChapterIds`, proving a
current verified digest, or present in current-digest `defectChapterIds`.
`status` exposes `omissions` and `summary`; stale defects stay in remaining
work and do not count as fresh defect evidence. If a shard exits without all
chapter records, map remaining identifiers to categories and dispatch
replacement shards for those categories rather than routing them to repair.

Route a current defect or durable omission to repair:

* For a map-only defect, replace the affected chapter identifiers and append a
  new boundary piece when needed. Reassemble, map `remainingChapterIds` to
  categories, and dispatch parallel re-verification leaves only for affected
  categories.
* For an expansion defect, including a referral or range adjustment, use
  `reopen-focus-area-expansion.md`, finish the corrected expansion and map
  update, and reassemble. Reverify remaining categories in parallel; a reopen
  that removes verification state naturally leaves every category to verify.

Continue until current remaining, defect, and stale counts are zero. Do not
use prior `outputsMatch` as a repair predicate: a map-only reorder can preserve
every chapter digest while invalidating an older outputs digest.

Dispatch one lightweight `ss-review-prep` finalizer with
`model: "gpt-6.1-terra"`, `reasoning_effort: "medium"`, its own
`scope-verification-finalizer.json`, shard summaries, and outstanding
omissions. Supply the authoritative absolute `SKILL_ROOT`, resolved absolute
`ss-ai` executable path, and the same absolute workflow-data, focus-area, and
inspection or update recipe paths required by shard leaves. The finalizer must
not reread already verified chapter text. It
runs whole-map summary and paged whole-map `compare` through `nextAfter: null`,
pages status through `nextAfter: null`, independently checks the rendered
artifacts and cross-category omissions, and inspects a repaired chapter only
when needed to decide an omission. It submits `clean` with fresh
`mapSha256`, `outputsSha256`, explicit empty `omissions`, and a fresh nonblank
summary only when no omission remains. Otherwise it submits `needsRepair` with
only the unresolved omissions, and the owner starts another targeted repair
cycle.

The nested owner then verifies status reports `complete: true`,
`outputsMatch: true`, and `verdict: "clean"`. Any `record` clean binding must
come from the leaf's own current `compare`; the owner never manufactures it.
Uncertain source meaning remains an uncertainty rather than a guess, and
structural validation alone cannot establish semantic correctness.

Verify every non-null `pathScope` specifically: it must describe the complete
inherited and local applicability, including every alternative and exception.
Any role, cross-file concern, or uncertainty that cannot be expressed by this
path-only contract requires null. Path criteria feed semantic whole-group
triage; they do not by themselves prove every per-file exclusion. An
unjustified narrowing is a coverage error because the filter may omit a
plausible focus-area/group pair.

After scope verification, execute `pwsh-calls/publish-focus-area-generation.md`
with `--session-state`. Publication infers the active generation from
`SESSION_STATE`, validates it, and installs its outputs and receipt.
For any failure, stop and report the blocker to the owning orchestrator so it
can restart Stage 1. Do not rerun Stage 1 in this worker, copy outputs, or adopt
another generation's receipt.

Validate the published artifacts in the real session by executing the command
in `pwsh-calls/validate-focus-area-artifacts.md` with `--session-state`.

A successful command emits JSON with `status: "Valid"`. If it reports invalid
artifacts, repair the preparation map or sources, reassemble and verify the
private generation, then publish and validate again. Do not edit published
artifacts or begin the review phase with invalid artifacts.

Before storing, require finalized expansion. The save command reads and validates `focus-area-expansion-status.json` itself.

Invoke the command in `pwsh-calls/save-focus-area-cache.md` with `--session-state`.

The command emits one compact JSON object. `status` is `Stored` for a new entry, `Existing` when an equivalent entry already exists, or `Bypassed` when storage was intentionally skipped. `reason` explains bypasses. `Degraded` input always produces `Bypassed` and is never published.

The cache always stores and restores the complete focus-area set. Do not select, filter, sample, or omit focus areas based on the current review content. Return the source-root mappings, including `repositoryRoot` when present, and generated focus areas to the parent so it can bind review work to this preparation and retain source ownership in its checkpoint.
# Focus-area categorization format

Categorization workers and the preparation agent exchange JSON, not Markdown.
`schemas/focus-area-map.schema.json` defines the versioned wire format.
`ss-ai workflow validate-focus-area-map` validates worker maps;
`ss-ai workflow assemble-focus-areas` validates the complete merged map and
renders the category catalog and focus areas.
Do not write an assembly script or edit generated Markdown.
The preparation agent supplies the generation-specific preparation directory;
workers use it for source spans, map drafts, and generated artifacts. The
review session receives those artifacts only after successful publication.

## Document

Every map has `schemaVersion: 2`, `categories`, and `chapters`. All properties
shown in the schema are required; unknown properties are rejected. Arrays remain
arrays even when empty or containing one item. Use `[]` for absent declarations,
reference origins, or uncertainty; do not omit these fields or use `null`.

Categories contain a unique `id` and a nonblank, single-line `title`. Identifiers
use lowercase letters, digits, and separating hyphens. A chapter has a unique
`id`, one existing `categoryId`, a `content` span, and nonempty `applicability`.
`sources` may be omitted or `null` only for an unchanged direct file because
native validation derives the canonical `instruction-set-source` span. Assign
chapter IDs before dispatch so workers cannot rename or
silently duplicate assigned chapters. Each category must have a chapter.

Each worker writes the same document shape for its assigned chapters. The
preparation agent checks returned chapter IDs against that worker's assignment,
then combines the documents into `focus-area-map.json` using
`pwsh-calls/update-focus-area-map.md`. Workers use the same prepared Append
command for one-chapter drafts; Replace applies corrections to existing chapter
IDs without editing other records. A repair that splits one chapter at a newly
claimed output boundary requires Replace for the adjusted existing chapter and
Append for each new chapter, even when the split introduces no new raw file.
Merge
equivalent category IDs and titles explicitly; conflicting titles require a
decision. Category regrouping changes only `categories` and chapter `categoryId`
values, not chapter content, provenance, or applicability.

## Source spans

A span has `root`, `path`, `startLine`, and `endLine`. Roots are exactly
`instruction-set-source` or `instruction-set-raw`; paths are relative to that
named root, with exact source spelling. Both path separators are accepted.
Roots resolve under the assigned preparation directory, not the real review
session.
Absolute paths, traversal components, and symbolic links are not accepted.
Line numbers are one-based and inclusive. The files must remain unchanged from
categorization through assembly. A changed source requires renewed categorization
of affected spans, not a guessed line-number adjustment.

`content` must refer to `instruction-set-raw` and include the complete guideline
heading and body. Chapters' content spans must not overlap. Heading levels and
repeated heading names have no identifying role: selection uses line ranges.
Split nested sections into disjoint chapter ranges; retain any genuinely
external enclosing text needed by each child in `declarations`. A parent content range must not
include a separately assigned child's content.
`sources` has three forms. For unchanged same-path direct files, omit it and let
native validation derive one exact `instruction-set-source` span. For edited,
moved, or split direct files, provide ordered, disjoint source spans whose
concatenated text matches content after trimming only boundary blank lines;
internal whitespace and internal blank lines remain exact. Use
`instruction-set-raw` only for expanded content absent from
`instruction-set-source` and claimed by finalized reference output.

Text is read by the tools from these spans. Do not copy guideline text,
frontmatter, or enclosing declarations into JSON string fields. The renderer
preserves all characters within each selected line and uses LF line endings and
a final newline. It does not perform heading lookup or compare newline encodings.

## Applicability

Each `applicability` item describes one complete alternative context in which
the chapter applies. Within that context:

* `effectiveScope` states the combined inherited and local conditions, explicit
  exceptions, declared path base, and governing directory where relevant.
  With no explicit restriction, use exactly
  `No explicit restriction; interpret the guideline in context.`
* The rendered `content`, true YAML frontmatter, and verified structural
  preamble are implicit local evidence. `declarations` contains only external,
  enclosing, sibling, or inherited spans not represented there. Preserve
  enclosing or sibling exceptions
  here even when their own chapters are assigned to other categories.
* `origins` contains the reference chain's source URLs or same-repository
  reference locations, in order from referrer to target. Direct provenance
  (`origins: []`) belongs on the chapter that directly sources that content.
  Inherited alternatives belong only on chapters covered by the claimed target
  output and include `referrer -> ... -> target`; never move an inherited chain
  onto a referring chapter. Retain every distinct referring context as its own
  applicability item; unrelated referrers are alternatives, not constraints to
  intersect. A narrowed imported exception uses a fragment-qualified target
  reference such as `target#section`, claims only that section's inclusive line
  range, and narrows `effectiveScope` to the imported exception. It never
  replaces the direct empty-origin alternative for directly sourced content.
  Section-scoped reference outputs bind their chains only to
  chapters whose `content` span is contained within those output line ranges;
  split chapters at output boundaries rather than partially overlapping them.
  For moved, split, or edited direct guidance, retain ordered, disjoint
  `instruction-set-source` spans in `sources` whose verbatim lines match the
  chapter's nonblank content (boundary blank lines are allowed) to establish
  direct provenance. Every directly sourced chapter in a file with any claimed
  reference outputs must retain an empty-origin (`origins: []`) direct
  applicability alternative, and every nonempty-origin alternative must match a
  covering reference chain for that chapter. Do not leave unclaimed chapters in
  raw-only files absent from `instruction-set-source`.
* `uncertainties` contains objects with a nonblank `reason` and nonempty
  `evidence` spans. It is always present, including when empty. Evidence is
  copied verbatim by the renderer. Uncertainty cannot justify excluding content.

### Path criteria for semantic filtering

Distinguish a governed target from cross-file evidence used to interpret it. A
rule governs the target artifact or activity named by its scope; a related file
consulted only as evidence does not itself acquire that rule unless the
declarations say so. Set `necessaryPathScope` whenever path globs are a
conservative necessary condition, even if semantic conditions also apply.
Set optional `pathScope` to null whenever cross-file
applicability, reviewer role, semantic exceptions, mixed path-and-role scope, or
uncertainty contributes to the complete alternative. A non-null `pathScope` is
valid only when explicit paths alone express the entire applicability
alternative, and then `necessaryPathScope` must be identical. An absent value
also requires review.
Only a complete effective scope expressible solely as path alternatives may use
`{ "base": ".", "include": ["**/*.ps1", "**/*.psm1"] }`. The base is the
repository root (`.`) or an explicit repository-relative governing directory.
Use slash-separated paths, literal segments, `*` and `?` within a segment, and
`**` as a complete segment for any directory depth. Expand simple alternatives
into separate patterns; do not use negation, braces, character classes, or
traversal segments. Non-path exceptions or cross-file applicability require null,
not an approximation based on a filename or category title.

Native preparation inherits verified structural file-wide preambles
automatically; they do not belong in `declarations`. Describe the authored-artifact applicability in
`effectiveScope`; do not turn reviewer-only session or publication obligations
into reviewed-content findings, and do not strip the mixed preamble merely to
make the scope path-only.

Automatic local context and external declarations must support the complete
path-only meaning, with no uncertainty. Each section and each distinct referring context retains its own
value. Preparation's scope verification checks these judgments against the
source. Matching is case-insensitive conservatively: this can retain extra
review work, but cannot exclude a possible case-sensitive match.

The assembler embeds a versioned, content-digest-bound map in each focus-area
Markdown file. Cache storage preserves it with the guidance. The precursor
semantic-filter pass reads the complete applicability catalog, including every
alternative's `effectiveScope`, `necessaryPathScope`, `pathScope`, `origins`, and `uncertainties`,
against each file group. Path criteria can make a group decision decisive
without reading reviewed file contents, but they are inputs to semantic judgment
rather than a complete deterministic predispatch glob filter. The full
snapshotted focus-area file resolves an inconclusive catalog entry.

Precursor pruning decides whole-group relevance and retains a plausible match.
It is distinct from a review worker's proof of per-file scope exclusion inside a
selected group. That worker still must establish concrete exclusion evidence
from the focus-area text. Semantic, unsupported, missing, and uncertain scope
criteria cannot be collapsed into a false path-only rule. Never author or edit
the embedded map directly.

Declarations must not duplicate chapter content or automatically inherited
local context. Uncertainty evidence may overlap other external context spans
because it demonstrates the ambiguity.

For example, this map describes a raw chapter at lines 6-8 whose source has
frontmatter at lines 1-3 and inherited scope at line 4:

```json
{
  "schemaVersion": 2,
  "categories": [{ "id": "script-contracts", "title": "Script contracts" }],
  "chapters": [{
    "id": "named-arguments",
    "categoryId": "script-contracts",
    "content": {
      "root": "instruction-set-raw",
      "path": "external\\<root-identity>\\.github\\instructions\\powershell.instructions.md",
      "startLine": 6,
      "endLine": 8
    },
    "sources": [{
      "root": "instruction-set-source",
      "path": "external\\<root-identity>\\.github\\instructions\\powershell.instructions.md",
      "startLine": 6,
      "endLine": 8
    }],
    "applicability": [{
      "effectiveScope": "Agent-workflow scripts matching either **/*.ps1 or **/*.psm1.",
      "necessaryPathScope": {
        "base": ".",
        "include": ["**/*.ps1", "**/*.psm1"]
      },
      "pathScope": null,
      "declarations": [],
      "origins": [],
      "uncertainties": []
    }]
  }]
}
```

The numbers in this example refer to that illustrative source layout, not fixed
positions in real instruction files.

## Validation and generated artifacts

Execute `pwsh-calls/validate-focus-area-map.md` on each worker map before accepting
it. Validation checks schema shape, identifiers, category references, safe source
paths, line bounds, and non-overlapping chapter content. It does not coerce
alternate field names or fill missing properties. Repair the producer's JSON
when validation fails.

Execute `pwsh-calls/assemble-focus-areas.md` on the merged map. Before writing
anything, the assembler additionally requires no more than 128 categories and
coverage of every nonblank raw-input line by chapter content, external
declarations, or uncertainty evidence. True YAML frontmatter and
non-substantive structural preambles receive automatic coverage; substantive
headingless guidance must be an explicit chapter. Validation returns every
uncovered interval in one response. This coverage check detects missing material; the
preparation agent still verifies that guidance was not misclassified as metadata.

The assembler renders `instruction-set-categories.md` and
`focus-areas/focus-<category-id>.md` in map order. Metadata is local to each
chapter, even when scopes happen to be identical. Each applicability alternative
retains its own declarations, origins, and uncertainty. Preserve separate raw
chapter contributions even when their text is identical. Deduplicate referenced
material during expansion, with every referring context retained, rather than
dropping chapter coverage during assembly.

Both outputs are replaced as a set, with rollback on installation failure.
Validation errors leave existing outputs untouched. Successful regeneration
removes obsolete generated categories. Worker maps and the merged JSON are
generation intermediates; cache hits restore the rendered, verified artifacts
and do not require these intermediates.

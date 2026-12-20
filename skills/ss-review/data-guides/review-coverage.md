# Review coverage

Phase 2B workers read one immutable reviewer input. The worker returns a
`reviewerAttempt` with all four required fields: `schemaVersion: 1`,
`reviewerId`, `excludedFiles`, and `assessments`. `excludedFiles` records only
explicit scope exclusions. `assessments` lists typed candidate-issue
assessments; an empty list proves completed inspection with no candidate issue.

The immutable review-filter matrix supplies precursor exclusions. Aggregation
preserves those decisions and combines them with the worker output. It does not
require per-file `reviewed` rows, batch receipts, repair identifiers, or a
second replay journal.

Native aggregation validates every assigned reviewer and writes
`review-detection.json`. It also writes one `writeup-manifest.json` item for each
assessment. Missing or invalid reviewer output blocks Phase 2C. Explicit empty
assessments complete the reviewer.

Phase 2C workers format findings from the writeup manifest. Their private output
is a `writeupAttempt` with `schemaVersion: 1` and a bare authored `finding`;
tool-owned record fields are not supplied by the worker. Aggregation validates
the authored content and writes `findings-index.json` once. After publication,
late outputs do not alter the accepted index.
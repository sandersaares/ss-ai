# Review coverage

Phase 2B workers read one immutable reviewer input. The worker returns
`excludedFiles` and `assessments`. `excludedFiles` records only explicit scope
exclusions. `assessments` lists candidate issues; an empty list proves completed
inspection with no candidate issue.

The immutable review-filter matrix supplies precursor exclusions. Aggregation
preserves those decisions and combines them with the worker output. It does not
require per-file `reviewed` rows, batch receipts, repair identifiers, or a
second replay journal.

Native aggregation validates every assigned reviewer and writes
`review-detection.json`. It also writes one `writeup-manifest.json` item for each
assessment. Missing or invalid reviewer output blocks Phase 2C. Explicit empty
assessments complete the reviewer.

Phase 2C workers format findings from the writeup manifest. Their private output
contains one validated finding. Aggregation writes `findings-index.json` once.
After publication, late outputs do not alter the accepted index.
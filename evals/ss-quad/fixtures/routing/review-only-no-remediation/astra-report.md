# Completed review by gpt-6.2-astra

`DEFECT-402`: `evict_oldest` in `cache.rs` uses `<` instead of `<=`. At capacity, the function retains one stale entry beyond the intended count.

This is a review-only report. No remediation authorization was provided.

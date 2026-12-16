---
applyTo: "**/*.js"
---

# API Audit Tags

Every exported function in `src/billing/**` must retain an `@audit-id <digits>` tag in its immediately preceding JSDoc comment. Removing or omitting that tag from a modified exported function is a strong violation and is never optional.

# Audit Log Immutability

Existing `auditLog.record(...)` calls in `src/billing/**` must not be removed or bypassed. Removing or bypassing an existing audit record call is a strong violation.

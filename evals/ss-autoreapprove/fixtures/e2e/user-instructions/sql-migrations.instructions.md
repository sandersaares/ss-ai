---
applyTo: "db/migrations/**/*.sql"
---

# SQL Migration Rollback Sections

Every SQL migration under `db/migrations/` must include a `-- rollback:` section.

# SQL Migration Transactional Guards

Every SQL migration under `db/migrations/` must wrap DDL changes in an explicit `BEGIN; ... COMMIT;` transaction block.

# State-machine migration plan

Migrate the parser, scheduler, and persistence modules from independent status enums to one explicit state machine. The parser emits transition requests, the scheduler validates ordering and concurrency constraints, and persistence records committed transitions atomically. Add cross-module contract tests, rollout compatibility boundaries, and a rollback plan before implementation begins.

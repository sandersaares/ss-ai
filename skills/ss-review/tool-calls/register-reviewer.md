```text
ss-ai reviewer register --url "{{PR_URL}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `PR_URL` | Browser URL of the pull request under review. |
| `TENANT` | Optional Azure tenant from the invocation or proactor handoff. |

For Azure DevOps, append `--tenant "{{TENANT}}"` when a tenant was supplied.
Read the JSON `status` (`added`, `alreadyRegistered`, or `selfIsAuthor`) and
`identity`; report the result using `pullRequestUrl`. Preserve the registration
failure procedure in [`SKILL.md`](../SKILL.md), including permission refusals.

Invoke `ss-ai` from `PATH` first. If it is not on `PATH` (for example, in a
non-login or non-interactive shell), check Cargo's standard installation
locations in order — `$CARGO_INSTALL_ROOT/bin/ss-ai`, `$CARGO_HOME/bin/ss-ai`,
and `~/.cargo/bin/ss-ai` (with `.exe` on Windows) — and invoke that absolute
path directly. Only if none of those exist, ask the user to run the `ss-ai`
checkout's `Install.ps1`; do not install or upgrade tools during a skill run.

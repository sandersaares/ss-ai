```text
ss-ai workflow test-review-report-tools --skill-root "{{SKILL_ROOT}}" --tools-directory "{{TOOLS_DIRECTORY}}"
```

| Placeholder | Description |
| --- | --- |
| `TOOLS_DIRECTORY` | Shared user-local tools directory: `%LOCALAPPDATA%/ss-review/tools` when `LOCALAPPDATA` is set, otherwise `~/.local/share/ss-review/tools`, expanded to an absolute path. |

Run in the review's actual host/container/WSL distribution, as the same user and with the same
environment and working directory that will render reports. The command emits JSON with
`hostSupported`, nullable `pandoc`, `node`, `mermaid`, and `browser` paths, a `missing` array,
and a `diagnostics` array. Each path is non-null only when discovery verifies that component
is present and ready. When the host is supported and nothing is missing, it also renders a temporary HTML report containing a Mermaid diagram
through the production renderer, then removes the probe files.

Readiness requires a successful exit, `hostSupported: true`, and empty `missing` and
`diagnostics` arrays. A nonzero
exit, absent result, or reported missing tool means setup is incomplete. Preserve error output:
it can identify incompatible runtimes, missing shared libraries, or a sandbox failure even
when every executable exists. A browser download, npm success, or a report without diagrams
does not establish readiness.

If `hostSupported` is false, skip the installation prompt, record the diagnostic, and fall
back directly to Markdown. If setup is incomplete on a supported host, read [`report-tool-setup.md`](../report-tool-setup.md) at the skill root and follow its applicable
platform procedure. Ask the user for permission before installing anything, including Ubuntu
system packages. Do not silently ignore missing tools, install without permission, or infer
permission from an unanswered question. Apply the skill's user-decision rules.

Rerun this check after installation or repair. Record the user's choice and readiness outcome
in the session's prose checkpoint so a declined installation does not cause repeated questions.
If the user declines, or setup fails, report the specific limitation and continue with Markdown
audit documents. Initial overview publication posts Markdown comments inline and does not need
these HTML tools. Never describe a failed probe or a partially completed install as success.

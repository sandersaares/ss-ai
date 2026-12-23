```text
ss-ai workflow prepare-markdown --path "{{SESSION_STATE}}/findings.json" --output-directory "{{SESSION_STATE}}/rendered" --finding-id "{{AUDIT_FINDING_ID}}" --audit-document-path "{{SESSION_STATE}}/audit-findings.md" --overview-path "{{SESSION_STATE}}/content-overview.md"
```

Renders the findings the audit must decide: one file per finding under `rendered/`, and one
`audit-findings.md` collecting them for document review. In-session review displays each
per-finding file verbatim, using the emitted `findings` entries' `findingId` and absolute `path`
rather than reconstructing prose or enumerating old files in the output directory. `--audit-document-path`
honours `--finding-id`, so both cover only the named findings - policy-approved findings
are not rendered and not presented. `--overview-path` prepends the content overview
to that document so the auditor has it before the findings. The emitted JSON reports `auditDocumentPath` and `auditDocumentUri`. In clients with
`publish_chat_update`, attach `auditDocumentPath` as a typed local file/document attachment
according to the active tool schema. Retain the absolute `auditDocumentPath` as inline code
and omit `<file:///...>` Markdown links from the update message. When
`publish_chat_update` is unavailable or fails, including when it rejects a path or returns an
error, report the limitation and fall back to an ordinary assistant message presenting
`auditDocumentUri` as a named Markdown link whose destination is enclosed in angle brackets:

[Review audit (Markdown)](<file:///path/to/audit-findings.md>)

Replace the example destination with the emitted URI. In that fallback, write the link directly
as Markdown, not inside backticks or a fenced or indented code block, and do not quote the
destination URI or path inside the link. Retain `auditDocumentPath` separately as inline code.
Inline code preserves Windows backslashes that Markdown would otherwise interpret as escapes,
including the separator before `.copilot`.
Render that exact document with [`render-report-html.md`](render-report-html.md) and present HTML first, retaining this
Markdown path alongside it as the canonical fallback. Skip this selection command when there are
no audit findings; an empty identifier list selects every finding.

`--context-path` is optional and is valid only with `--destination tracker`.
Do not pass a context path for this Markdown audit rendering.

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `AUDIT_FINDING_ID` | One of the `auditFindingIds` from [`poll-classification.md`](poll-classification.md); repeat `--finding-id` for every identifier. |

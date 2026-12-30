```text
ss-ai workflow render-review-html --path "{{MARKDOWN_PATH}}" --output-path "{{HTML_PATH}}" --skill-root "{{SKILL_ROOT}}" --tools-directory "{{TOOLS_DIRECTORY}}" --title-path "{{TITLE_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `MARKDOWN_PATH` | Absolute path of the canonical Markdown document. For audit, use the emitted `auditDocumentPath`. |
| `HTML_PATH` | Absolute sibling HTML path, such as the session's `audit-findings.html`. |
| `TOOLS_DIRECTORY` | Absolute shared user-local tools directory from [`check-report-tools.md`](check-report-tools.md). |
| `TITLE_PATH` | Absolute path to a UTF-8 file containing the reader-facing title, such as `Review audit`. |

Write the title file in session state. The output directory must be writable. The native process
keeps the caller's working directory.

The command emits JSON containing `sourcePath`, `sourceHash`, `htmlPath`, `htmlUri`, `htmlHash`,
and `diagramCount`. On every document presentation when HTML rendering succeeded and
`open_canvas` is available, open or focus `htmlUri` in the `browser`
canvas using `canvasId: "browser"`, the stable `instanceId: "ss-review-audit"`, and
`input: { url: "<htmlUri>", title: "Review audit", placement: { focus: true } }`. When
`invoke_canvas_action` is available, also call it for that same `instanceId` with
`invoke_canvas_action` using `actionName: "navigate_page"` and
`input: { url: "<htmlUri>" }` so an existing panel loads the current document. This applies
to resumed audits, freshness or destination re-renders, amendments, and later proactor cycles.
Report a canvas-opening or navigation failure or missing capability explicitly
and continue with the available file presentation.

When `publish_chat_update` is available, attempt to deliver the audit message with `htmlPath`
and the canonical Markdown `auditDocumentPath` as typed local file/document attachments,
according to the active tool schema, alongside their absolute paths as inline code. These
attachments produce clickable cards that open the files in the Copilot App canvas. Omit
`<file:///...>` Markdown links from `publish_chat_update`'s `message`.

When `publish_chat_update` is unavailable or fails, including when it rejects a path or returns
an error, report the limitation and fall back to an ordinary assistant message presenting
`htmlUri` and `auditDocumentUri` as named Markdown hyperlinks. Enclose each destination in
angle brackets so paths containing parentheses remain clickable:

[Review audit (HTML)](<file:///path/to/audit-findings.html>)

Replace the example destination with the emitted URI and follow the same syntax for
`auditDocumentUri`:

[Review audit (Markdown)](<file:///path/to/audit-findings.md>)

Write links directly as Markdown, not inside backticks or a fenced or indented code block,
and do not quote the destination URI or path inside a link. Retain the absolute HTML and
canonical Markdown paths separately as inline code. Inline code preserves Windows backslashes
that Markdown would otherwise interpret as escapes, including the separator before `.copilot`.
The Markdown URI is the `auditDocumentUri` emitted by [`render-findings.md`](render-findings.md).
Do not start a server or upload the audit to preview it.

If tools are missing or fail to launch, follow [`check-report-tools.md`](check-report-tools.md) and its conditional platform
setup guide. Keep the full diagnostic, including missing shared-library or sandbox errors.
Respect the installation decision already recorded for this run; request permission only for
setup not already decided. Retry only after approved setup passes the HTML/Mermaid probe.
If installation is declined or fails, use the Markdown fallback explicitly.

Other rendering failures also leave Markdown available: notify the user, omit the HTML
attachment and HTML inline path, attach and show `auditDocumentPath` only, and present that
document.
Never present a pre-existing HTML file as current after a failed render or changed Markdown source.
Rendering is presentation only; findings and approval state still come from the structured records.

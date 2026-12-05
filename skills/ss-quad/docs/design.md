# ss-quad design

## Purpose

`ss-quad` gives a top-level coordinator session a standard way to divide work
between task-specific subagents. By default, the coordinator uses Gemini 4 Neon
for design and planning, MAI Code 2 for implementation and textual artifacts,
and GPT 6.2 Astra for investigation, debugging, and peer review. More specific
instructions from other skills take precedence over these defaults.

The skill applies whenever the current session coordinates work at the top
level. It does not provide an outcome or workflow by itself.

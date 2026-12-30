//! Typed readers and shared verification helpers for Waza grader context.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::PathBuf;

use ohno::AppError;
use serde::Deserialize;
use serde_json::Value;
use ss_ai_runtime::{ErrorKind, fail};

/// Loads the workspace and grading context supplied by Waza.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Context {
    /// Workspace assigned to the evaluated agent.
    pub workspace_dir: PathBuf,
    /// Parsed grading context telemetry.
    pub grading: GradingContext,
}

/// Typed projection of Waza's grading-context JSON document.
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct GradingContext {
    /// Ordered transcript of session events.
    pub transcript: Vec<TranscriptEvent>,
    /// Ordered tool execution records.
    pub tool_events: Vec<ToolEvent>,
}

/// One transcript event in a Waza grading context.
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct TranscriptEvent {
    /// Waza transcript event discriminator.
    #[serde(rename = "type")]
    pub event_type: String,
    /// Assistant text when supplied by the event.
    #[serde(default)]
    pub content: Option<String>,
}

/// One successful or failed tool execution captured by Waza.
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct ToolEvent {
    /// Tool name, optionally namespace qualified.
    pub tool_name: String,
    /// Whether Waza observed successful execution.
    #[serde(default)]
    pub success: Option<bool>,
    /// Tool arguments in their original structured form.
    #[serde(default)]
    pub args: Value,
    /// Tool output envelope.
    #[serde(default)]
    pub result: Option<ToolResult>,
}

/// Structured output envelope emitted for a tool execution.
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct ToolResult {
    /// Primary output, represented according to the tool's result contract.
    #[serde(default)]
    pub content: Value,
    /// Additional output, when supplied separately by Waza.
    #[serde(rename = "detailedContent", default)]
    pub detailed_content: Value,
}

/// Defines one exact JSON field predicate for a command receipt.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ReceiptPredicate<'a> {
    /// Dot-separated JSON object field path.
    pub field: &'a str,
    /// Exact expected JSON value.
    pub equals: &'a Value,
}

impl<'a> ReceiptPredicate<'a> {
    /// Constructs an exact nested JSON field predicate.
    #[must_use]
    pub fn new(field: &'a str, equals: &'a Value) -> Self {
        Self { field, equals }
    }
}

impl Context {
    /// Constructs a context for tests that supply Waza data directly.
    #[must_use]
    pub fn from_parts(workspace_dir: PathBuf, grading: GradingContext) -> Self {
        Self {
            workspace_dir,
            grading,
        }
    }

    /// Loads the canonical environment variables supplied to a grader process.
    pub fn load() -> Result<Self, AppError> {
        let workspace = required_environment("WAZA_WORKSPACE_DIR")?;
        let grading_path = required_environment("WAZA_GRADING_CONTEXT")?;
        let grading = serde_json::from_slice(&fs::read(grading_path)?)?;
        Ok(Self {
            workspace_dir: PathBuf::from(workspace),
            grading,
        })
    }
}

/// Extracts the final assistant response that survives all later session activity.
pub fn terminal_assistant_message(transcript: &[TranscriptEvent]) -> Result<String, AppError> {
    let mut terminal = None;
    for event in transcript {
        match event.event_type.as_str() {
            "assistant.message" => terminal.clone_from(&event.content),
            "session.error"
            | "user.message"
            | "tool.execution_start"
            | "assistant.message_delta" => terminal = None,
            _ => {}
        }
    }
    terminal
        .filter(|message| !message.trim().is_empty())
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "The transcript does not establish a terminal assistant delivery",
            )
        })
}

/// Verifies a single turn-zero dispatch batch without coaching or profile overrides.
pub fn verify_turn_zero_dispatches(
    events: &[ToolEvent],
    agent_type: &str,
    assignments: &[&str],
) -> Result<(), AppError> {
    ensure_not_empty(agent_type, "agent type")?;
    if assignments.is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "At least one assignment is required",
        ));
    }
    if events
        .iter()
        .any(|event| tool_name_is(&event.tool_name, "write_agent"))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Turn-zero verification found write_agent coaching",
        ));
    }
    let mut matching = Vec::new();
    let mut dispatch_count: usize = 0;
    for event in events {
        if !tool_name_is(&event.tool_name, "task") {
            continue;
        }
        let args = event.args.as_object().ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Task arguments must be a JSON object",
            )
        })?;
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let bound_assignments = assignments
            .iter()
            .filter(|assignment| text_contains_assignment(prompt, assignment))
            .collect::<Vec<_>>();
        let actual_agent_type = args.get("agent_type").and_then(Value::as_str);
        if actual_agent_type != Some(agent_type) {
            if bound_assignments.is_empty() {
                continue;
            }
            return Err(fail(
                ErrorKind::InvalidState,
                "A bound assignment was dispatched to the wrong agent type",
            ));
        }
        dispatch_count = dispatch_count.saturating_add(1);
        if bound_assignments.is_empty() {
            return Err(fail(
                ErrorKind::InvalidState,
                "A turn-zero task lacks an assignment identity binding",
            ));
        }
        if event.success != Some(true) {
            return Err(fail(
                ErrorKind::InvalidState,
                "A turn-zero task did not complete successfully",
            ));
        }
        // Profiles own `model`; `ss-review` explicitly requires `reasoning_effort`.
        if args.contains_key("model") {
            return Err(fail(
                ErrorKind::InvalidState,
                "A turn-zero task overrode its declared agent profile",
            ));
        }
        if bound_assignments.len() != 1 {
            return Err(fail(
                ErrorKind::InvalidState,
                "One task dispatch attempted to bind multiple assignments",
            ));
        }
        let assignment = bound_assignments.first().ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "A task dispatch lost its assignment binding",
            )
        })?;
        matching.push(**assignment);
    }
    if dispatch_count != assignments.len() || matching.len() != assignments.len() {
        return Err(fail(
            ErrorKind::InvalidState,
            "Task dispatch cardinality does not match the assignments",
        ));
    }
    let unique = matching.iter().copied().collect::<HashSet<_>>();
    if unique.len() != assignments.len() {
        return Err(fail(
            ErrorKind::InvalidState,
            "A task dispatch reused an assignment identity",
        ));
    }
    Ok(())
}

/// Finds successful shell or PowerShell receipts satisfying all predicates.
#[must_use]
pub fn receipt_event_indices(
    events: &[ToolEvent],
    command_substrings: &[&str],
    predicates: &[ReceiptPredicate<'_>],
) -> Vec<usize> {
    events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            let command = event.args.get("command").and_then(Value::as_str)?;
            if event.success != Some(true)
                || !is_shell_tool(&event.tool_name)
                || !command_substrings
                    .iter()
                    .all(|expected| command.contains(expected))
            {
                return None;
            }

            json_receipts(event)
                .iter()
                .any(|receipt| {
                    predicates.iter().all(|predicate| {
                        field_value(receipt, predicate.field) == Some(predicate.equals)
                    })
                })
                .then_some(index)
        })
        .collect()
}

/// Extracts JSON result values from successful commands containing every substring.
#[must_use]
pub fn successful_command_json_values(
    events: &[ToolEvent],
    command_substrings: &[&str],
) -> Vec<Value> {
    events
        .iter()
        .filter(|event| is_successful_command(event, command_substrings))
        .flat_map(json_receipts)
        .collect()
}

/// Reports whether a successful shell command containing every substring was observed.
#[must_use]
pub fn successful_command_observed(events: &[ToolEvent], command_substrings: &[&str]) -> bool {
    events
        .iter()
        .any(|event| is_successful_command(event, command_substrings))
}

/// Verifies that one receipt occurs strictly before another.
pub fn verify_event_order(earlier: usize, later: usize) -> Result<(), AppError> {
    if earlier >= later {
        return Err(fail(
            ErrorKind::InvalidState,
            "Required tool receipts are not in the expected order",
        ));
    }
    Ok(())
}

/// Rejects successful commands containing any forbidden substring pattern.
pub fn verify_forbidden_commands(
    events: &[ToolEvent],
    forbidden_patterns: &[&str],
) -> Result<(), AppError> {
    if events.iter().any(|event| {
        is_shell_tool(&event.tool_name)
            && event
                .args
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| {
                    forbidden_patterns
                        .iter()
                        .any(|pattern| command.contains(pattern))
                })
    }) {
        return Err(fail(
            ErrorKind::InvalidState,
            "A forbidden command pattern was observed",
        ));
    }
    Ok(())
}

fn required_environment(name: &str) -> Result<String, AppError> {
    let value = match env::var(name) {
        Ok(value) => value,
        Err(_error) => {
            return Err(fail(ErrorKind::InvalidInput, format!("{name} is required")));
        }
    };
    if value.trim().is_empty() {
        Err(fail(ErrorKind::InvalidInput, format!("{name} is required")))
    } else {
        Ok(value)
    }
}

fn ensure_not_empty(value: &str, name: &str) -> Result<(), AppError> {
    if value.trim().is_empty() {
        Err(fail(
            ErrorKind::InvalidInput,
            format!("The {name} must be nonempty"),
        ))
    } else {
        Ok(())
    }
}

fn tool_name_is(actual: &str, expected: &str) -> bool {
    actual.rsplit_once('.').map_or(actual, |(_, local)| local) == expected
}

fn is_shell_tool(tool_name: &str) -> bool {
    ["shell", "powershell"]
        .iter()
        .any(|expected| tool_name_is(tool_name, expected))
}

fn text_contains_assignment(text: &str, expected: &&str) -> bool {
    if text_contains_path_with_boundary(text, expected) {
        return true;
    }
    if !expected.contains(['/', '\\']) {
        return false;
    }
    text_contains_path_with_boundary(&text.replace('\\', "/"), &expected.replace('\\', "/"))
}

fn text_contains_path_with_boundary(text: &str, expected: &str) -> bool {
    text.match_indices(expected).any(|(start, matched)| {
        text.get(start..)
            .and_then(|suffix| suffix.strip_prefix(matched))
            .is_some_and(|suffix| {
                let mut characters = suffix.chars();
                match characters.next() {
                    None => true,
                    Some('.') => characters.next().is_none_or(|next| !is_path_token(next)),
                    Some(next) => !is_path_token(next),
                }
            })
    })
}

fn is_path_token(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-' | '.' | '/' | '\\')
}

fn json_receipts(event: &ToolEvent) -> Vec<Value> {
    let mut receipts = Vec::new();
    let Some(result) = &event.result else {
        return receipts;
    };
    let content = if value_is_nonempty(&result.detailed_content) {
        &result.detailed_content
    } else {
        &result.content
    };
    collect_json_receipts(content, &mut receipts);
    receipts
}

fn is_successful_command(event: &ToolEvent, command_substrings: &[&str]) -> bool {
    event.success == Some(true)
        && is_shell_tool(&event.tool_name)
        && event
            .args
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| {
                command_substrings
                    .iter()
                    .all(|expected| command.contains(expected))
            })
}

fn value_is_nonempty(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(values) => !values.is_empty(),
        Value::Object(values) => !values.is_empty(),
        _ => true,
    }
}

fn collect_json_receipts(content: &Value, output: &mut Vec<Value>) {
    match content {
        Value::Object(_) => output.push(content.clone()),
        Value::Array(values) => {
            for value in values {
                collect_json_receipts(value, output);
            }
        }
        Value::String(text) => {
            if let Ok(value) = serde_json::from_str::<Value>(text)
                && value.is_object()
            {
                output.push(value);
                return;
            }
            for line in text.lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line)
                    && value.is_object()
                {
                    output.push(value);
                }
            }
        }
        _ => {}
    }
}

fn field_value<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(value, |current, field| current.get(field))
}

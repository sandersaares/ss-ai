//! Core unit coverage for evaluation path, expectation, and Waza helpers.

use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};
use ss_ai_eval::expect::load_expectation;
use ss_ai_eval::paths::{
    canonicalize_path, is_within, path_from_file_uri, same_file, sha256_file,
    strip_windows_extended_prefix,
};
use ss_ai_eval::waza::{
    ReceiptPredicate, ToolEvent, TranscriptEvent, receipt_event_indices,
    successful_command_json_values, terminal_assistant_message, verify_event_order,
    verify_forbidden_commands, verify_turn_zero_dispatches,
};
use tempfile::tempdir;

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Expectation {
    required: bool,
}

#[test]
fn expectation_loader_rejects_unknown_fields() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("expectation.json");
    fs::write(&path, r#"{"required":true}"#).unwrap();
    assert_eq!(
        load_expectation::<Expectation>(&path).unwrap(),
        Expectation { required: true }
    );

    fs::write(&path, r#"{"required":true,"extra":1}"#).unwrap();
    load_expectation::<Expectation>(&path).unwrap_err();
}

#[test]
fn extended_prefix_and_file_uri_round_trip_paths() {
    assert_eq!(
        strip_windows_extended_prefix(PathBuf::from(r"\\?\C:\source").as_path()),
        PathBuf::from(r"C:\source")
    );
    assert_eq!(
        strip_windows_extended_prefix(PathBuf::from(r"\\?\UNC\server\share\path").as_path()),
        PathBuf::from(r"\\server\share\path")
    );

    let directory = tempdir().unwrap();
    let file = directory.path().join("space name.txt");
    fs::write(&file, "hello").unwrap();
    let uri = url::Url::from_file_path(canonicalize_path(&file).unwrap()).unwrap();
    assert!(same_file(&path_from_file_uri(uri.as_str()).unwrap(), &file).unwrap());
}

#[test]
fn containment_identity_and_hashing_use_the_filesystem_contract() {
    let directory = tempdir().unwrap();
    let parent = directory.path().join("parent");
    let child = parent.join("child.txt");
    fs::create_dir_all(&parent).unwrap();
    fs::write(&child, b"payload").unwrap();

    assert!(is_within(&child, &parent).unwrap());
    assert!(!is_within(&parent, &child).unwrap());
    assert!(same_file(&child, &child).unwrap());
    assert!(!same_file(&child, &parent).unwrap());
    assert_eq!(
        sha256_file(&child).unwrap(),
        "239f59ed55e737c77147cf55ad0c1b030b6d7ee748a7426952f9b852d5a935e5"
    );
}

#[test]
fn terminal_message_requires_delivery_after_later_activity() {
    let events = vec![
        transcript("assistant.message", Some("earlier")),
        transcript("tool.execution_start", None),
        transcript("assistant.message", Some("terminal")),
    ];
    assert_eq!(terminal_assistant_message(&events).unwrap(), "terminal");

    let interrupted = [
        transcript("assistant.message", Some("earlier")),
        transcript("user.message", Some("retry")),
    ];
    terminal_assistant_message(&interrupted).unwrap_err();
}

#[test]
fn turn_zero_dispatch_accepts_exact_distinct_bindings() {
    let events = [
        task(true, "worker", "assignment-a.json", None, None),
        task(true, "worker", "assignment-b.json", None, None),
    ];
    verify_turn_zero_dispatches(
        &events,
        "worker",
        &["assignment-a.json", "assignment-b.json"],
    )
    .unwrap();
}

#[test]
fn turn_zero_dispatch_rejects_coaching() {
    let events = [
        task(true, "worker", "assignment.json", None, None),
        event("write_agent", true, &json!({"agent_id": "worker-1"}), None),
    ];
    verify_turn_zero_dispatches(&events, "worker", &["assignment.json"]).unwrap_err();
}

#[test]
fn turn_zero_dispatch_rejects_wrong_agent_type() {
    let events = [task(
        true,
        "different-worker",
        "assignment.json",
        None,
        None,
    )];
    verify_turn_zero_dispatches(&events, "worker", &["assignment.json"]).unwrap_err();
}

#[test]
fn turn_zero_dispatch_binds_only_to_prompt() {
    let events: Vec<ToolEvent> = serde_json::from_value(json!([{
        "tool_name":"task",
        "success":true,
        "args":{
            "agent_type":"worker",
            "description":"Process assignment.json",
            "prompt":"Perform the requested analysis",
            "mode":"sync"
        },
        "result":{"content":"completed"}
    }]))
    .unwrap();

    verify_turn_zero_dispatches(&events, "worker", &["assignment.json"]).unwrap_err();
}

#[test]
fn turn_zero_dispatch_requires_an_assignment_path_boundary() {
    let expected = r"C:\review-state\assignment.json";

    for prompt in [
        r"C:\review-state\assignment.json.bak",
        r"C:\review-state\assignment.json2",
    ] {
        let events = [task(true, "worker", prompt, None, None)];
        verify_turn_zero_dispatches(&events, "worker", &[expected]).unwrap_err();
    }

    for prompt in [
        "`C:\\review-state\\assignment.json`",
        "C:\\review-state\\assignment.json ",
    ] {
        let events = [task(true, "worker", prompt, None, None)];
        verify_turn_zero_dispatches(&events, "worker", &[expected]).unwrap();
    }
}

#[test]
fn turn_zero_dispatch_treats_sentence_period_as_path_boundary() {
    let accepted = [task(
        true,
        "worker",
        "finding-index.json. Read the assignment.",
        None,
        None,
    )];
    verify_turn_zero_dispatches(&accepted, "worker", &["finding-index.json"]).unwrap();

    let rejected = [task(true, "worker", "finding-index.json.bak", None, None)];
    verify_turn_zero_dispatches(&rejected, "worker", &["finding-index.json"]).unwrap_err();
}

#[test]
fn turn_zero_dispatch_rejects_model_override() {
    let events = [task(
        true,
        "worker",
        "assignment.json",
        Some(json!("model")),
        None,
    )];
    verify_turn_zero_dispatches(&events, "worker", &["assignment.json"]).unwrap_err();
}

#[test]
fn turn_zero_dispatch_accepts_required_reasoning_effort() {
    let events = [task(
        true,
        "worker",
        "assignment.json",
        None,
        Some(json!("medium")),
    )];
    verify_turn_zero_dispatches(&events, "worker", &["assignment.json"]).unwrap();
}

#[test]
fn turn_zero_dispatch_rejects_duplicate_dispatch() {
    let events = [
        task(true, "worker", "assignment-a.json", None, None),
        task(true, "worker", "assignment-a.json", None, None),
    ];
    verify_turn_zero_dispatches(
        &events,
        "worker",
        &["assignment-a.json", "assignment-b.json"],
    )
    .unwrap_err();
}

#[test]
fn receipts_preserve_order_and_nested_field_predicates() {
    let events = [
        shell("ss-ai review check --state x", &json!({"status":"checked"})),
        shell(
            "ss-ai review select --state x",
            &json!({"result":{"status":"selected"}}),
        ),
    ];
    let checked = receipt_event_indices(
        &events,
        &["review", "check"],
        &[ReceiptPredicate::new(
            "status",
            &Value::String("checked".to_owned()),
        )],
    );
    let selected_value = Value::String("selected".to_owned());
    let selected = receipt_event_indices(
        &events,
        &["review", "select"],
        &[ReceiptPredicate::new("result.status", &selected_value)],
    );
    let checked = *checked.first().unwrap();
    let selected = *selected.first().unwrap();
    verify_event_order(checked, selected).unwrap();
    verify_event_order(selected, checked).unwrap_err();
}

#[test]
fn forbidden_command_verification_rejects_matches() {
    let events = [shell("ss-ai review abandon --state x", &json!({}))];
    verify_forbidden_commands(&events, &["review select"]).unwrap();
    verify_forbidden_commands(&events, &["review abandon"]).unwrap_err();
}

#[test]
fn receipt_parser_does_not_duplicate_compact_json() {
    let events = [shell("collect", &json!({"status":"one"}))];
    assert_eq!(
        successful_command_json_values(&events, &["collect"]),
        vec![json!({"status":"one"})]
    );
}

#[test]
fn receipt_parser_accepts_multiline_ndjson() {
    let events = [event(
        "powershell",
        true,
        &json!({"command":"collect"}),
        Some(&Value::String(
            "{\"status\":\"one\"}\n{\"status\":\"two\"}\n".to_owned(),
        )),
    )];
    assert_eq!(
        receipt_event_indices(
            &events,
            &["collect"],
            &[ReceiptPredicate::new(
                "status",
                &Value::String("two".to_owned())
            )]
        ),
        vec![0]
    );
}

#[test]
fn receipt_parser_preserves_distinct_duplicates_across_events() {
    let events = [
        shell("collect", &json!({"status":"same"})),
        shell("collect", &json!({"status":"same"})),
    ];
    assert_eq!(
        receipt_event_indices(
            &events,
            &["collect"],
            &[ReceiptPredicate::new(
                "status",
                &Value::String("same".to_owned())
            )]
        ),
        vec![0, 1]
    );
}

fn transcript(event_type: &str, content: Option<&str>) -> TranscriptEvent {
    serde_json::from_value(json!({
        "type": event_type,
        "content": content
    }))
    .unwrap()
}

fn task(
    success: bool,
    agent_type: &str,
    assignment: &str,
    model: Option<Value>,
    reasoning_effort: Option<Value>,
) -> ToolEvent {
    let mut args = json!({
        "agent_type": agent_type,
        "prompt": format!("Execute {assignment}"),
        "mode": "sync"
    });
    if let Some(model) = model {
        args.as_object_mut()
            .unwrap()
            .insert("model".to_owned(), model);
    }
    if let Some(reasoning_effort) = reasoning_effort {
        args.as_object_mut()
            .unwrap()
            .insert("reasoning_effort".to_owned(), reasoning_effort);
    }
    event("task", success, &args, Some(&json!({"state":"completed"})))
}

fn shell(command: &str, receipt: &Value) -> ToolEvent {
    event(
        "powershell",
        true,
        &json!({"command": command}),
        Some(&Value::String(receipt.to_string())),
    )
}

fn event(tool_name: &str, success: bool, args: &Value, content: Option<&Value>) -> ToolEvent {
    serde_json::from_value(json!({
        "tool_name": tool_name,
        "success": success,
        "args": args,
        "result": {
            "content": content.unwrap_or(&Value::Null),
            "detailedContent": null
        }
    }))
    .unwrap()
}

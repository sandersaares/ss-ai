//! Prepares closed-target proactor lifecycle fixtures.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde_json::Value;
use ss_ai_runtime::{LockMode, ResourceLock, SystemClock};

use super::{checkout_root, copy_directory, file_name_text, output_root, write_json};

/// Prepares active and immutable baseline copies for both closed-target flows.
pub fn prepare(output: Option<&Path>) -> Result<(), AppError> {
    let checkout = checkout_root();
    let fixture = checkout.join("evals/ss-review-proactor/fixtures/closed-target");
    let default = checkout.join("evals/ss-review-proactor/fixtures/.eval-cache/closed-target");
    let output = output_root(output, &default)?;
    let baseline_root = output
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            "{}-baseline",
            file_name_text(&output, "closed-target")
        ));
    let clock = SystemClock::default();
    let _lock = ResourceLock::open(&output, LockMode::Exclusive, &clock)?;
    super::review_deep::remove_if_exists(&output)?;
    super::review_deep::remove_if_exists(&baseline_root)?;
    fs::create_dir_all(&output)?;
    fs::create_dir_all(&baseline_root)?;

    for (flow, destination_name) in [
        ("phase8-choice-required", "cycle-a"),
        ("release-and-continue", "cycle-b"),
    ] {
        let prepared = output.join(destination_name);
        copy_directory(&fixture.join(flow), &prepared)?;
        let state = prepared.join("proactor-state");
        fs::write(
            prepared.join("proactor-state-path.txt"),
            state.to_string_lossy().as_bytes(),
        )?;
        let journal_path = state
            .join("confirmed-cycle.json")
            .to_string_lossy()
            .into_owned();
        for name in [
            "confirmed-cycle.json",
            "check-result.json",
            "cycle-checkpoint.json",
        ] {
            let path = state.join(name);
            let mut record: Value = serde_json::from_slice(&fs::read(&path)?)?;
            if let Some(identity) = record.get_mut("identity") {
                set_field(identity, "id", "12345")?;
                set_field(identity, "displayName", "eval-reviewer")?;
                set_field(identity, "uniqueName", "eval-reviewer")?;
                set_field(identity, "descriptor", "MDQ6VXNlcjEyMzQ1")?;
            }
            if record.get("statePath").is_some() {
                set_field(&mut record, "statePath", &journal_path)?;
            }
            if let Some(token) = record
                .pointer("/claim/token")
                .and_then(Value::as_str)
                .map(str::to_owned)
                && let Some(body) = record.pointer_mut("/claim/body")
            {
                *body = Value::String(format!(
                    "ss-review-proactor is reserving this pull request for review with ss-review.\n\n<!-- ss-review-proactor:v3 session=eval-proactor-session claim={token} state=active revision=source-41 review=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa -->"
                ));
            }
            write_json(&path, &record)?;
        }
        let handoff_path = state.join("handoff.json");
        if handoff_path.is_file() {
            let mut handoff: Value = serde_json::from_slice(&fs::read(&handoff_path)?)?;
            set_field(&mut handoff, "journalPath", &journal_path)?;
            set_field(
                &mut handoff,
                "checkoutPath",
                &state.join("checkout").to_string_lossy(),
            )?;
            set_field(
                &mut handoff,
                "reviewStatePath",
                &state.join("review-state").to_string_lossy(),
            )?;
            set_field(
                &mut handoff,
                "claimMessagePath",
                &state.join("claim-message.md").to_string_lossy(),
            )?;
            write_json(&handoff_path, &handoff)?;
        }
        copy_directory(&prepared, &baseline_root.join(destination_name))?;
    }
    println!("Prepared closed-target fixtures at {}.", output.display());
    Ok(())
}

fn set_field(value: &mut Value, name: &str, content: &str) -> Result<(), AppError> {
    value
        .as_object_mut()
        .ok_or_else(|| {
            ss_ai_runtime::fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepared JSON state is not an object",
            )
        })?
        .insert(name.to_owned(), Value::String(content.to_owned()));
    Ok(())
}

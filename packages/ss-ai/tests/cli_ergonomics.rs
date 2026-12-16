//! Verifies the command discovery surface and role-specific flag contracts.

use std::fs;
use std::process::{Command, Output};

/// Runs the built CLI without provider setup.
fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(arguments)
        .output()
        .unwrap()
}

/// Returns successful help output as UTF-8 text.
fn help(arguments: &[&str]) -> String {
    let output = run(arguments);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_documents_local_and_composed_commands() {
    let root = help(&["--help"]);
    for command in [
        "ss-ai test-audit --help",
        "ss-ai read-spill --help",
        "ss-ai workflow --help",
    ] {
        assert!(root.contains(command), "{root}");
    }
    let review = help(&["review", "--help"]);
    for command in [
        "publish-overview",
        "publish-final-review",
        "publish-tracker-items",
    ] {
        assert!(review.contains(command), "{review}");
    }
}

/// Preserves discovery, bounded source reading, and state-backed publication in the CLI help.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_documents_autoreapprove_lifecycle() {
    let autoreapprove = help(&["autoreapprove", "--help"]);
    for command in [
        "discover",
        "results",
        "inspect",
        "refresh",
        "prepare",
        "start-worker",
        "assessment",
        "read-next",
        "read",
        "read-batch",
        "source-context",
        "units",
        "checkpoint",
        "conclude",
        "synthesize",
        "complete-partial",
        "publish",
        "notify",
    ] {
        assert!(
            autoreapprove
                .lines()
                .any(|line| line.split_whitespace().next() == Some(command)),
            "{autoreapprove}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_documents_autoreapprove_source_context_flags() {
    let help = help(&["autoreapprove", "source-context", "--help"]);
    for flag in [
        "--state-path",
        "--pull-request-id",
        "--change-id",
        "--side",
        "--start-line",
        "--line-count",
        "--limit",
    ] {
        assert!(help.contains(flag), "{help}");
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_documents_autoreapprove_discover_tenant_flag() {
    let help = help(&["autoreapprove", "discover", "--help"]);
    assert!(help.contains("--tenant"), "{help}");
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_documents_autoreapprove_publish_attribution_flag() {
    let help = help(&["autoreapprove", "publish", "--help"]);
    assert!(help.contains("--attribution"), "{help}");
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_documents_conditional_cli_constraints() {
    let read = help(&["context", "read", "--help"]);
    assert!(read.contains("--text"), "{read}");
    assert!(!read.contains("--text-path"), "{read}");

    let prepare = help(&["context", "prepare", "--help"]);
    assert!(prepare.contains("--input-diagnostics-path"), "{prepare}");
    assert!(prepare.contains("exactly one --field"), "{prepare}");
    assert!(prepare.contains("--text"), "{prepare}");
    assert!(prepare.contains("--text-path"), "{prepare}");

    let decisions = help(&["workflow", "audit-add-decisions", "--help"]);
    assert!(
        decisions.contains("exactly one individual decision"),
        "{decisions}"
    );
    assert!(
        decisions.contains("--audit-feedback-path")
            && decisions.contains("--policy-classification"),
        "{decisions}"
    );
    assert!(
        decisions.contains("--shard-manifest-path requires --shard-id")
            && decisions.contains("and --plan-path"),
        "{decisions}"
    );

    let plan = help(&["workflow", "plan-write", "--help"]);
    assert!(
        plan.contains("--shard-manifest-path") && plan.contains("--allow-partial-subset"),
        "{plan}"
    );

    let markdown = help(&["workflow", "prepare-markdown", "--help"]);
    assert!(
        markdown.contains("--context-path is valid only with --destination tracker"),
        "{markdown}"
    );
    assert!(
        markdown.contains("complete policy-only coverage")
            && markdown.contains("--policy-decisions-path"),
        "{markdown}"
    );

    for (arguments, expected) in [
        (
            vec!["review", "publish-final-review", "--help"],
            "--cache-diagnostics-path",
        ),
        (
            vec!["review", "publish-tracker-items", "--help"],
            "--cache-diagnostics-path",
        ),
        (
            vec!["workflow", "worker-assignment", "--help"],
            "--skill-root",
        ),
    ] {
        let output = help(&arguments);
        assert!(output.contains(expected), "{output}");
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn publication_help_preserves_review_namespace() {
    for command in [
        "publish-final-review",
        "publish-overview",
        "publish-tracker-items",
    ] {
        let help = help(&["review", command, "--help"]);
        assert!(
            help.lines()
                .any(|line| line.starts_with("Usage: ss-ai review ") && line.contains(command)),
            "{help}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn legacy_role_ambiguous_flags_are_rejected() {
    for (arguments, old) in [
        (
            vec!["context", "prepare", "--diagnostics-path", "old"],
            "--diagnostics-path",
        ),
        (
            vec![
                "review",
                "publish-final-review",
                "--diagnostics-path",
                "old",
            ],
            "--diagnostics-path",
        ),
        (
            vec![
                "review",
                "publish-tracker-items",
                "--diagnostics-path",
                "old",
            ],
            "--diagnostics-path",
        ),
        (
            vec!["workflow", "prepare-markdown", "--decisions-path", "old"],
            "--decisions-path",
        ),
    ] {
        let output = run(&arguments);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(old),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn worker_skill_root_rejects_a_file_before_assignment_setup() {
    let directory = tempfile::tempdir().unwrap();
    let skill_file = directory.path().join("ss-ai.exe");
    fs::write(&skill_file, "not a directory").unwrap();
    let output = run(&[
        "workflow",
        "worker-assignment",
        "--phase",
        "ReFeReNcEs",
        "--session-state",
        directory.path().to_str().unwrap(),
        "--scope-path",
        directory.path().to_str().unwrap(),
        "--output-directory",
        directory.path().join("assignment").to_str().unwrap(),
        "--skill-root",
        skill_file.to_str().unwrap(),
    ]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("--skill-root must be an existing directory"),
        "{error}"
    );
    assert!(!error.contains("error-recovery.md"), "{error}");
}

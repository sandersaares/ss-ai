//! Tracker command parsing must not contact a provider.

use std::ffi::OsString;
use std::io;

use ss_ai::{Http, HttpResponse, Process, ProcessOutput, SystemClock, run};

/// Any external operation is unexpected while the command rejects syntax.
struct Offline;
impl Process for Offline {
    fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        panic!("unexpected process")
    }
}
impl Http for Offline {
    fn send(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai::HttpError> {
        panic!("unexpected HTTP request")
    }
}

#[test]
fn tracker_help_exposes_named_compatibility_inputs() {
    let args: Vec<OsString> = ["ss-ai", "review", "publish-tracker-items", "--help"]
        .into_iter()
        .map(Into::into)
        .collect();
    let help = run(&args, &Offline, &Offline, &SystemClock::default()).unwrap();
    for flag in [
        "--url",
        "--platform",
        "--organization",
        "--project",
        "--repository",
        "--approved-findings-path",
        "--context-path",
        "--cache-diagnostics-path",
        "--output-directory",
        "--work-item-type",
        "--area-path",
        "--description-field",
        "--parent-work-item-id",
        "--accept-stored-rewrite",
        "--accept-work-item-id",
        "--accept-expected-body-hash",
        "--accept-stored-body-hash",
        "--tenant",
        "--now-utc",
    ] {
        assert!(help.contains(flag), "missing {flag}: {help}");
    }
}

#[test]
fn malformed_command_is_rejected_without_provider_access() {
    let args: Vec<OsString> = [
        "ss-ai",
        "review",
        "publish-tracker-items",
        "--parent-work-item-id",
        "not-an-integer",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    run(&args, &Offline, &Offline, &SystemClock::default()).unwrap_err();
}

#[test]
fn provider_specific_tracker_coordinates_are_validated_before_file_reads() {
    for extra in [
        &["--work-item-type", "Bug"][..],
        &["--area-path", "Project\\Core"][..],
        &["--description-field", "System.Description"][..],
        &["--parent-work-item-id", "12"][..],
    ] {
        let mut args: Vec<OsString> = [
            "ss-ai",
            "review",
            "publish-tracker-items",
            "--url",
            "https://github.com/acme/tracker",
            "--approved-findings-path",
            "approved.json",
            "--cache-diagnostics-path",
            "diagnostics.json",
            "--output-directory",
            "output",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.extend(extra.iter().map(OsString::from));
        let error = run(&args, &Offline, &Offline, &SystemClock::default()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalidInput: Azure DevOps metadata cannot be used with a GitHub tracker"
        );
    }
    for (extra, expected) in [
        (
            &["--area-path", "Project"][..],
            "invalidInput: An Azure DevOps tracker requires a work item type",
        ),
        (
            &["--work-item-type", "Bug"][..],
            "invalidInput: An Azure DevOps tracker requires an area path",
        ),
        (
            &["--work-item-type", "Bug", "--area-path", "Other"][..],
            "invalidInput: Area path must be rooted at the tracker project",
        ),
    ] {
        let mut args: Vec<OsString> = [
            "ss-ai",
            "review",
            "publish-tracker-items",
            "--url",
            "https://dev.azure.com/org/Project",
            "--approved-findings-path",
            "approved.json",
            "--cache-diagnostics-path",
            "diagnostics.json",
            "--output-directory",
            "output",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.extend(extra.iter().map(OsString::from));
        let error = run(&args, &Offline, &Offline, &SystemClock::default()).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

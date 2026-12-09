//! Files tracker issues independently of the reviewed pull request.

use ohno::AppError;
use serde_json::{Value, json};
use url::Url;

use crate::TrackerPublicationItem;
use crate::error::fail;
use crate::target::Platform;
use crate::tracker_target::TrackerTarget;
use crate::transport::Transport;

const REPOSITORY: &str = "query($owner:String!,$repo:String!){
 repository(owner:$owner,name:$repo){id nameWithOwner hasIssuesEnabled isArchived viewerPermission}}";
const CREATE: &str = "mutation($repositoryId:ID!,$title:String!,$body:String!){
 createIssue(input:{repositoryId:$repositoryId,title:$title,body:$body}){
 issue{id number url title body}}}";
const READ: &str = "query($issueId:ID!){
 node(id:$issueId){... on Issue{id number url title body}}}";

/// Validates the independently selected destination before any issue is created.
pub(crate) fn state(transport: &Transport<'_>, target: &TrackerTarget) -> Result<Value, AppError> {
    check_transport(transport)?;
    target.validate()?;
    if target.platform != Platform::GitHub {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "A GitHub tracker repository is required",
        ));
    }
    let repository_name = target.repository.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "A GitHub tracker repository is required",
        )
    })?;

    let response = transport.graphql(
        REPOSITORY,
        &json!({"owner":target.organization,"repo":repository_name}),
    )?;
    let repository = node(
        &response,
        "/data/repository",
        ss_ai_runtime::ErrorKind::Service,
    )?;
    let id = required(repository, "id", ss_ai_runtime::ErrorKind::Service)?;
    let name = required(
        repository,
        "nameWithOwner",
        ss_ai_runtime::ErrorKind::Service,
    )?;
    let expected = format!("{}/{}", target.organization, repository_name);
    if !name.eq_ignore_ascii_case(&expected) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub returned a different tracker repository",
        ));
    }
    let archived = boolean(repository, "isArchived")?;
    let enabled = boolean(repository, "hasIssuesEnabled")?;
    let permission = required(
        repository,
        "viewerPermission",
        ss_ai_runtime::ErrorKind::Service,
    )?;
    if !matches!(
        permission,
        "READ" | "TRIAGE" | "WRITE" | "MAINTAIN" | "ADMIN" | "NONE"
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub returned an unknown repository permission",
        ));
    }
    if archived || !enabled || permission == "NONE" {
        return Err(fail(
            ss_ai_runtime::ErrorKind::PermissionDenied,
            "The GitHub repository does not permit issue creation",
        ));
    }

    Ok(json!({"platform":"gitHub","repositoryId":id,"trackerName":name}))
}

/// Creates one issue without replaying an uncertain mutation.
pub(crate) fn create(
    transport: &Transport<'_>,
    state: &Value,
    item: &TrackerPublicationItem,
) -> Result<Value, AppError> {
    check_transport(transport)?;
    if required(state, "platform", ss_ai_runtime::ErrorKind::InvalidInput)? != "gitHub" {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expected GitHub tracker state",
        ));
    }
    let repository_id = required(
        state,
        "repositoryId",
        ss_ai_runtime::ErrorKind::InvalidInput,
    )?;
    required(state, "trackerName", ss_ai_runtime::ErrorKind::InvalidInput)?;
    let title = item.title.as_str();
    if title.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Issue title must not be empty",
        ));
    }
    let body = item.body.as_str();
    let response = transport.graphql_mutation(
        CREATE,
        &json!({"repositoryId":repository_id,"title":title,"body":body}),
    )?;
    // Missing or malformed receipt fields cannot establish that no write occurred.
    identity(
        node(
            &response,
            "/data/createIssue/issue",
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
        )?,
        ss_ai_runtime::ErrorKind::AmbiguousWrite,
    )
}

/// Reads the created issue by its opaque identifier for exact body verification.
pub(crate) fn read(transport: &Transport<'_>, receipt: &Value) -> Result<Value, AppError> {
    check_transport(transport)?;
    let id = required(
        receipt,
        "itemNodeId",
        ss_ai_runtime::ErrorKind::InvalidInput,
    )?;
    let response = transport.graphql(READ, &json!({"issueId":id}))?;
    let result = record(
        node(&response, "/data/node", ss_ai_runtime::ErrorKind::Service)?,
        ss_ai_runtime::ErrorKind::Service,
    )?;
    if required(&result, "itemNodeId", ss_ai_runtime::ErrorKind::Service)? != id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub returned a different issue",
        ));
    }
    Ok(result)
}

/// Prevents a caller from accidentally routing GitHub queries through ADO.
fn check_transport(transport: &Transport<'_>) -> Result<(), AppError> {
    if transport.platform != Platform::GitHub {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "A GitHub transport is required",
        ));
    }
    Ok(())
}

/// Requires the requested GraphQL object instead of accepting null or partial data.
fn node<'a>(
    value: &'a Value,
    path: &str,
    kind: ss_ai_runtime::ErrorKind,
) -> Result<&'a Value, AppError> {
    value
        .pointer(path)
        .filter(|value| value.is_object())
        .ok_or_else(|| fail(kind, format!("Missing GitHub object {path}")))
}

/// Keeps empty content distinct from a missing or incorrectly typed field.
fn string<'a>(
    value: &'a Value,
    name: &str,
    kind: ss_ai_runtime::ErrorKind,
) -> Result<&'a str, AppError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| fail(kind, format!("Missing or invalid {name}")))
}

/// Requires a nonempty identity or metadata string.
fn required<'a>(
    value: &'a Value,
    name: &str,
    kind: ss_ai_runtime::ErrorKind,
) -> Result<&'a str, AppError> {
    let value = string(value, name, kind)?;
    if value.trim().is_empty() {
        return Err(fail(kind, format!("Missing or invalid {name}")));
    }
    Ok(value)
}

/// Refuses missing capability evidence instead of assuming it is enabled.
fn boolean(value: &Value, name: &str) -> Result<bool, AppError> {
    value.get(name).and_then(Value::as_bool).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Service,
            format!("Missing or invalid {name}"),
        )
    })
}

/// Extracts creation coordinates before content readback can fail.
fn identity(issue: &Value, kind: ss_ai_runtime::ErrorKind) -> Result<Value, AppError> {
    let id = required(issue, "id", kind)?;
    let number = issue
        .get("number")
        .and_then(Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or_else(|| fail(kind, "Missing or invalid issue number"))?;
    let url = required(issue, "url", kind)?;
    let parsed = Url::parse(url)
        .map_err(|error| crate::error::caused_by(kind, "Invalid issue URL".to_owned(), error))?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(fail(kind, "Invalid issue URL"));
    }
    Ok(json!({"itemId":number.to_string(),"itemNodeId":id,"url":url}))
}

/// Adds readback content to validated issue coordinates without changing prose.
fn record(issue: &Value, kind: ss_ai_runtime::ErrorKind) -> Result<Value, AppError> {
    let mut record = identity(issue, kind)?;
    let fields = record
        .as_object_mut()
        .ok_or_else(|| fail(kind, "Invalid issue identity record"))?;
    fields.insert("title".into(), json!(string(issue, "title", kind)?));
    fields.insert("body".into(), json!(string(issue, "body", kind)?));
    fields.insert("descriptionFormat".into(), json!("Markdown"));
    Ok(record)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[expect(
    clippy::indexing_slicing,
    reason = "The tests index bounded fixtures with known fields and lengths"
)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::io;
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::{Value, json};

    use super::{CREATE, READ, REPOSITORY, create, read, state};
    use crate::error::fail;
    use crate::target::Target;
    use crate::tracker_target::{TrackerTarget, TrackerTargetInput};
    use crate::transport::Transport;
    use crate::{
        Clock, Http, HttpResponse, Process, ProcessOutput, TrackerPublicationItem, classification,
    };

    /// Captures every request and returns only the scripted provider evidence.
    struct Script {
        replies: RefCell<VecDeque<ProcessOutput>>,
        requests: RefCell<Vec<Value>>,
    }

    impl Script {
        fn new(replies: Vec<ProcessOutput>) -> Self {
            Self {
                replies: RefCell::new(replies.into()),
                requests: RefCell::new(Vec::new()),
            }
        }
    }

    impl Process for Script {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            assert_eq!(program, "gh");
            assert_eq!(arguments.get(1).map(String::as_str), Some("graphql"));
            self.requests
                .borrow_mut()
                .push(serde_json::from_slice(input).unwrap());
            Ok(self
                .replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected request"))
        }
    }

    /// The GitHub adapter has no Azure HTTP effects or wall-clock waits.
    struct NoEffects;

    impl Http for NoEffects {
        fn send(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&[u8]>,
        ) -> Result<HttpResponse, AppError> {
            Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unexpected HTTP request",
            ))
        }
    }

    impl Clock for NoEffects {
        fn now(&self) -> Timestamp {
            Timestamp::UNIX_EPOCH
        }

        fn wait(&self, _: Duration) -> Result<(), AppError> {
            Err(fail(ss_ai_runtime::ErrorKind::Service, "Unexpected wait"))
        }
    }

    fn response(value: &Value) -> ProcessOutput {
        ProcessOutput::new(true, format!("HTTP/2 200\n\n{value}").into_bytes(), vec![])
    }

    fn target() -> TrackerTarget {
        TrackerTarget::resolve(TrackerTargetInput {
            url: Some("https://github.com/acme/tracker"),
            ..Default::default()
        })
        .unwrap()
    }

    fn transport_target() -> Target {
        Target::repository("https://github.com/acme/tracker").unwrap()
    }

    fn repository() -> Value {
        json!({"id":"repo-id","nameWithOwner":"Acme/Tracker",
            "hasIssuesEnabled":true,"isArchived":false,"viewerPermission":"READ"})
    }

    fn issue() -> Value {
        json!({"id":"issue-id","number":42,"url":"https://github.com/acme/tracker/issues/42",
            "title":"é 🌍","body":"first\r\n第二\0end\n"})
    }

    #[test]
    fn creates_and_reads_exact_utf8_against_the_tracker_repository() {
        let script = Script::new(vec![
            response(&json!({"data":{"repository":repository()}})),
            response(&json!({"data":{"createIssue":{"issue":issue()}}})),
            response(&json!({"data":{"node":issue()}})),
        ]);
        let target = target();
        let transport = Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
        let state = state(&transport, &target).unwrap();
        assert_eq!(
            state,
            json!({"platform":"gitHub","repositoryId":"repo-id","trackerName":"Acme/Tracker"})
        );
        let item = TrackerPublicationItem::new("finding", "é 🌍", "first\r\n第二\0end\n");
        let receipt = create(&transport, &state, &item).unwrap();
        assert_eq!(
            receipt,
            json!({"itemId":"42","itemNodeId":"issue-id",
            "url":"https://github.com/acme/tracker/issues/42"})
        );
        let stored = read(&transport, &receipt).unwrap();
        assert_eq!(stored["title"].as_str(), Some(item.title.as_str()));
        assert_eq!(stored["body"].as_str(), Some(item.body.as_str()));
        let requests = script.requests.borrow();
        assert_eq!(
            requests[0],
            json!({"query":REPOSITORY,"variables":{"owner":"acme","repo":"tracker"}})
        );
        assert_eq!(
            requests[1],
            json!({"query":CREATE,"variables":{
            "repositoryId":"repo-id","title":item.title,"body":item.body}})
        );
        assert_eq!(
            requests[2],
            json!({"query":READ,"variables":{"issueId":"issue-id"}})
        );
    }

    #[test]
    fn preflight_rejects_mismatched_or_incomplete_capabilities() {
        for (field, value) in [
            ("nameWithOwner", json!("other/tracker")),
            ("id", json!("")),
            ("isArchived", json!(true)),
            ("hasIssuesEnabled", json!(false)),
            ("hasIssuesEnabled", json!("true")),
            ("viewerPermission", json!("NONE")),
            ("viewerPermission", Value::Null),
            ("viewerPermission", json!("UNKNOWN")),
        ] {
            let mut repository = repository();
            repository[field] = value;
            let script = Script::new(vec![response(&json!({"data":{"repository":repository}}))]);
            let target = target();
            let transport =
                Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
            state(&transport, &target).expect_err(field);
            assert_eq!(script.requests.borrow().len(), 1);
        }
    }

    #[test]
    fn incomplete_creation_receipts_and_lost_replies_are_ambiguous_without_replay() {
        for (field, value) in [
            ("id", Value::Null),
            ("number", json!("42")),
            ("number", json!(0)),
            ("url", json!("not a URL")),
        ] {
            let mut issue = issue();
            issue[field] = value;
            let script = Script::new(vec![response(
                &json!({"data":{"createIssue":{"issue":issue}}}),
            )]);
            let transport =
                Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
            let error = create(
                &transport,
                &json!({"platform":"gitHub","repositoryId":"r","trackerName":"a/b"}),
                &TrackerPublicationItem::new("finding", "title", "body"),
            )
            .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "{field}"
            );
            assert_eq!(script.requests.borrow().len(), 1);
        }
        let script = Script::new(vec![ProcessOutput::new(
            false,
            vec![],
            b"connection lost".to_vec(),
        )]);
        let transport = Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
        let error = create(
            &transport,
            &json!({"platform":"gitHub","repositoryId":"r","trackerName":"a/b"}),
            &TrackerPublicationItem::new("finding", "title", "body"),
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(script.requests.borrow().len(), 1);

        let script = Script::new(vec![response(&json!({
            "data":{"createIssue":{"issue":issue()}},
            "errors":[{"message":"partial response"}]
        }))]);
        let transport = Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
        let error = create(
            &transport,
            &json!({"platform":"gitHub","repositoryId":"r","trackerName":"a/b"}),
            &TrackerPublicationItem::new("finding", "title", "body"),
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(script.requests.borrow().len(), 1);
    }

    #[test]
    fn creation_identity_survives_missing_or_malformed_content() {
        for field in ["title", "body"] {
            for value in [Value::Null, json!(123)] {
                let mut issue = issue();
                issue[field] = value;
                let script = Script::new(vec![
                    response(&json!({"data":{"createIssue":{"issue":issue}}})),
                    response(&json!({"data":{"node":issue}})),
                ]);
                let transport =
                    Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
                let receipt = create(
                    &transport,
                    &json!({"platform":"gitHub","repositoryId":"r","trackerName":"a/b"}),
                    &TrackerPublicationItem::new("finding", "title", "body"),
                )
                .unwrap();
                assert_eq!(receipt["itemId"], "42");
                assert_eq!(receipt["itemNodeId"], "issue-id");
                let error = read(&transport, &receipt).unwrap_err();
                assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
                assert_eq!(script.requests.borrow().len(), 2);
            }
        }
    }

    #[test]
    fn read_rejects_wrong_issue_and_malformed_evidence() {
        let mut malformed = issue();
        malformed["body"] = Value::Null;
        for (requested, returned) in [
            ("different", json!({"data":{"node":issue()}})),
            ("issue-id", json!({"data":{"node":null}})),
            ("issue-id", json!({"data":{"node":malformed}})),
        ] {
            let script = Script::new(vec![response(&returned)]);
            let transport =
                Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
            let error = read(&transport, &json!({"itemNodeId":requested})).unwrap_err();
            assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        }
    }

    #[test]
    fn read_exposes_stored_changes_for_the_caller_to_verify() {
        let mut stored = issue();
        stored["body"] = json!("changed\n");
        let script = Script::new(vec![response(&json!({"data":{"node":stored}}))]);
        let transport = Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
        let result = read(&transport, &json!({"itemNodeId":"issue-id"})).unwrap();
        assert_eq!(result["body"], "changed\n");
    }

    #[test]
    fn invalid_inputs_never_issue_requests() {
        let script = Script::new(vec![]);
        let target = target();
        let transport = Transport::new(&transport_target(), None, &script, &NoEffects, &NoEffects);
        create(
            &transport,
            &json!({"platform":"gitHub","repositoryId":"r","trackerName":"a/b"}),
            &TrackerPublicationItem::new("finding", "", "body"),
        )
        .unwrap_err();
        read(&transport, &json!({"itemNodeId":null})).unwrap_err();
        let mut other = target.clone();
        other.organization = "other/org".into();
        state(&transport, &other).unwrap_err();
        other = target;
        other.repository = None;
        state(&transport, &other).unwrap_err();
        assert!(script.requests.borrow().is_empty());
    }
}

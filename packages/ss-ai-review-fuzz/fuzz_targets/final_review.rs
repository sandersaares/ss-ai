//! Exercises final publication and replay with offline, stateful provider effects.
#![no_main]
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "The generated plans and provider request budget are bounded"
)]

use std::cell::{Cell, RefCell};
use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use jiff::Timestamp;
use libfuzzer_sys::fuzz_target;
use ohno::AppError;
use serde_json::{Value, from_slice, from_str, json, to_vec};
use ss_ai_review::{
    Clock, FinalReviewInput, Http, HttpResponse, MAX_GITHUB_COMMENTS_PER_REVIEW, Process,
    ProcessOutput, PublicationPlanItem, ResolvedAnchor, publish_final_review,
};
use ss_ai_runtime::FileTransaction;

/// Shares immutable capture data while each case owns its provider state.
static FIXTURES: LazyLock<(Value, Value)> = LazyLock::new(|| {
    (
        from_str(include_str!(
            "../../../tests/fixtures/ss-review-native-capture/github.json"
        ))
        .unwrap(),
        from_str(include_str!(
            "../../../tests/fixtures/ss-review-native-capture/github-expected.json"
        ))
        .unwrap(),
    )
});

/// Models accepted writes separately from the response returned to the caller.
struct Provider<'a> {
    responses: &'a Value,
    fault: u8,
    fault_index: usize,
    requests: Cell<usize>,
    starts: Cell<usize>,
    submit_attempts: Cell<usize>,
    accepted_submissions: Cell<usize>,
    deleted: Cell<bool>,
    findings: RefCell<Vec<Vec<String>>>,
    summaries: RefCell<Vec<Option<String>>>,
}

impl Provider<'_> {
    /// Bounds all provider activity, including erroneous retries and pagination.
    fn request(&self) {
        let count = self.requests.get() + 1;
        // An arbitrary workload guard with headroom for capture, writes, and
        // readback of the bounded plan; this is not a provider protocol limit.
        assert!(count <= 500, "provider request budget exhausted");
        self.requests.set(count);
    }

    /// Loses a write response after the fake provider has accepted the write.
    fn accepted(&self, stage: u8) -> io::Result<()> {
        if self.fault == stage {
            Err(io::Error::other("accepted write response lost"))
        } else {
            Ok(())
        }
    }

    /// Supplies finite readback of every accepted finding in publication order.
    fn review(&self, batch: usize) -> Value {
        let summaries = self.summaries.borrow();
        let findings = self.findings.borrow();
        let summary = summaries[batch].as_deref();
        let submitted = summary.is_some();
        let offset = findings.iter().take(batch).map(Vec::len).sum::<usize>();
        let comments: Vec<_> = findings[batch]
            .iter()
            .enumerate()
            .map(|(index, body)| {
                let global_index = offset + index;
                json!({"id":format!("C{global_index}"),"state":if submitted {"SUBMITTED"} else {"PENDING"},
                "path":format!("src/{global_index}.rs"),"line":null,"startLine":null,
                "subjectType":"FILE","body":body})
            })
            .collect();
        json!({"data":{"node":{"id":format!("review-{batch}"),"state":if submitted {"COMMENTED"} else {"PENDING"},
            "url":"https://github.com/octo/widget/pull/7#review",
            "body":summary.unwrap_or(""),
            "pullRequest":{"id":"PR_7","number":7},"author":{"login":"runner"},
            "commit":{"oid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
            "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":comments}}}})
    }

    /// Returns the generated thread identified by a direct readback query.
    fn thread(&self, thread_id: &str) -> Value {
        let findings = self.findings.borrow();
        let thread = findings
            .iter()
            .flat_map(|batch| batch.iter())
            .enumerate()
            .find_map(|(global_index, _)| {
                let id = format!("T{global_index}");
                (id == thread_id).then(|| {
                    json!({"id":id,"diffSide":null,"subjectType":"FILE",
                    "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                        "nodes":[{"id":format!("C{global_index}")}]}})
                })
            })
            .unwrap_or(Value::Null);
        json!({"data":{"node":thread}})
    }

    /// Implements only the routes used by this publication; all others fail.
    fn response(&self, route: &str, input: &[u8]) -> io::Result<Value> {
        let responses = self.responses;
        if route == "graphql" {
            let request: Value = from_slice(input).unwrap();
            let query = request["query"].as_str().unwrap();
            let variables = &request["variables"];
            if query.contains("states:[PENDING]") {
                return Ok(json!({"data":{"repository":{"pullRequest":{"reviews":{"nodes":[]}}}}}));
            }
            if query.contains("addPullRequestReviewThread(") {
                let batch = self.starts.get() - 1;
                let index = self.findings.borrow()[batch].len();
                let global_index = self
                    .findings
                    .borrow()
                    .iter()
                    .take(batch)
                    .map(Vec::len)
                    .sum::<usize>()
                    + index;
                assert_eq!(variables["path"], format!("src/{global_index}.rs"));
                self.findings.borrow_mut()[batch]
                    .push(variables["body"].as_str().unwrap().to_owned());
                if self.fault == 2 && global_index == self.fault_index {
                    self.accepted(2)?;
                }
                return Ok(json!({"data":{"addPullRequestReviewThread":{"thread":{
                    "id":format!("T{global_index}"),"comments":{"nodes":[{"id":format!("C{global_index}")}]}}}}}));
            }
            if query.contains("addPullRequestReview(") {
                let batch = self.starts.get();
                self.starts.set(batch + 1);
                self.findings.borrow_mut().push(Vec::new());
                self.summaries.borrow_mut().push(None);
                self.accepted(1)?;
                return Ok(json!({"data":{"addPullRequestReview":{"pullRequestReview":{
                    "id":format!("review-{batch}"),"state":"PENDING"}}}}));
            }
            if query.contains("submitPullRequestReview(") {
                let batch = variables["reviewId"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("review-"))
                    .and_then(|id| id.parse::<usize>().ok())
                    .unwrap();
                self.submit_attempts.set(self.submit_attempts.get() + 1);
                assert_eq!(variables["event"], "COMMENT");
                if self.fault == 6 {
                    return Err(io::Error::other("submit response lost without commit"));
                }
                self.summaries.borrow_mut()[batch] =
                    Some(variables["body"].as_str().unwrap().to_owned());
                self.accepted_submissions
                    .set(self.accepted_submissions.get() + 1);
                self.accepted(4)?;
                return Ok(
                    json!({"data":{"submitPullRequestReview":{"pullRequestReview":{
                    "id":format!("review-{batch}"),"state":"COMMENTED",
                    "url":"https://github.com/octo/widget/pull/7#review"}}}}),
                );
            }
            if query.contains("deletePullRequestReview(") {
                assert!(!self.deleted.replace(true));
                return Ok(
                    json!({"data":{"deletePullRequestReview":{"pullRequestReview":{"id":variables["reviewId"]}}}}),
                );
            }
            if query.contains("node(id:$reviewId)") {
                let batch = variables["reviewId"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("review-"))
                    .and_then(|id| id.parse::<usize>().ok())
                    .unwrap();
                let submitted = self.summaries.borrow()[batch].is_some();
                if (self.fault == 3 && !submitted) || (self.fault == 5 && submitted) {
                    return Ok(json!({"data":{"node":null}}));
                }
                return Ok(self.review(batch));
            }
            if query.contains("nodes(ids:$threadIds)") {
                let nodes = variables["threadIds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| self.thread(id.as_str().unwrap())["data"]["node"].clone())
                    .collect::<Vec<_>>();
                return Ok(json!({"data":{"nodes":nodes}}));
            }
            if query.contains("node(id:$threadId)") {
                return Ok(self.thread(variables["threadId"].as_str().unwrap()));
            }
            return Ok(if query.contains("reviewThreads(") {
                responses["reviewThreads"].clone()
            } else if query.contains("timelineItems(") {
                responses["timeline"].clone()
            } else if query.contains("reviews(") {
                responses["reviewEdits"].clone()
            } else if query.contains("comments(") {
                responses["issueEdits"].clone()
            } else {
                panic!("unexpected GraphQL request: {query}")
            });
        }
        Ok(match route {
            "user" => responses["user"].clone(),
            "repos/octo/widget/pulls/7" => {
                let mut pr = responses["pullRequest"].clone();
                pr["html_url"] = json!("https://github.com/octo/widget/pull/7");
                pr
            }
            "repos/octo/widget/pulls/7/reviews?per_page=100" => json!([responses["reviews"]]),
            "repos/octo/widget/issues/7/comments?per_page=100" => {
                json!([responses["issueComments"]])
            }
            "repos/octo/widget/pulls/7/requested_reviewers?per_page=100" => {
                json!([responses["requestedReviewers"]])
            }
            route if route.starts_with("repos/octo/widget/compare/") => {
                responses["compare"].clone()
            }
            _ => panic!("unexpected route: {route}"),
        })
    }
}

impl Process for Provider<'_> {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        self.request();
        assert_eq!(program, "gh");
        assert_eq!(arguments[0], "api");
        let response = self.response(&arguments[1], input)?;
        Ok(ProcessOutput::new(true, to_vec(&response).unwrap(), vec![]))
    }
}

impl Http for Provider<'_> {
    fn send(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai_review::HttpError> {
        panic!("GitHub publication must not use HTTP")
    }
}

/// Refuses retries instead of consulting or waiting on a real clock.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-08-04T12:00:00Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

/// Runs one transaction and checks that its durable result blocks replay.
fn exercise(bytes: &[u8]) {
    // An arbitrary small workload that still exercises ordered findings and
    // failures at different positions in a publication.
    let count = if bytes[0] % 4 == 3 {
        MAX_GITHUB_COMMENTS_PER_REVIEW + 1
    } else {
        usize::from(bytes[0] % 3) + 1
    };
    let fault = bytes[1] % 7;
    let fault_index = usize::from(bytes[2]) % count;
    let (fixture, expected) = &*FIXTURES;
    let provider = Provider {
        responses: &fixture["responses"],
        fault,
        fault_index,
        requests: Cell::new(0),
        starts: Cell::new(0),
        submit_attempts: Cell::new(0),
        accepted_submissions: Cell::new(0),
        deleted: Cell::new(false),
        findings: RefCell::new(Vec::new()),
        summaries: RefCell::new(Vec::new()),
    };
    let plan: Vec<_> = (0..count)
        .map(|index| {
            PublicationPlanItem::new_thread(
                format!("F{index}"),
                format!("Finding {index} λ"),
                ResolvedAnchor::file(format!("src/{index}.rs"), false, None),
            )
        })
        .collect();
    let input = FinalReviewInput {
        target: &fixture["target"],
        plan: &plan,
        summary_body: "Summary λ",
        expected_evidence_hash: "capture",
        baseline_threads: None,
        expected_identity: &expected["authenticatedIdentity"],
        source_commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        merge_base_commit: "cccccccccccccccccccccccccccccccccccccccc",
        discard_pending_review: false,
        resume_discarded_publication: false,
        resume_pending_publication: false,
        publish_closed: false,
        approve_merge: false,
        tenant: None,
    };
    // OS-managed temporary storage keeps fuzz journals outside the checkout.
    let directory = tempfile::Builder::new()
        .prefix("ss-ai-review-fuzz-")
        .tempdir()
        .unwrap();
    let path = directory.path().join("publication-result.json");
    let mut journal = FileTransaction::open(&path, &FixedClock).unwrap();
    let run = || Ok("capture".to_owned());
    let result = publish_final_review(
        &mut journal,
        &path,
        &input,
        &provider,
        &provider,
        &FixedClock,
        |_| run(),
    );
    if matches!(fault, 0 | 4) {
        assert_eq!(result.as_ref().unwrap()["status"], "succeeded");
        assert_eq!(
            provider
                .findings
                .borrow()
                .iter()
                .map(Vec::len)
                .sum::<usize>(),
            count
        );
    } else {
        assert!(result.is_err(), "fault {fault} was not exercised");
    }
    let batch_count = count.div_ceil(MAX_GITHUB_COMMENTS_PER_REVIEW);
    assert!(provider.starts.get() <= batch_count);
    assert!(provider.accepted_submissions.get() <= batch_count);
    assert!(provider.submit_attempts.get() <= batch_count.saturating_mul(3));
    let requests = provider.requests.get();
    if fault == 4 {
        assert_eq!(result.as_ref().unwrap()["status"], "succeeded");
        assert_eq!(provider.accepted_submissions.get(), batch_count);
    } else if fault == 6 {
        let recovered_provider = Provider {
            responses: provider.responses,
            fault: 0,
            fault_index,
            requests: Cell::new(0),
            starts: Cell::new(provider.starts.get()),
            submit_attempts: Cell::new(provider.submit_attempts.get()),
            accepted_submissions: Cell::new(provider.accepted_submissions.get()),
            deleted: Cell::new(false),
            findings: RefCell::new(provider.findings.borrow().clone()),
            summaries: RefCell::new(provider.summaries.borrow().clone()),
        };
        let resume = FinalReviewInput {
            resume_pending_publication: true,
            ..input
        };
        let recovered = publish_final_review(
            &mut journal,
            &path,
            &resume,
            &recovered_provider,
            &recovered_provider,
            &FixedClock,
            |_| run(),
        )
        .unwrap();
        assert_eq!(recovered["status"], "succeeded");
        assert_eq!(recovered_provider.accepted_submissions.get(), batch_count);
        assert!(
            recovered_provider.submit_attempts.get()
                <= batch_count.saturating_mul(3).saturating_add(3)
        );
    } else if fault == 3 {
        let recovered_provider = Provider {
            responses: provider.responses,
            fault: 0,
            fault_index,
            requests: Cell::new(0),
            starts: Cell::new(0),
            submit_attempts: Cell::new(0),
            accepted_submissions: Cell::new(0),
            deleted: Cell::new(false),
            findings: RefCell::new(Vec::new()),
            summaries: RefCell::new(Vec::new()),
        };
        let resume = FinalReviewInput {
            resume_discarded_publication: true,
            ..input
        };
        let recovered = publish_final_review(
            &mut journal,
            &path,
            &resume,
            &recovered_provider,
            &recovered_provider,
            &FixedClock,
            |_| run(),
        )
        .unwrap();
        assert_eq!(recovered["status"], "succeeded");
    } else {
        publish_final_review(
            &mut journal,
            &path,
            &input,
            &provider,
            &provider,
            &FixedClock,
            |_| run(),
        )
        .unwrap_err();
        assert_eq!(
            provider.requests.get(),
            requests,
            "replay contacted provider"
        );
    }
}

fuzz_target!(|input: &[u8]| {
    // A small fixed prefix selects a bounded plan and one publication failure.
    // The upper length is an arbitrary input-size cap; trailing bytes are ignored.
    if input.len() < 3 || input.len() > 64 {
        return;
    }
    exercise(input);
});

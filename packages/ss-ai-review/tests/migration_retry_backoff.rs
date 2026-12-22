//! Exercises bounded retry delays through offline provider capture.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::json;
use ss_ai_review::{
    Clock, Http, HttpResponse, Process, ProcessOutput, capture_target, classification,
    collect_capture,
};

/// Returns a finite run of refusals and records waits without real time.
struct Provider {
    refusals: Cell<usize>,
    calls: Cell<usize>,
    waits: RefCell<Vec<Duration>>,
}

impl Provider {
    /// Bounds the fake independently of the retry loop under test.
    fn refuses(&self) -> bool {
        let calls = self.calls.get().checked_add(1).unwrap();
        assert!(calls <= self.refusals.get().checked_add(1).unwrap());
        self.calls.set(calls);
        calls <= self.refusals.get()
    }
}

impl Process for Provider {
    fn execute(&self, program: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        if program == "az" {
            return Ok(ProcessOutput::new(true, b"fixture-token".to_vec(), vec![]));
        }
        assert_eq!(program, "gh");
        if self.refuses() {
            Ok(ProcessOutput::new(
                false,
                b"HTTP/2 429 refusal\r\n\r\n{\"message\":\"rate limit\"}".to_vec(),
                vec![],
            ))
        } else {
            Ok(ProcessOutput::new(true, b"not-json".to_vec(), vec![]))
        }
    }
}

impl Http for Provider {
    fn send(
        &self,
        method: &str,
        _: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai_review::HttpError> {
        assert_eq!(method, "GET");
        assert_eq!(token, "fixture-token");
        assert!(body.is_none());
        if self.refuses() {
            Ok(HttpResponse::new(
                429,
                BTreeMap::new(),
                b"rate limit".to_vec(),
            ))
        } else {
            Ok(HttpResponse::new(
                200,
                BTreeMap::new(),
                b"not-json".to_vec(),
            ))
        }
    }
}

impl Clock for Provider {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, duration: Duration) -> Result<(), AppError> {
        assert!(self.waits.borrow().len() < self.refusals.get());
        self.waits.borrow_mut().push(duration);
        Ok(())
    }
}

#[test]
fn repeated_provider_rate_refusals_use_bounded_exponential_backoff() {
    for (url, github) in [
        ("https://github.com/octo/widget/pull/7", true),
        (
            "https://dev.azure.com/org/project/_git/repo/pullrequest/17",
            false,
        ),
    ] {
        // Continue well past both caps to exercise repeated capped waits.
        let provider = Provider {
            refusals: Cell::new(20),
            calls: Cell::new(0),
            waits: RefCell::new(Vec::new()),
        };
        let target = capture_target(&json!({"url":url})).unwrap();
        let error = collect_capture(&target, None, &provider, &provider, &provider).unwrap_err();
        assert_eq!(
            classification(&error),
            if github {
                ss_ai_runtime::ErrorKind::ExplicitRateLimited
            } else {
                ss_ai_runtime::ErrorKind::Service
            }
        );
        let waits = provider.waits.borrow();
        assert_eq!(
            waits.len(),
            if github { 8 } else { provider.refusals.get() }
        );
        let cap = *waits.last().unwrap();
        assert!(cap > Duration::ZERO);
        // Each local backoff doubles until reaching the observed cap.
        assert!(waits.windows(2).all(
            |pair| matches!(pair, [left, right] if *right == left.saturating_mul(2).min(cap))
        ));
        assert!(
            waits
                .windows(2)
                .any(|pair| matches!(pair, [left, right] if left < right))
        );
        assert!(waits.iter().rev().take(2).all(|wait| *wait == cap));
        if github {
            assert_eq!(cap, Duration::from_secs(300));
            assert!(waits.iter().all(|wait| *wait >= Duration::from_secs(60)));
        }
    }
}

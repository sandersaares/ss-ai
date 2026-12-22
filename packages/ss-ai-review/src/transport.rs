//! Owns authenticated request execution and evidence-based replay decisions.
//!
//! Provider adapters choose routes and interpret successful data; this module
//! preserves raw responses until it can classify refusal, failure, or success.
//! See `docs/implementation/transport.md` for recovery and credential boundaries.

use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::fmt;
use std::sync::LazyLock;
use std::time::Duration;

use jiff::ToSpan;
use jiff::civil::Date;
use ohno::AppError;
use regex::Regex;
use reqwest::Method;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{Value, json};

use crate::error::fail;
use crate::json::{array, boolean, field};
use crate::target::{Platform, Target, escape};
use crate::tracker_target::TrackerTarget;
use crate::{Clock, Process};

/// GitHub Search exposes only this many results for one query.
const GITHUB_SEARCH_RESULT_LIMIT: usize = 1000;
/// GitHub accepts a short deliberate pause between review mutation calls.
const GITHUB_MUTATION_BASE_DELAY: Duration = Duration::from_secs(2);
/// Further pacing remains bounded even during sustained throttling.
const GITHUB_MUTATION_MAX_DELAY: Duration = Duration::from_secs(30);
/// Transport-owned GitHub reads and ordinary writes retry only a bounded number.
const MAX_GITHUB_RATE_LIMIT_ATTEMPTS: u32 = 8;
/// Locally computed backoff uses this ceiling without constraining server guidance.
const MAX_GITHUB_RATE_LIMIT_DELAY_MILLIS: u64 = 300_000;

/// Classifies an HTTP boundary failure before transport decides whether to replay.
///
/// Implementations declare whether a failed request can be repeated. The
/// decision therefore remains part of the injected HTTP boundary rather than
/// depending on the concrete client used by [`NativeHttp`].
#[derive(Debug)]
pub struct HttpError {
    /// Original transport failure retained for diagnostics and classification.
    cause: Box<dyn Error + Send + Sync>,
    /// Whether a read request can safely replay this failed attempt.
    retryable: bool,
}

impl HttpError {
    /// Marks a failure that a read request may retry.
    pub fn retryable(cause: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            cause: cause.into(),
            retryable: true,
        }
    }

    /// Marks a failure that transport must not retry automatically.
    pub fn non_retryable(cause: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            cause: cause.into(),
            retryable: false,
        }
    }

    /// Reports whether transport may replay a read after this failure.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        self.retryable
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.cause, f)
    }
}

impl Error for HttpError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl From<AppError> for HttpError {
    fn from(error: AppError) -> Self {
        Self::non_retryable(error.into_std_error())
    }
}

/// Provides an injectable HTTP boundary for Azure DevOps.
///
/// Transport supplies the OAuth token and decides retry policy. Implementations
/// execute a single request and retain status, headers, and bytes for that
/// decision. Tests can supply replies without contacting a service.
pub trait Http {
    /// Sends one request without automatic application-level retries.
    ///
    /// `body`, when present, contains UTF-8 JSON. Keep `token` out of diagnostics
    /// and report HTTP refusals as responses so transport can classify them.
    fn send(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError>;

    /// Sends a JSON Patch document using its distinct media type.
    ///
    /// Implementations that do not support JSON Patch refuse the request
    /// instead of sending it as ordinary JSON.
    fn send_json_patch(
        &self,
        _method: &str,
        _url: &str,
        _token: &str,
        _body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        Err(HttpError::from(fail(
            ss_ai_runtime::ErrorKind::Service,
            "JSON Patch HTTP requests are not supported",
        )))
    }

    /// Supplies an isolated binary boundary for legacy transport unit tests.
    fn send_binary(
        &self,
        _method: &str,
        _url: &str,
        _token: &str,
        _body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        Err(HttpError::from(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Binary HTTP requests are not supported",
        )))
    }
}

/// Retains HTTP status and continuation evidence separately from response bytes.
///
/// Use this at the HTTP boundary before parsing provider JSON. Status and
/// headers determine authentication recovery, throttling, and pagination even
/// when the body is empty or malformed.
#[derive(Debug)]
#[non_exhaustive]
pub struct HttpResponse {
    /// Status code used to distinguish success, refusal, and uncertain writes.
    pub status: u16,
    /// Lowercase header names preserving retry, content-type, and paging evidence.
    pub headers: BTreeMap<String, String>,
    /// Raw provider bytes, decoded only after transport classifies the reply.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Supplies captured response evidence from native HTTP or a test implementation.
    #[must_use]
    pub fn new(status: u16, headers: BTreeMap<String, String>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }
}

/// Reuses one HTTP client and keeps OAuth headers out of diagnostics.
///
/// The executable creates this boundary for Azure requests. Authentication
/// discovery and request replay remain with transport rather than the client.
#[derive(Debug)]
pub struct NativeHttp {
    /// Shared connection client configured not to redirect OAuth requests.
    client: Client,
}

impl NativeHttp {
    /// Creates the invocation's client with bounded requests and no redirects.
    pub fn new() -> Result<Self, AppError> {
        // Match the existing review transport's ordinary request timeout.
        // Redirects must not move an OAuth request to an unexpected destination.
        Ok(Self {
            client: Client::builder()
                .timeout(Duration::from_secs(100))
                .redirect(Policy::none())
                .build()?,
        })
    }

    /// Builds requests through the same credential and client boundary.
    fn request(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
        kind: HttpBodyKind,
    ) -> Result<reqwest::blocking::Request, HttpError> {
        let accept = match kind {
            HttpBodyKind::Binary if method == "GET" => "application/octet-stream",
            HttpBodyKind::Json | HttpBodyKind::JsonPatch | HttpBodyKind::Binary => {
                "application/json"
            }
        };
        let mut request = self
            .client
            .request(
                Method::from_bytes(method.as_bytes()).map_err(HttpError::non_retryable)?,
                url,
            )
            .bearer_auth(token)
            .header("Accept", accept);
        if let Some(body) = body {
            request = request
                .header(
                    "Content-Type",
                    match kind {
                        HttpBodyKind::Json => "application/json; charset=utf-8",
                        HttpBodyKind::JsonPatch => "application/json-patch+json",
                        HttpBodyKind::Binary => "application/octet-stream",
                    },
                )
                .body(body.to_owned());
        }
        // reqwest build failures were previously eligible for read replay; the
        // boundary carries that decision without exposing reqwest to transport.
        request.build().map_err(HttpError::retryable)
    }

    /// Preserves status and headers before the transport classifies a reply.
    fn execute(&self, request: reqwest::blocking::Request) -> Result<HttpResponse, HttpError> {
        let response = self.client.execute(request).map_err(HttpError::retryable)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                Ok((
                    name.as_str().to_owned(),
                    value.to_str().map_err(HttpError::non_retryable)?.to_owned(),
                ))
            })
            .collect::<Result<_, HttpError>>()?;
        Ok(HttpResponse::new(
            status,
            headers,
            response.bytes().map_err(HttpError::retryable)?.to_vec(),
        ))
    }
}

impl Http for NativeHttp {
    /// Sends JSON bytes directly so the Azure CLI cannot alter service Unicode.
    fn send(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        let request = self.request(method, url, token, body, HttpBodyKind::Json)?;
        self.execute(request)
    }

    fn send_json_patch(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        let request = self.request(method, url, token, body, HttpBodyKind::JsonPatch)?;
        self.execute(request)
    }

    fn send_binary(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        let request = self.request(method, url, token, body, HttpBodyKind::Binary)?;
        self.execute(request)
    }
}

/// Selects the request media type without changing authentication handling.
#[derive(Clone, Copy)]
enum HttpBodyKind {
    /// Ordinary provider JSON.
    Json,
    /// JSON Patch operations.
    JsonPatch,
    /// Attachment bytes for isolated legacy transport tests.
    Binary,
}

/// Shares authentication, retry, and paging behavior across native operations.
///
/// An invocation retains one transport for its provider and injected effects.
/// Successful JSON is returned only after replay and authentication decisions;
/// uncertain writes are not converted into retryable read failures.
pub(crate) struct Transport<'a> {
    /// Routes requests through GitHub CLI or Azure native HTTP.
    pub(crate) platform: Platform,
    /// Azure collection root needed to turn relative routes into complete URLs.
    collection: Option<String>,
    /// Optional OAuth tenant passed to Azure CLI during token acquisition.
    tenant: Option<String>,
    /// Invocation-local OAuth credential; never serialized or quoted in errors.
    token: Option<String>,
    /// Launch boundary for GitHub requests and Azure authentication discovery.
    process: &'a dyn Process,
    /// Byte-preserving Azure request boundary independent of CLI output encoding.
    http: &'a dyn Http,
    /// Common time source for recovery guidance and waits.
    pub(crate) clock: &'a dyn Clock,
    /// Delay applied after the first mutation in this invocation.
    github_mutation_delay: Cell<Duration>,
    /// Records whether a prior GitHub mutation established the pacing interval.
    github_mutation_started: Cell<bool>,
    /// Preserves service recovery guidance for transaction-managed retries.
    github_rate_limit_delay: Cell<Option<Duration>>,
}

/// Selects whether a provider refusal can safely be retried.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestPolicy {
    Standard,
    WriteOnce,
    ApprovalOnce,
    TransactionManagedRateLimit,
}

impl<'a> Transport<'a> {
    /// Binds provider coordinates and dependencies without acquiring credentials.
    ///
    /// Azure tokens are acquired lazily when the first request needs one.
    pub(crate) fn new(
        target: &Target,
        tenant: Option<&str>,
        process: &'a dyn Process,
        http: &'a dyn Http,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            platform: target.platform,
            collection: target.collection_url.clone(),
            tenant: tenant.map(str::to_owned),
            token: None,
            process,
            http,
            clock,
            github_mutation_delay: Cell::new(GITHUB_MUTATION_BASE_DELAY),
            github_mutation_started: Cell::new(false),
            github_rate_limit_delay: Cell::new(None),
        }
    }

    /// Binds tracker coordinates without requiring a pull request target.
    pub(crate) fn new_tracker(
        target: &TrackerTarget,
        tenant: Option<&str>,
        process: &'a dyn Process,
        http: &'a dyn Http,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            platform: target.platform,
            collection: target.collection_url.clone(),
            tenant: tenant.map(str::to_owned),
            token: None,
            process,
            http,
            clock,
            github_mutation_delay: Cell::new(GITHUB_MUTATION_BASE_DELAY),
            github_mutation_started: Cell::new(false),
            github_rate_limit_delay: Cell::new(None),
        }
    }

    /// Waits between GitHub mutations without constraining fake test clocks.
    pub(crate) fn pace_github_mutation(&self) -> Result<(), AppError> {
        if self.github_mutation_started.replace(true) {
            self.clock.wait(self.github_mutation_delay.get())?;
        }
        Ok(())
    }

    /// Increases pacing after GitHub establishes a throttle refusal.
    pub(crate) fn note_github_throttle(&self) {
        self.github_mutation_delay.set(
            self.github_mutation_delay
                .get()
                .saturating_mul(2)
                .min(GITHUB_MUTATION_MAX_DELAY),
        );
    }

    /// Takes the latest service recovery delay, if a mutation captured one.
    pub(crate) fn take_github_rate_limit_delay(&self) -> Option<Duration> {
        self.github_rate_limit_delay.take()
    }

    /// Exposes the configured collection for provider route validation.
    pub(crate) fn ado_collection(&self) -> Option<&str> {
        self.collection.as_deref()
    }

    /// Makes an ordinary resource request, refusing unexpected ADO truncation.
    pub(crate) fn request(
        &mut self,
        path: &str,
        method: &str,
        body: Option<&Value>,
    ) -> Result<Value, AppError> {
        match self.platform {
            Platform::GitHub => self.github(path, method, body, false, RequestPolicy::Standard),
            Platform::AzureDevOps => {
                let page = self.ado(path, method, body, &[], "7.1")?;
                if page.continuation.is_some() {
                    return Err(fail(
                        if method == "GET" {
                            ss_ai_runtime::ErrorKind::Service
                        } else {
                            ss_ai_runtime::ErrorKind::AmbiguousWrite
                        },
                        format!("Unexpected continuation for {path}"),
                    ));
                }
                Ok(page.payload)
            }
        }
    }

    /// Reads a GitHub resource, accepting an explicit HTTP 404 as absence.
    ///
    /// No diagnostic text or response body can turn another failure into absence.
    pub(crate) fn github_get_if_found(&self, path: &str) -> Result<Option<Value>, AppError> {
        if self.platform != Platform::GitHub {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "A GitHub transport is required",
            ));
        }
        self.github_optional(
            path,
            "GET",
            None,
            false,
            RequestPolicy::Standard,
            GithubResponseMode::OptionalNotFound,
        )
    }

    /// Renewal writes cannot retry even an explicit rate refusal without a new freshness check.
    pub(crate) fn github_write_once(&self, path: &str, body: &Value) -> Result<Value, AppError> {
        self.github(path, "POST", Some(body), false, RequestPolicy::WriteOnce)
    }

    /// Dismissal is a separate, nonreplayable decision effect.
    pub(crate) fn github_dismiss_once(&self, path: &str, body: &Value) -> Result<Value, AppError> {
        self.github(path, "PUT", Some(body), false, RequestPolicy::WriteOnce)
    }

    /// Approval success requires no response metadata and is never replayed.
    pub(crate) fn github_approve_once(&self, path: &str, body: &Value) -> Result<(), AppError> {
        self.github(path, "POST", Some(body), false, RequestPolicy::ApprovalOnce)?;
        Ok(())
    }

    /// Retries a write only when an HTTP response establishes rate refusal.
    pub(crate) fn github_write_retrying_refusals(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<Value, AppError> {
        self.github_optional(
            path,
            "POST",
            Some(body),
            false,
            RequestPolicy::Standard,
            GithubResponseMode::RefusalRetryWrite,
        )?
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unexpected absent GitHub response",
            )
        })
    }

    /// A renewal must recheck freshness rather than replay a refused ADO write.
    pub(crate) fn ado_write_once(
        &mut self,
        path: &str,
        method: &str,
        body: &Value,
    ) -> Result<Value, AppError> {
        let page = self.ado_request(
            path,
            method,
            Some(body),
            &[],
            "7.1",
            RequestPolicy::WriteOnce,
        )?;
        if page.continuation.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "Unexpected ADO write continuation",
            ));
        }
        Ok(page.payload)
    }

    /// A reviewer removal cannot be replayed after an uncertain response.
    pub(crate) fn ado_delete_once(&mut self, path: &str) -> Result<Value, AppError> {
        let page = self.ado_request(path, "DELETE", None, &[], "7.1", RequestPolicy::WriteOnce)?;
        if page.continuation.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "Unexpected ADO delete continuation",
            ));
        }
        Ok(page.payload)
    }

    /// Retries explicit rate-limit refusals for initial publication writes.
    pub(crate) fn ado_write_with_rate_limit_retries(
        &mut self,
        path: &str,
        method: &str,
        body: &Value,
    ) -> Result<Value, AppError> {
        let page = self.ado_request(
            path,
            method,
            Some(body),
            &[],
            "7.1",
            RequestPolicy::Standard,
        )?;
        if page.continuation.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "Unexpected ADO write continuation",
            ));
        }
        Ok(page.payload)
    }

    /// A successful vote needs no response payload and is never replayed.
    pub(crate) fn ado_approve_once(&mut self, path: &str, body: &Value) -> Result<(), AppError> {
        self.ado_request(
            path,
            "PUT",
            Some(body),
            &[],
            "7.1",
            RequestPolicy::ApprovalOnce,
        )?;
        Ok(())
    }

    /// Reads GitHub slurped REST pages or a checked ADO list envelope.
    pub(crate) fn list(&mut self, path: &str) -> Result<Vec<Value>, AppError> {
        match self.platform {
            Platform::GitHub => {
                let separator = if path.contains('?') { '&' } else { '?' };
                let pages = self.github(
                    &format!("{path}{separator}per_page=100"),
                    "GET",
                    None,
                    true,
                    RequestPolicy::Standard,
                )?;
                let Value::Array(pages) = pages else {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Expected an array in service evidence",
                    ));
                };
                // A successful slurped response contains at least one page, even
                // when the provider returned an empty collection.
                if pages.is_empty() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub list has no response pages",
                    ));
                }
                let mut values = Vec::new();
                for page in pages {
                    match page {
                        Value::Array(page) => values.extend(page),
                        Value::Object(_) => values.push(page),
                        _ => {
                            return Err(fail(
                                ss_ai_runtime::ErrorKind::Service,
                                "Invalid GitHub list page",
                            ));
                        }
                    }
                }
                Ok(values)
            }
            Platform::AzureDevOps => ado_items(&self.request(path, "GET", None)?),
        }
    }

    /// Reads a GitHub issue search's total without paging through its capped results.
    fn search_issue_total(&self, query: &str) -> Result<usize, AppError> {
        if self.platform != Platform::GitHub {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "GitHub issue search is unavailable for this provider",
            ));
        }
        let page = self.github(
            &format!("search/issues?q={}&per_page=1", escape(query)),
            "GET",
            None,
            false,
            RequestPolicy::Standard,
        )?;
        if boolean(field(&page, "incomplete_results")?)? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub returned incomplete search results",
            ));
        }
        field(&page, "total_count")?
            .as_u64()
            .and_then(|total| usize::try_from(total).ok())
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Invalid GitHub search total count",
                )
            })
    }

    /// Reads a complete GitHub issue search below the service's result cap.
    fn search_issue_page_set(
        &self,
        query: &str,
        expected_total: usize,
    ) -> Result<Vec<Value>, AppError> {
        let pages = self.github(
            &format!("search/issues?q={}&per_page=100", escape(query)),
            "GET",
            None,
            true,
            RequestPolicy::Standard,
        )?;
        let pages = array(&pages)?;
        if pages.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub search has no response pages",
            ));
        }

        let mut result = Vec::new();
        let mut observed_total = None;
        for page in pages {
            if boolean(field(page, "incomplete_results")?)? {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub returned incomplete search results",
                ));
            }
            let total = field(page, "total_count")?
                .as_u64()
                .and_then(|total| usize::try_from(total).ok())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Invalid GitHub search total count",
                    )
                })?;
            if observed_total.is_some_and(|expected| expected != total) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub search total changed while paging",
                ));
            }
            observed_total = Some(total);
            result.extend_from_slice(array(field(page, "items")?)?);
        }
        let total = observed_total.expect("At least one GitHub search page is required");
        if total != expected_total {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub search total changed before pagination",
            ));
        }
        if result.len() != total {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub search did not return the complete result set",
            ));
        }
        Ok(result)
    }

    /// Partitions a GitHub issue search into complete disjoint date ranges.
    fn search_issue_range(
        &mut self,
        query: &str,
        start: Date,
        end: Date,
        result: &mut Vec<Value>,
    ) -> Result<(), AppError> {
        let range = format!("{query} created:{start}..{end}");
        let total = self.search_issue_total(&range)?;
        if total <= GITHUB_SEARCH_RESULT_LIMIT {
            result.extend(self.search_issue_page_set(&range, total)?);
            return Ok(());
        }
        if start == end {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub search has more than 1000 results on one creation date",
            ));
        }

        let days = end.since(start)?.get_days().div_euclid(2).max(0);
        let middle = start.checked_add(i64::from(days).days())?;
        let after = middle.tomorrow()?;
        self.search_issue_range(query, start, middle, result)?;
        self.search_issue_range(query, after, end, result)
    }

    /// Reads every page of a GitHub issue search, partitioning the result cap.
    pub(crate) fn search_issues(&mut self, query: &str) -> Result<Vec<Value>, AppError> {
        let total = self.search_issue_total(query)?;
        if total <= GITHUB_SEARCH_RESULT_LIMIT {
            return self.search_issue_page_set(query, total);
        }

        let mut result = Vec::new();
        // GitHub did not exist before this lower bound, so the first range covers
        // every possible pull request while remaining independent of repository age.
        let start: Date = "1970-01-01".parse()?;
        let end: Date = self.clock.now().strftime("%Y-%m-%d").to_string().parse()?;
        self.search_issue_range(query, start, end, &mut result)?;
        if result.len() != total {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Partitioned GitHub search did not return the complete result set",
            ));
        }
        Ok(result)
    }

    /// Reads every Azure DevOps list page and rejects continuation cycles.
    pub(crate) fn ado_list(&mut self, path: &str) -> Result<Vec<Value>, AppError> {
        let mut token: Option<String> = None;
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        loop {
            let query = token
                .as_ref()
                .map(|value| vec![("continuationToken", value.clone())])
                .unwrap_or_default();
            let page = self.ado(path, "GET", None, &query, "7.1")?;
            result.extend(ado_items(&page.payload)?);
            match page.continuation {
                None => return Ok(result),
                Some(next) if seen.insert(next.clone()) => token = Some(next),
                Some(_) => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Azure DevOps continuation token repeated",
                    ));
                }
            }
        }
    }

    /// Executes a read-only GraphQL query while preserving complete evidence.
    ///
    /// Variables travel as JSON on stdin. Callers use this for queries, not
    /// mutations, because transport treats the POST as a replayable read.
    pub(crate) fn graphql(&self, query: &str, variables: &Value) -> Result<Value, AppError> {
        let value = self.github(
            "graphql",
            "POST",
            Some(&json!({ "query": query, "variables": variables })),
            false,
            RequestPolicy::Standard,
        )?;
        if value
            .get("errors")
            .is_some_and(|errors| errors.as_array().is_none_or(|errors| !errors.is_empty()))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                format!(
                    "GraphQL returned incomplete evidence: {}",
                    diagnostic(&value.to_string())
                ),
            ));
        }
        Ok(value)
    }

    /// Performs a GraphQL mutation without treating transport failures as reads.
    pub(crate) fn graphql_mutation(
        &self,
        query: &str,
        variables: &Value,
        mutation_field: &str,
    ) -> Result<Value, AppError> {
        self.graphql_mutation_with_policy(query, variables, mutation_field, RequestPolicy::Standard)
    }

    /// Performs a GraphQL mutation whose rate recovery is owned by its transaction.
    pub(crate) fn graphql_mutation_transaction_managed(
        &self,
        query: &str,
        variables: &Value,
        mutation_field: &str,
    ) -> Result<Value, AppError> {
        self.graphql_mutation_with_policy(
            query,
            variables,
            mutation_field,
            RequestPolicy::TransactionManagedRateLimit,
        )
    }

    /// Classifies one mutation response under the caller's replay authority.
    fn graphql_mutation_with_policy(
        &self,
        query: &str,
        variables: &Value,
        mutation_field: &str,
        policy: RequestPolicy,
    ) -> Result<Value, AppError> {
        let value = self
            .github_optional(
                "graphql",
                "POST",
                Some(&json!({ "query": query, "variables": variables })),
                false,
                policy,
                GithubResponseMode::Mutation {
                    field: mutation_field,
                },
            )?
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    "Missing GraphQL mutation response",
                )
            })?;
        if value
            .get("errors")
            .is_some_and(|errors| errors.as_array().is_none_or(|errors| !errors.is_empty()))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                format!(
                    "GraphQL mutation returned incomplete evidence: {}",
                    diagnostic(&value.to_string())
                ),
            ));
        }
        Ok(value)
    }

    /// Runs GitHub CLI requests with separate refusal and transient-read recovery.
    ///
    /// Included headers support classification for individual requests; slurped
    /// pages preserve complete list results. Uncertain writes are never replayed.
    fn github(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        paginated: bool,
        policy: RequestPolicy,
    ) -> Result<Value, AppError> {
        self.github_optional(
            path,
            method,
            body,
            paginated,
            policy,
            GithubResponseMode::Standard,
        )?
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unexpected absent GitHub response",
            )
        })
    }

    /// Retains explicit HTTP absence separately from other request failures.
    fn github_optional(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        paginated: bool,
        policy: RequestPolicy,
        response_mode: GithubResponseMode<'_>,
    ) -> Result<Option<Value>, AppError> {
        let mut arguments = vec![
            "api".to_owned(),
            path.to_owned(),
            "--method".to_owned(),
            method.to_owned(),
        ];
        if paginated {
            arguments.extend(["--paginate".to_owned(), "--slurp".to_owned()]);
        } else {
            arguments.push("--include".to_owned());
        }
        let input = body.map(serde_json::to_vec).transpose()?;
        if input.is_some() {
            arguments.extend(["--input".to_owned(), "-".to_owned()]);
        }
        let read = method == "GET"
            || (path == "graphql" && !matches!(response_mode, GithubResponseMode::Mutation { .. }));
        let mut transient_attempt = 0_u32;
        let mut rate_attempt = 0_u32;
        loop {
            let output = self
                .process
                .execute("gh", &arguments, input.as_deref().unwrap_or_default())
                .map_err(|error| {
                    crate::error::caused_by(
                        if read {
                            ss_ai_runtime::ErrorKind::Service
                        } else {
                            ss_ai_runtime::ErrorKind::AmbiguousWrite
                        },
                        "Unable to run gh; install and authenticate GitHub CLI".to_owned(),
                        error,
                    )
                })?;
            if policy == RequestPolicy::ApprovalOnce && output.success {
                return Ok(Some(Value::Null));
            }
            let stdout = String::from_utf8(output.stdout).map_err(|error| {
                crate::error::caused_by(
                    if read {
                        ss_ai_runtime::ErrorKind::Service
                    } else {
                        ss_ai_runtime::ErrorKind::AmbiguousWrite
                    },
                    "GitHub output is not UTF-8".to_owned(),
                    error,
                )
            })?;
            let (headers, payload) = split_headers(&stdout);
            // Only a failed request with an actual status line can establish
            // absence. Error prose and JSON bodies are not status evidence.
            if matches!(response_mode, GithubResponseMode::OptionalNotFound)
                && !output.success
                && response_status(headers) == Some(404)
            {
                return Ok(None);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let error_text = format!("{stderr}\n{payload}");
            let status_text = format!("{headers}\n{stderr}");
            let json = serde_json::from_str::<Value>(payload);
            let explicit_graphql_refusal = if let GithubResponseMode::Mutation { field } =
                response_mode
                && let Ok(value) = &json
                && value.get("errors").is_some()
            {
                Some((
                    github_graphql_mutation_refusal(
                        value,
                        field,
                        response_status(headers).or_else(|| output.success.then_some(200)),
                        &stderr,
                    ),
                    value,
                ))
            } else {
                None
            };
            if let Some((refusal, _)) = explicit_graphql_refusal {
                let diagnostics = format!("{status_text}\n{stderr}\n{payload}");
                let delay = github_delay(&diagnostics, rate_attempt, true, self.clock);
                if refusal {
                    if policy == RequestPolicy::TransactionManagedRateLimit {
                        self.github_rate_limit_delay
                            .set(github_server_delay(&diagnostics, self.clock));
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                            format!(
                                "GitHub GraphQL mutation was rate limited: {}",
                                diagnostic(&error_text)
                            ),
                        ));
                    }
                    self.note_github_throttle();
                    if rate_attempt >= MAX_GITHUB_RATE_LIMIT_ATTEMPTS {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                            "GitHub GraphQL mutation rate-limit retry budget was exhausted",
                        ));
                    }
                    rate_attempt = rate_attempt.saturating_add(1);
                    self.clock.wait(delay).map_err(|error| {
                        crate::error::caused_by(
                            ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                            "GitHub rate-limit wait was interrupted",
                            error.into_std_error(),
                        )
                    })?;
                    continue;
                }
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!(
                        "GraphQL mutation returned conflicting error evidence: {}",
                        diagnostic(&error_text)
                    ),
                ));
            }
            // A truncated body may conceal an accepted receipt despite its status.
            let unreadable_write_body = matches!(
                response_mode,
                GithubResponseMode::Mutation { .. } | GithubResponseMode::RefusalRetryWrite
            ) && !payload.trim().is_empty()
                && json.is_err();
            let rate_evidence = rate_message(&error_text)
                || (matches!(response_mode, GithubResponseMode::Mutation { .. })
                    && json
                        .as_ref()
                        .is_ok_and(|value| github_rate_limit(Some(403), "", Some(value))));
            let write_conflicting = matches!(
                response_mode,
                GithubResponseMode::Mutation { .. } | GithubResponseMode::RefusalRetryWrite
            ) && (((rate_evidence
                || response_status(headers) == Some(429))
                && !stderr.trim().is_empty()
                && (!rate_message(&stderr) || conflicting_refusal_message(&stderr)))
                || match json.as_ref() {
                    Ok(value) => {
                        !value.is_object()
                            || github_partial_write(value)
                            || ((rate_evidence || response_status(headers) == Some(429))
                                && value.get("message").is_some_and(|message| {
                                    message
                                        .as_str()
                                        .is_none_or(|message| {
                                            !rate_message(message)
                                                || conflicting_refusal_message(message)
                                        })
                                }))
                            // Generic 403 needs rate evidence in the response
                            // body itself, not only in CLI diagnostics.
                            || (response_status(headers) == Some(403)
                                && rate_evidence
                                && !value
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .is_some_and(rate_message)
                                && !github_rate_limit(Some(403), "", Some(value)))
                    }
                    Err(_) => {
                        // An empty 429 establishes refusal; an empty generic
                        // 403 and diagnostic prose do not establish the write's
                        // outcome. An unreadable body may conceal data.
                        unreadable_write_body
                            || (response_status(headers) == Some(403) && rate_evidence)
                    }
                });
            // A mutation can only be replayed when the HTTP response itself
            // establishes refusal; GraphQL error prose may accompany a write.
            let rate_limited = match response_mode {
                GithubResponseMode::Mutation { .. } | GithubResponseMode::RefusalRetryWrite => {
                    let partial = write_conflicting
                        || unreadable_write_body
                        || json.as_ref().is_ok_and(github_partial_write);
                    !partial
                        && !output.success
                        && (response_status(headers) == Some(429)
                            || (response_status(headers) == Some(403) && rate_evidence))
                }
                _ => {
                    !output.success
                        && github_rate_limit(
                            response_status(headers),
                            &error_text,
                            json.as_ref().ok(),
                        )
                }
            };
            if rate_limited {
                if policy != RequestPolicy::Standard
                    && policy != RequestPolicy::TransactionManagedRateLimit
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::RateLimited,
                        "GitHub refused the renewal for rate limiting; no write was retried",
                    ));
                }
                let delay = github_delay(
                    &format!("{status_text}\n{payload}"),
                    rate_attempt,
                    true,
                    self.clock,
                );
                if policy == RequestPolicy::TransactionManagedRateLimit {
                    self.github_rate_limit_delay
                        .set(github_server_delay(&status_text, self.clock));
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                        "GitHub refused the mutation for rate limiting; transaction recovery is required",
                    ));
                }
                self.note_github_throttle();
                if rate_attempt >= MAX_GITHUB_RATE_LIMIT_ATTEMPTS {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                        "GitHub rate-limit retry budget was exhausted",
                    ));
                }
                rate_attempt = rate_attempt.saturating_add(1);
                eprintln!(
                    "GitHub rate-limit refusal; waiting {} ms before retrying",
                    delay.as_millis()
                );
                if let Err(error) = self.clock.wait(delay) {
                    // The last attempt was refused and no next attempt began.
                    // Preserve that evidence for the publication journal.
                    if matches!(
                        response_mode,
                        GithubResponseMode::Mutation { .. } | GithubResponseMode::RefusalRetryWrite
                    ) {
                        return Err(crate::error::caused_by(
                            ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                            "GitHub rate-limit wait was interrupted",
                            error.into_std_error(),
                        )
                        .into());
                    }
                    return Err(error);
                }
                continue;
            }
            if output.success {
                if payload.trim().is_empty() && method == "DELETE" {
                    return Ok(Some(Value::Null));
                }
                return json.map(Some).map_err(|error| {
                    crate::error::caused_by(
                        if read {
                            ss_ai_runtime::ErrorKind::Service
                        } else {
                            ss_ai_runtime::ErrorKind::AmbiguousWrite
                        },
                        "GitHub returned invalid JSON".to_owned(),
                        error,
                    )
                    .into()
                });
            }
            // Read-only GraphQL uses POST but can safely repeat transient failures.
            if read
                && transient_attempt < 4
                && github_transient(&format!("{status_text}\n{error_text}"))
            {
                self.clock.wait(github_delay(
                    &error_text,
                    transient_attempt,
                    false,
                    self.clock,
                ))?;
                transient_attempt = transient_attempt.saturating_add(1);
                continue;
            }
            let kind = if write_conflicting || unreadable_write_body {
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            } else if matches!(
                response_mode,
                GithubResponseMode::Mutation { .. } | GithubResponseMode::RefusalRetryWrite
            ) {
                match response_status(headers) {
                    Some(401) => ss_ai_runtime::ErrorKind::Authentication,
                    Some(403) => ss_ai_runtime::ErrorKind::PermissionDenied,
                    Some(422) => ss_ai_runtime::ErrorKind::ValidationRefusal,
                    _ => ss_ai_runtime::ErrorKind::AmbiguousWrite,
                }
            } else if http_status(&status_text, 401) || error_text.contains("gh auth login") {
                ss_ai_runtime::ErrorKind::Authentication
            } else if http_status(&status_text, 403) || http_status(&status_text, 422) {
                ss_ai_runtime::ErrorKind::PermissionDenied
            } else if read {
                ss_ai_runtime::ErrorKind::Service
            } else {
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            };
            return Err(fail(
                kind,
                format!("GitHub request failed: {}", diagnostic(&error_text)),
            ));
        }
    }

    /// Acquires only the ASCII OAuth token; service content never travels via az.
    fn access_token(&mut self) -> Result<&str, AppError> {
        if self.token.is_none() {
            self.token = Some(Self::azure_access_token(
                self.process,
                self.tenant.as_deref(),
            )?);
        }
        self.token.as_deref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Authentication,
                "Azure OAuth token unavailable",
            )
        })
    }

    /// Shares OAuth discovery between REST reads and isolated Azure Git fetches.
    pub(crate) fn azure_access_token(
        process: &dyn Process,
        tenant: Option<&str>,
    ) -> Result<String, AppError> {
        let mut arguments = [
            "account",
            "get-access-token",
            "--resource",
            "499b84ac-1321-427f-aa17-267ca6975798",
            "--query",
            "accessToken",
            "--output",
            "tsv",
        ]
        .map(str::to_owned)
        .to_vec();
        if let Some(tenant) = tenant {
            arguments.extend(["--tenant".to_owned(), tenant.to_owned()]);
        }
        let output = process.execute("az", &arguments, &[]).map_err(|error| {
            crate::error::caused_by(
                ss_ai_runtime::ErrorKind::Authentication,
                "Cannot acquire Azure DevOps OAuth token; run az login".to_owned(),
                error,
            )
        })?;
        // Authentication output is secret, including unsuccessful command output.
        if !output.success {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Authentication,
                "Azure DevOps token acquisition failed; run az login and check --tenant",
            ));
        }
        let token = String::from_utf8(output.stdout).map_err(|error| {
            crate::error::caused_by(
                ss_ai_runtime::ErrorKind::Authentication,
                "Azure token is not UTF-8".to_owned(),
                error,
            )
        })?;
        let token = token.trim();
        if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Authentication,
                "Azure DevOps token acquisition produced an invalid token",
            ));
        }
        Ok(token.to_owned())
    }

    /// Runs an ADO request and exposes continuation only to explicit paging callers.
    pub(crate) fn ado(
        &mut self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        query: &[(&str, String)],
        version: &str,
    ) -> Result<Page, AppError> {
        self.ado_request(path, method, body, query, version, RequestPolicy::Standard)
    }

    /// Sends a JSON Patch write, retrying only explicit rate-limit refusals.
    pub(crate) fn ado_json_patch(
        &mut self,
        path: &str,
        method: &str,
        body: &Value,
        query: &[(&str, String)],
        version: &str,
    ) -> Result<Page, AppError> {
        if self.platform != Platform::AzureDevOps || !matches!(method, "POST" | "PATCH") {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid Azure DevOps JSON Patch request",
            ));
        }
        self.ado_request_kind(
            path,
            method,
            Some(body),
            query,
            version,
            AdoRequestKind::JsonPatch,
        )
    }

    /// Keeps ordinary transport recovery separate from freshness-bound publication.
    fn ado_request(
        &mut self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        query: &[(&str, String)],
        version: &str,
        policy: RequestPolicy,
    ) -> Result<Page, AppError> {
        self.ado_request_kind(
            path,
            method,
            body,
            query,
            version,
            AdoRequestKind::Json { policy },
        )
    }

    /// Performs a request with an explicit body encoding and recovery policy.
    fn ado_request_kind(
        &mut self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        query: &[(&str, String)],
        version: &str,
        kind: AdoRequestKind,
    ) -> Result<Page, AppError> {
        let policy = match kind {
            AdoRequestKind::Json { policy } => policy,
            AdoRequestKind::JsonPatch => RequestPolicy::Standard,
        };
        let body = body.map(serde_json::to_vec).transpose()?;
        let response = self.ado_response(path, method, body.as_deref(), query, version, kind)?;
        let read = method == "GET";
        if policy == RequestPolicy::ApprovalOnce {
            let text = String::from_utf8_lossy(&response.body);
            if response
                .headers
                .get("content-type")
                .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
                || text.trim_start().starts_with('<')
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    "Azure DevOps returned a sign-in document; authenticate with the collection's tenant",
                ));
            }
            return Ok(Page {
                payload: Value::Null,
                continuation: None,
            });
        }
        let text = String::from_utf8(response.body).map_err(|error| {
            crate::error::caused_by(
                if read {
                    ss_ai_runtime::ErrorKind::Service
                } else {
                    ss_ai_runtime::ErrorKind::AmbiguousWrite
                },
                "Azure DevOps output is not UTF-8".to_owned(),
                error,
            )
        })?;
        if response
            .headers
            .get("content-type")
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
            || text.trim_start().starts_with('<')
        {
            return Err(fail(
                if read {
                    ss_ai_runtime::ErrorKind::Authentication
                } else {
                    ss_ai_runtime::ErrorKind::AmbiguousWrite
                },
                "Azure DevOps returned a sign-in document; authenticate with the collection's tenant",
            ));
        }
        let payload = if text.trim().is_empty() && method == "DELETE" {
            Value::Null
        } else {
            serde_json::from_str(&text).map_err(|error| {
                crate::error::caused_by(
                    if read {
                        ss_ai_runtime::ErrorKind::Service
                    } else {
                        ss_ai_runtime::ErrorKind::AmbiguousWrite
                    },
                    "Azure DevOps returned invalid JSON".to_owned(),
                    error,
                )
            })?
        };
        let continuation = response
            .headers
            .get("x-ms-continuationtoken")
            .filter(|value| !value.trim().is_empty())
            .cloned();
        Ok(Page {
            payload,
            continuation,
        })
    }

    /// Applies the same authentication and replay decisions to all ADO bytes.
    fn ado_response(
        &mut self,
        path: &str,
        method: &str,
        body: Option<&[u8]>,
        query: &[(&str, String)],
        version: &str,
        kind: AdoRequestKind,
    ) -> Result<HttpResponse, AppError> {
        let collection = self.collection.as_deref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Azure DevOps requires a collection URL",
            )
        })?;
        let mut query = query.to_vec();
        query.sort_by(|left, right| left.0.cmp(right.0));
        let mut parts: Vec<_> = query
            .iter()
            .map(|(name, value)| format!("{}={}", escape(name), escape(value)))
            .collect();
        parts.push(format!("api-version={}", escape(version)));
        let url = format!(
            "{}/{}?{}",
            collection.trim_end_matches('/'),
            path.trim_start_matches('/'),
            parts.join("&")
        );
        let read = method == "GET";
        let policy = match kind {
            AdoRequestKind::Json { policy } => policy,
            AdoRequestKind::JsonPatch => RequestPolicy::Standard,
        };
        let mut transient_attempt = 0_u32;
        let mut rate_attempt = 0_u32;
        let mut refreshed = false;
        loop {
            let token = self.access_token()?.to_owned();
            let response = match kind {
                AdoRequestKind::Json { .. } => self.http.send(method, &url, &token, body),
                AdoRequestKind::JsonPatch => self.http.send_json_patch(method, &url, &token, body),
            };
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    if read && transient_attempt < 4 && error.is_retryable() {
                        self.clock.wait(ado_delay(None, transient_attempt, false))?;
                        transient_attempt = transient_attempt.saturating_add(1);
                        continue;
                    }
                    return Err(crate::error::caused_by(
                        if read {
                            ss_ai_runtime::ErrorKind::Service
                        } else {
                            ss_ai_runtime::ErrorKind::AmbiguousWrite
                        },
                        "Azure DevOps transport failed".to_owned(),
                        error,
                    )
                    .into());
                }
            };
            if response.status == 429 {
                if policy != RequestPolicy::Standard {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::RateLimited,
                        "ADO publication was rate limited; write not replayed",
                    ));
                }
                let delay = ado_delay(response.headers.get("retry-after"), rate_attempt, true);
                rate_attempt = rate_attempt.saturating_add(1);
                eprintln!(
                    "Azure DevOps rate-limit refusal; waiting {} ms before retrying",
                    delay.as_millis()
                );
                if let Err(error) = self.clock.wait(delay) {
                    if read {
                        return Err(error);
                    }
                    // The service refused the last write and no retry started.
                    return Err(crate::error::caused_by(
                        ss_ai_runtime::ErrorKind::RateLimited,
                        "Azure DevOps rate-limit wait was interrupted",
                        error.into_std_error(),
                    )
                    .into());
                }
                continue;
            }
            if response.status == 401 && read && !refreshed {
                self.token = None;
                refreshed = true;
                continue;
            }
            if read && response.status >= 500 && transient_attempt < 4 {
                self.clock.wait(ado_delay(
                    response.headers.get("retry-after"),
                    transient_attempt,
                    false,
                ))?;
                transient_attempt = transient_attempt.saturating_add(1);
                continue;
            }
            if !(200..300).contains(&response.status) {
                let text = String::from_utf8(response.body).map_err(|error| {
                    crate::error::caused_by(
                        if read {
                            ss_ai_runtime::ErrorKind::Service
                        } else {
                            ss_ai_runtime::ErrorKind::AmbiguousWrite
                        },
                        "Azure DevOps output is not UTF-8".to_owned(),
                        error,
                    )
                })?;
                let kind = match response.status {
                    401 => ss_ai_runtime::ErrorKind::Authentication,
                    400..500 => ss_ai_runtime::ErrorKind::PermissionDenied,
                    _ if read => ss_ai_runtime::ErrorKind::Service,
                    _ => ss_ai_runtime::ErrorKind::AmbiguousWrite,
                };
                return Err(fail(
                    kind,
                    format!(
                        "Azure DevOps HTTP {}: {}",
                        response.status,
                        diagnostic(&text.replace(&token, "<redacted>"))
                    ),
                ));
            }
            return Ok(response);
        }
    }
}

/// Selects which additional response evidence a GitHub caller requires.
#[derive(Clone, Copy)]
enum GithubResponseMode<'a> {
    /// Preserve the ordinary request classification.
    Standard,
    /// GraphQL mutations are writes even though their endpoint also serves reads.
    Mutation { field: &'a str },
    /// Recognize an explicit not-found response for optional reads.
    OptionalNotFound,
    /// Retry an ordinary write only after an established HTTP refusal.
    RefusalRetryWrite,
}

/// Selects decoding and refusal replay without changing the existing JSON policy.
#[derive(Clone, Copy)]
enum AdoRequestKind {
    /// JSON requests select the replay policy for an explicit refusal.
    Json { policy: RequestPolicy },
    /// JSON Patch writes retry explicit rate-limit refusals.
    JsonPatch,
}

/// ADO paging callers explicitly consume continuation; others reject truncation.
pub(crate) struct Page {
    /// JSON evidence from this response, not an implicitly complete collection.
    pub(crate) payload: Value,
    /// Next-page token that the caller must consume or explicitly reject.
    pub(crate) continuation: Option<String>,
}

/// Recognizes status evidence without mistaking arbitrary body numbers for codes.
///
/// Protocol patterns are independent of responses and compile once for all requests.
static HTTP_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)\bHTTP(?:/[0-9.]+)?\s+([0-9]{3})\b").expect("HTTP status pattern")
});
/// Extracts service-provided recovery intervals before fallback backoff is used.
static RETRY_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i-u)retry[-_]after"?\s*[:=]\s*"?([0-9]+)"#).expect("retry header pattern")
});
/// Extracts the quota-reset instant for clock-relative recovery waits.
static RATE_RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i-u)x-ratelimit-reset"?\s*[:=]\s*"?([0-9]+)"#).expect("rate reset pattern")
});
/// Distinguishes exhausted quota from incidental reset headers on other failures.
static RATE_REMAINING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i-u)x-ratelimit-remaining"?\s*[:=]\s*"?([0-9]+)"#)
        .expect("rate remaining pattern")
});
/// Redacts credential-shaped material before provider diagnostics reach the CLI.
static CREDENTIALS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        r"(?i-u:authorization)[ \t]*:[^\r\n]*",
        r"(?i-u:\bbearer)[ \t]+[^ \t\r\n]+",
        r"(?i-u)\bgh[pousr]_[A-Za-z0-9_]{8,}",
    ]
    .map(|pattern| Regex::new(pattern).expect("fixed credential pattern"))
});

/// Validates complete list evidence instead of silently coercing malformed shapes.
pub(crate) fn ado_items(payload: &Value) -> Result<Vec<Value>, AppError> {
    let items = array(field(payload, "value")?)?;
    if let Some(count) = payload.get("count") {
        let count = count
            .as_u64()
            .or_else(|| {
                let value = count.as_str()?;
                value.parse().ok()
            })
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Invalid Azure DevOps list count",
                )
            })?;
        if usize::try_from(count).ok() != Some(items.len()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Azure DevOps list count does not match its items",
            ));
        }
    }
    Ok(items.to_vec())
}

/// Separates `gh --include` evidence while retaining bare slurped JSON unchanged.
fn split_headers(output: &str) -> (&str, &str) {
    if output.starts_with("HTTP/") {
        if let Some((header, body)) = output.split_once("\r\n\r\n") {
            return (header, body);
        }
        if let Some((header, body)) = output.split_once("\n\n") {
            return (header, body);
        }
    }
    ("", output)
}

/// Reads only the HTTP status line supplied by `gh --include`.
fn response_status(headers: &str) -> Option<u16> {
    let mut parts = headers.lines().next()?.split_whitespace();
    let version = parts.next()?;
    if !matches!(
        version,
        "HTTP/1.0" | "HTTP/1.1" | "HTTP/2" | "HTTP/2.0" | "HTTP/3" | "HTTP/3.0"
    ) {
        return None;
    }
    let status = parts.next()?;
    if status.len() != 3 || !status.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    status.parse().ok()
}

/// Identifies transport and server failures eligible for bounded read retries.
fn github_transient(value: &str) -> bool {
    if [500, 502, 503, 504]
        .iter()
        .any(|status| http_status(value, *status))
    {
        return true;
    }
    let value = value.to_ascii_lowercase();
    [
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        "connection reset",
        "connection refused",
        "i/o timeout",
        "tls handshake",
        "unexpected eof",
        "server error",
    ]
    .iter()
    .any(|pattern| value.contains(pattern))
}

/// Recognizes provider throttling language as evidence of an explicit refusal.
fn rate_message(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    [
        "rate limit",
        "ratelimit",
        "abuse detection",
        "http 429",
        "too many requests",
        "was submitted too quickly",
        "wait a few minutes before you try again",
    ]
    .iter()
    .any(|pattern| value.contains(pattern))
}

/// Recognizes a GraphQL mutation envelope that proves no write was accepted.
fn github_graphql_mutation_refusal(
    response: &Value,
    mutation_field: &str,
    status: Option<u16>,
    stderr: &str,
) -> bool {
    if !matches!(status, Some(200 | 403 | 429)) {
        return false;
    }
    let Some(response) = response.as_object() else {
        return false;
    };
    if response.get("id").is_some_and(|id| !id.is_null()) {
        return false;
    }
    if response
        .get("message")
        .filter(|message| !message.is_null())
        .is_some_and(|message| {
            message.as_str().is_none_or(|message| {
                !rate_message(message) || conflicting_refusal_message(message)
            })
        })
    {
        return false;
    }
    match response.get("data") {
        None | Some(Value::Null) => {}
        Some(Value::Object(data)) => {
            if data.len() != 1
                || data
                    .get(mutation_field)
                    .is_none_or(|mutation| !mutation.is_null())
            {
                return false;
            }
        }
        Some(_) => return false,
    }
    let Some(errors) = response.get("errors").and_then(Value::as_array) else {
        return false;
    };
    if errors.is_empty()
        || errors.iter().any(|error| {
            let Some(error) = error.as_object() else {
                return true;
            };
            if error.get("path").is_some_and(|path| {
                path.as_array().is_none_or(|path| {
                    path.len() != 1 || path.first().and_then(Value::as_str) != Some(mutation_field)
                })
            }) {
                return true;
            }
            if error.get("type").is_some_and(|kind| {
                !kind.is_null()
                    && kind
                        .as_str()
                        .is_none_or(|kind| !matches!(kind, "RATE_LIMITED" | "UNPROCESSABLE"))
            }) {
                return true;
            }
            error
                .get("message")
                .and_then(Value::as_str)
                .is_none_or(|message| {
                    !rate_message(message) || conflicting_refusal_message(message)
                })
        })
    {
        return false;
    }
    stderr.trim().is_empty() || rate_message(stderr) && !conflicting_refusal_message(stderr)
}

/// Detects denial diagnostics that conflict with an alleged rate refusal.
fn conflicting_refusal_message(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    [
        "forbidden",
        "permission denied",
        "resource not accessible",
        "not authorized",
        "unauthorized",
    ]
    .iter()
    .any(|pattern| value.contains(pattern))
}

/// Partial write evidence cannot establish that the effect was refused.
fn github_partial_write(response: &Value) -> bool {
    ["data", "id"]
        .iter()
        .any(|key| response.get(*key).is_some_and(|value| !value.is_null()))
        || response.get("errors").is_some_and(|errors| {
            errors.as_array().is_none_or(|errors| {
                errors.iter().any(|error| {
                    let kind = error.get("type");
                    let message = error.get("message");
                    (kind.is_none() && message.is_none())
                        || kind.is_some_and(|kind| kind.as_str() != Some("RATE_LIMITED"))
                        || message.is_some_and(|message| {
                            message.as_str().is_none_or(|message| {
                                !rate_message(message) || conflicting_refusal_message(message)
                            })
                        })
                })
            })
        })
}

/// Requires refusal evidence before allowing a request to use rate-limit recovery.
///
/// Partial GraphQL data is not a pure refusal; mixed errors must not authorize
/// replay through the rate-limit path.
fn github_rate_limit(status: Option<u16>, message: &str, response: Option<&Value>) -> bool {
    let Some(status) = status else {
        return false;
    };
    if status == 429 {
        return true;
    }
    if status != 403 {
        return false;
    }
    if response
        .and_then(|value| value.get("data"))
        .is_some_and(|data| !data.is_null())
    {
        return false;
    }
    if let Some(errors) = response
        .and_then(|value| value.get("errors"))
        .and_then(Value::as_array)
        .filter(|errors| !errors.is_empty())
    {
        return errors.iter().all(|error| {
            error.get("type").and_then(Value::as_str) == Some("RATE_LIMITED")
                || error
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(rate_message)
        });
    }
    rate_message(message)
}

/// Status evidence must not match an unrelated quota, request identifier, or body number.
fn http_status(value: &str, status: u16) -> bool {
    HTTP_STATUS.captures_iter(value).any(|captures| {
        captures
            .get(1)
            .is_some_and(|code| code.as_str().parse::<u16>() == Ok(status))
    })
}

/// Prefers GitHub recovery headers, then applies the appropriate bounded backoff.
///
/// Rate refusals and transient reads have separate budgets; the wall clock
/// converts quota-reset instants to waits without affecting claim timestamps.
fn github_delay(diagnostics: &str, attempt: u32, rate: bool, clock: &dyn Clock) -> Duration {
    // Preserve the review transport's backoff and service-provided recovery rules.
    let base = if rate { 60_000_u64 } else { 1_000 };
    let backoff = base
        .saturating_mul(2_u64.saturating_pow(attempt.min(7)))
        .min(if rate {
            MAX_GITHUB_RATE_LIMIT_DELAY_MILLIS
        } else {
            120_000
        });
    if let Some(delay) = github_server_delay(diagnostics, clock) {
        return delay;
    }
    if !rate {
        let number = |pattern: &Regex| -> Option<u64> {
            pattern.captures(diagnostics)?.get(1)?.as_str().parse().ok()
        };
        if let Some(seconds) = number(&RETRY_AFTER) {
            return Duration::from_millis(seconds.saturating_mul(1000).min(120_000));
        }
        if let Some(epoch) = number(&RATE_RESET) {
            let now = u64::try_from(clock.now().as_millisecond()).unwrap_or_default();
            return Duration::from_millis(
                epoch.saturating_mul(1000).saturating_sub(now).min(120_000),
            );
        }
    }
    Duration::from_millis(backoff)
}

/// Returns only explicit GitHub recovery guidance, not fallback backoff.
fn github_server_delay(diagnostics: &str, clock: &dyn Clock) -> Option<Duration> {
    let number = |pattern: &Regex| -> Option<u64> {
        pattern.captures(diagnostics)?.get(1)?.as_str().parse().ok()
    };
    if let Some(seconds) = number(&RETRY_AFTER).filter(|seconds| *seconds > 0) {
        return Some(Duration::from_secs(seconds));
    }
    if let Some(epoch) = number(&RATE_RESET) {
        let remaining = number(&RATE_REMAINING);
        if remaining.is_none_or(|remaining| remaining == 0) {
            let now = u64::try_from(clock.now().as_millisecond()).unwrap_or_default();
            let delay = epoch.saturating_mul(1000).saturating_sub(now);
            if delay > 0 {
                return Some(Duration::from_millis(delay));
            }
        }
    }
    None
}

/// Selects Azure recovery waits without spending the transient budget on throttling.
fn ado_delay(retry_after: Option<&String>, attempt: u32, rate: bool) -> Duration {
    // Match the existing ADO bounded backoff; explicit throttling does not spend
    // the transient retry budget and can carry a longer service recovery time.
    let max = if rate { 2_147_483_647 } else { 30_000 };
    if let Some(seconds) = retry_after
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
    {
        return Duration::from_millis(seconds.saturating_mul(1000).min(max));
    }
    Duration::from_millis(
        500_u64
            .saturating_mul(2_u64.saturating_pow(attempt.min(6)))
            .min(30_000),
    )
}

/// Scrubs credential-shaped material before bounding any provider diagnostic.
pub(crate) fn diagnostic(value: &str) -> String {
    let mut value = value.to_owned();
    for pattern in CREDENTIALS.iter() {
        value = pattern.replace_all(&value, "<redacted>").into_owned();
    }
    // Keep useful error context without echoing an arbitrarily large response.
    value.chars().take(2000).collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        reason = "Tests use bounded fixtures with explicit expected shapes"
    )]
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, VecDeque};
    use std::io;
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::json;

    use super::{
        Http, HttpBodyKind, HttpError, HttpResponse, NativeHttp, Transport, github_delay,
        github_graphql_mutation_refusal,
    };
    use crate::error::fail;
    use crate::target::{Platform, Target};
    use crate::tracker_target::{TrackerTarget, TrackerTargetInput};
    use crate::{Clock, Process, ProcessOutput, classification};

    /// Captures the selected HTTP boundary alongside request evidence.
    type CapturedCall = (String, String, Vec<u8>, &'static str);

    /// Supplies deterministic token acquisition and scripted HTTP responses.
    struct Fixture {
        replies: RefCell<VecDeque<Result<HttpResponse, HttpError>>>,
        calls: RefCell<Vec<CapturedCall>>,
        tokens: Cell<usize>,
        waits: RefCell<Vec<Duration>>,
    }

    impl Fixture {
        fn new(replies: Vec<Result<HttpResponse, HttpError>>) -> Self {
            Self {
                replies: RefCell::new(replies.into()),
                calls: RefCell::new(Vec::new()),
                tokens: Cell::new(0),
                waits: RefCell::new(Vec::new()),
            }
        }

        fn respond(
            &self,
            method: &str,
            url: &str,
            token: &str,
            body: Option<&[u8]>,
            kind: &'static str,
        ) -> Result<HttpResponse, HttpError> {
            assert_eq!(token, "fixture-token");
            self.calls.borrow_mut().push((
                method.to_owned(),
                url.to_owned(),
                body.unwrap_or_default().to_vec(),
                kind,
            ));
            self.replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected request")
        }
    }

    impl Process for Fixture {
        fn execute(&self, program: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
            assert_eq!(program, "az");
            self.tokens.set(self.tokens.get() + 1);
            Ok(ProcessOutput::new(true, b"fixture-token".to_vec(), vec![]))
        }
    }

    impl Clock for Fixture {
        fn now(&self) -> Timestamp {
            Timestamp::UNIX_EPOCH
        }

        fn wait(&self, duration: Duration) -> Result<(), AppError> {
            // An unexpected replay must fail immediately rather than loop forever.
            assert!(self.waits.borrow().len() < 5);
            self.waits.borrow_mut().push(duration);
            Ok(())
        }
    }

    #[test]
    fn github_rate_limit_guidance_exceeds_the_fallback_cap() {
        let clock = Fixture::new(Vec::new());
        assert_eq!(
            github_delay("Retry-After: 600", 0, true, &clock),
            Duration::from_secs(600)
        );
        assert_eq!(github_delay("", 7, true, &clock), Duration::from_secs(300));
    }

    impl Http for Fixture {
        fn send(
            &self,
            method: &str,
            url: &str,
            token: &str,
            body: Option<&[u8]>,
        ) -> Result<HttpResponse, HttpError> {
            self.respond(method, url, token, body, "json")
        }

        fn send_json_patch(
            &self,
            method: &str,
            url: &str,
            token: &str,
            body: Option<&[u8]>,
        ) -> Result<HttpResponse, HttpError> {
            self.respond(method, url, token, body, "json-patch")
        }

        fn send_binary(
            &self,
            method: &str,
            url: &str,
            token: &str,
            body: Option<&[u8]>,
        ) -> Result<HttpResponse, HttpError> {
            self.respond(method, url, token, body, "binary")
        }
    }

    #[allow(
        clippy::unnecessary_wraps,
        reason = "Scripted replies contain both HTTP responses and transport errors"
    )]
    fn response(status: u16, body: &[u8]) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse::new(status, BTreeMap::new(), body.to_vec()))
    }

    fn target() -> Target {
        Target::repository("https://dev.azure.com/org/project/_git/repo").unwrap()
    }

    #[test]
    fn tracker_constructor_routes_without_a_pull_request() {
        let fixture = Fixture::new(vec![response(200, br#"{"id":7}"#)]);
        let azure = TrackerTarget::resolve(TrackerTargetInput {
            url: Some("https://dev.azure.com/org/project/_workitems"),
            ..Default::default()
        })
        .unwrap();
        let mut transport =
            Transport::new_tracker(&azure, Some("tenant"), &fixture, &fixture, &fixture);
        assert_eq!(transport.platform, Platform::AzureDevOps);
        assert_eq!(
            transport.ado_collection(),
            Some("https://dev.azure.com/org")
        );
        assert_eq!(transport.tenant.as_deref(), Some("tenant"));
        assert_eq!(fixture.tokens.get(), 0);
        assert_eq!(
            transport.request("_apis/resource", "GET", None).unwrap(),
            json!({"id": 7})
        );
        assert_eq!(fixture.tokens.get(), 1);
        assert_eq!(
            fixture.calls.borrow()[0].1,
            "https://dev.azure.com/org/_apis/resource?api-version=7.1"
        );

        let github = TrackerTarget::resolve(TrackerTargetInput {
            url: Some("https://github.com/owner/repo"),
            ..Default::default()
        })
        .unwrap();
        let transport = Transport::new_tracker(&github, None, &fixture, &fixture, &fixture);
        assert_eq!(transport.platform, Platform::GitHub);
        assert_eq!(transport.ado_collection(), None);
        assert_eq!(fixture.tokens.get(), 1);
    }

    #[test]
    fn native_requests_preserve_json_body_and_content_type() {
        let http = NativeHttp::new().unwrap();
        let bytes = b"\0\xff<\x80";
        let request = http
            .request(
                "POST",
                "https://example.test/attachment",
                "token",
                Some(bytes),
                HttpBodyKind::Binary,
            )
            .unwrap();
        assert_eq!(
            request.headers()["content-type"],
            "application/octet-stream"
        );
        assert_eq!(request.headers()["accept"], "application/json");
        assert_eq!(request.body().unwrap().as_bytes().unwrap(), bytes);
        assert_eq!(request.headers()["authorization"], "Bearer token");

        let json = http
            .request(
                "POST",
                "https://example.test/",
                "token",
                Some(b"{}"),
                HttpBodyKind::Json,
            )
            .unwrap();
        assert_eq!(
            json.headers()["content-type"],
            "application/json; charset=utf-8"
        );
        assert_eq!(json.headers()["accept"], "application/json");
        let download = http
            .request(
                "GET",
                "https://example.test/",
                "token",
                None,
                HttpBodyKind::Binary,
            )
            .unwrap();
        assert_eq!(download.headers()["accept"], "application/octet-stream");
        assert!(!download.headers().contains_key("content-type"));
    }

    #[test]
    fn native_json_patch_preserves_method_bytes_and_headers() {
        let http = NativeHttp::new().unwrap();
        let body =
            "[{\"op\":\"add\",\"path\":\"/fields/System.Title\",\"value\":\"ä\"}]".as_bytes();
        let request = http
            .request(
                "PATCH",
                "https://example.test/workitem",
                "token",
                Some(body),
                HttpBodyKind::JsonPatch,
            )
            .unwrap();
        assert_eq!(request.method(), "PATCH");
        assert_eq!(
            request.headers()["content-type"],
            "application/json-patch+json"
        );
        assert_eq!(request.headers()["accept"], "application/json");
        assert!(request.headers()["authorization"].is_sensitive());
        assert_eq!(
            request.headers()["authorization"].to_str().unwrap(),
            format!("Bearer {}", "token")
        );
        assert_eq!(request.body().unwrap().as_bytes().unwrap(), body);
    }

    #[test]
    fn json_patch_uses_injected_boundary_for_post_and_patch() {
        let fixture = Fixture::new(vec![
            response(200, br#"{"id":7}"#),
            response(200, br#"{"id":7}"#),
        ]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let body = json!([{"op": "add", "path": "/fields/System.Title", "value": "ä"}]);
        let result = transport
            .ado_json_patch("_apis/wit/workitems/7", "POST", &body, &[], "7.2-preview.3")
            .unwrap();
        assert_eq!(result.payload, json!({"id": 7}));
        assert!(result.continuation.is_none());
        transport
            .ado_json_patch(
                "_apis/wit/workitems/7",
                "PATCH",
                &body,
                &[],
                "7.2-preview.3",
            )
            .unwrap();
        assert_eq!(fixture.tokens.get(), 1);
        assert!(fixture.waits.borrow().is_empty());
        let calls = fixture.calls.borrow();
        assert_eq!(calls.len(), 2);
        for (call, method) in calls.iter().zip(["POST", "PATCH"]) {
            assert_eq!(call.0, method);
            assert_eq!(
                call.1,
                "https://dev.azure.com/org/_apis/wit/workitems/7?api-version=7.2-preview.3"
            );
            assert_eq!(call.2, serde_json::to_vec(&body).unwrap());
            assert_eq!(call.3, "json-patch");
        }
    }

    #[test]
    fn json_patch_writes_do_not_replay_ambiguous_failures_or_refresh_authentication() {
        let fixture = Fixture::new(vec![
            response(401, b"expired"),
            response(503, b"unavailable"),
            Err(HttpError::from(fail(
                ss_ai_runtime::ErrorKind::Service,
                "connection failed",
            ))),
            response(200, b"not-json"),
            response(200, b"<sign-in"),
        ]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let body = json!([]);
        for expected in [
            ss_ai_runtime::ErrorKind::Authentication,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
        ] {
            let error = transport
                .ado_json_patch("resource", "PATCH", &body, &[], "7.1")
                .err()
                .unwrap();
            assert_eq!(classification(&error), expected);
        }
        assert_eq!(fixture.calls.borrow().len(), 5);
        assert_eq!(fixture.tokens.get(), 1);
        assert!(fixture.waits.borrow().is_empty());
    }

    #[test]
    fn http_error_retryability_controls_read_replay_but_never_write_replay() {
        let read_fixture = Fixture::new(vec![
            Err(HttpError::retryable(io::Error::other("first failure"))),
            Err(HttpError::retryable(io::Error::other("second failure"))),
            response(200, br#"{"id":7}"#),
        ]);
        let target = target();
        let mut read_transport =
            Transport::new(&target, None, &read_fixture, &read_fixture, &read_fixture);
        let page = read_transport
            .ado("resource", "GET", None, &[], "7.1")
            .unwrap();
        assert_eq!(page.payload, json!({"id": 7}));
        assert_eq!(read_fixture.calls.borrow().len(), 3);
        assert_eq!(read_fixture.waits.borrow().len(), 2);

        let write_fixture = Fixture::new(vec![Err(HttpError::retryable(io::Error::other(
            "write failure",
        )))]);
        let mut write_transport = Transport::new(
            &target,
            None,
            &write_fixture,
            &write_fixture,
            &write_fixture,
        );
        let error = write_transport
            .ado("resource", "POST", Some(&json!({})), &[], "7.1")
            .err()
            .unwrap();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(write_fixture.calls.borrow().len(), 1);
        assert!(write_fixture.waits.borrow().is_empty());
    }

    #[test]
    fn json_patch_create_retries_explicit_refusals_with_recovery_delays() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".to_owned(), "3".to_owned());
        let fixture = Fixture::new(vec![
            Ok(HttpResponse::new(429, headers, b"limited".to_vec())),
            response(429, b"limited"),
            response(201, br#"{"id":7}"#),
        ]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let body = json!([{"op": "add", "path": "/fields/System.Title", "value": "Title"}]);
        let page = transport
            .ado_json_patch("workitems", "POST", &body, &[], "7.2-preview.3")
            .unwrap();
        assert_eq!(page.payload, json!({"id": 7}));
        assert_eq!(fixture.tokens.get(), 1);
        assert_eq!(
            fixture.waits.borrow().as_slice(),
            [Duration::from_secs(3), Duration::from_secs(1)]
        );
        let calls = fixture.calls.borrow();
        assert_eq!(calls.len(), 3);
        for call in &*calls {
            assert_eq!(call.0, "POST");
            assert_eq!(call.2, serde_json::to_vec(&body).unwrap());
            assert_eq!(call.3, "json-patch");
        }
    }

    #[test]
    fn json_patch_refusal_does_not_authorize_replaying_a_later_ambiguous_write() {
        let fixture = Fixture::new(vec![
            response(429, b"limited"),
            response(503, b"unavailable"),
        ]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let error = transport
            .ado_json_patch("workitems", "POST", &json!([]), &[], "7.1")
            .err()
            .unwrap();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(fixture.waits.borrow().len(), 1);
        assert_eq!(fixture.calls.borrow().len(), 2);
    }

    #[test]
    fn json_patch_rejects_non_write_methods_before_authentication() {
        let fixture = Fixture::new(vec![]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let error = transport
            .ado_json_patch("resource", "GET", &json!([]), &[], "7.1")
            .err()
            .unwrap();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert_eq!(fixture.tokens.get(), 0);
        assert!(fixture.calls.borrow().is_empty());
    }

    #[test]
    fn json_read_rejects_signin_document_with_misleading_media_type() {
        let fixture = Fixture::new(vec![Ok(HttpResponse::new(
            203,
            BTreeMap::from([("content-type".into(), "application/octet-stream".into())]),
            b"  <!DOCTYPE html><html><body>Sign in</body></html>".to_vec(),
        ))]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let error = transport.request("resource", "GET", None).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::Authentication
        );
        assert_eq!(fixture.calls.borrow().len(), 1);
        assert_eq!(fixture.waits.borrow().len(), 0);
    }

    #[test]
    fn overview_json_writes_retry_rate_limits_but_single_attempt_writes_do_not() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".to_owned(), "7".to_owned());
        let fixture = Fixture::new(vec![
            Ok(HttpResponse::new(429, headers, b"limited".to_vec())),
            response(201, b"{}"),
        ]);
        let target = target();
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        assert_eq!(
            transport
                .ado_write_with_rate_limit_retries("threads", "POST", &json!({"body":"overview"}))
                .unwrap(),
            json!({})
        );
        assert_eq!(fixture.calls.borrow().len(), 2);
        assert_eq!(fixture.waits.borrow().as_slice(), [Duration::from_secs(7)]);

        let fixture = Fixture::new(vec![response(429, b"limited")]);
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let error = transport
            .ado_write_once("threads", "POST", &json!({"body":"renewal"}))
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::RateLimited
        );
        assert_eq!(fixture.calls.borrow().len(), 1);
        assert!(fixture.waits.borrow().is_empty());
    }

    #[test]
    fn existing_http_implementations_do_not_accidentally_send_binary_as_json() {
        struct JsonOnly;
        impl Http for JsonOnly {
            fn send(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: Option<&[u8]>,
            ) -> Result<HttpResponse, HttpError> {
                panic!("binary requests must not use the JSON boundary")
            }
        }
        JsonOnly
            .send_binary("POST", "https://example.test/", "token", Some(b"\xff"))
            .unwrap_err();
        JsonOnly
            .send_json_patch("PATCH", "https://example.test/", "token", Some(b"[]"))
            .unwrap_err();
    }

    #[test]
    fn github_standard_writes_retry_rate_refusals_but_one_shot_writes_do_not() {
        struct GithubProcess {
            replies: RefCell<VecDeque<ProcessOutput>>,
            calls: Cell<usize>,
        }

        impl Process for GithubProcess {
            fn execute(
                &self,
                program: &str,
                arguments: &[String],
                _: &[u8],
            ) -> io::Result<ProcessOutput> {
                assert_eq!(program, "gh");
                assert!(arguments.iter().any(|argument| argument == "--include"));
                self.calls.set(self.calls.get() + 1);
                Ok(self
                    .replies
                    .borrow_mut()
                    .pop_front()
                    .expect("unexpected request"))
            }
        }

        let process = GithubProcess {
            replies: RefCell::new(VecDeque::from([
                ProcessOutput::new(false, b"HTTP/2 429\n\n{}".to_vec(), vec![]),
                ProcessOutput::new(true, br#"{"id":"abc"}"#.to_vec(), vec![]),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"message":"API rate limit exceeded"}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(true, br#"{"id":"def"}"#.to_vec(), vec![]),
                ProcessOutput::new(false, b"HTTP/2 429\n\n{}".to_vec(), vec![]),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 500

{"errors":[{"message":"API rate limit exceeded"}]}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"{"errors":[{"type":"RATE_LIMITED"}]}"#.to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"message":"Resource not accessible by integration"}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    b"HTTP/2 422\n\n{\"message\":\"Validation Failed\"}".to_vec(),
                    vec![],
                ),
            ])),
            calls: Cell::new(0),
        };
        let fixture = Fixture::new(vec![]);
        let target = Target::repository("https://github.com/org/repo").unwrap();
        let mut transport = Transport::new(&target, None, &process, &fixture, &fixture);
        assert_eq!(
            transport
                .request("gists", "POST", Some(&json!({})))
                .unwrap(),
            json!({"id":"abc"})
        );
        assert_eq!(
            transport
                .request("gists", "POST", Some(&json!({})))
                .unwrap(),
            json!({"id":"def"})
        );
        assert_eq!(fixture.waits.borrow().len(), 2);
        let error = transport
            .github_write_once("gists", &json!({}))
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::RateLimited
        );
        assert_eq!(process.calls.get(), 5);
        assert_eq!(fixture.waits.borrow().len(), 2);
        for (expected_status, expected_classification) in [
            ("HTTP/2 500", ss_ai_runtime::ErrorKind::AmbiguousWrite),
            ("missing status", ss_ai_runtime::ErrorKind::AmbiguousWrite),
            ("HTTP/2 403", ss_ai_runtime::ErrorKind::PermissionDenied),
        ] {
            let error = transport
                .request("gists", "POST", Some(&json!({})))
                .unwrap_err();
            assert_eq!(
                classification(&error),
                expected_classification,
                "{expected_status}"
            );
        }
        assert_eq!(process.calls.get(), 8);
        assert_eq!(fixture.waits.borrow().len(), 2);
        let error = transport
            .graphql_mutation("mutation { test }", &json!({}), "test")
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::ValidationRefusal
        );
        assert_eq!(process.calls.get(), 9);
    }

    #[test]
    fn github_approval_accepts_acknowledgement_without_parsing_or_replaying() {
        struct ApprovalProcess {
            response: RefCell<Option<ProcessOutput>>,
            calls: Cell<usize>,
        }

        impl Process for ApprovalProcess {
            fn execute(&self, program: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                assert_eq!(program, "gh");
                self.calls.set(self.calls.get() + 1);
                Ok(self.response.borrow_mut().take().expect("single request"))
            }
        }

        let process = ApprovalProcess {
            response: RefCell::new(Some(ProcessOutput::new(true, b"not JSON".to_vec(), vec![]))),
            calls: Cell::new(0),
        };
        let fixture = Fixture::new(vec![]);
        let target = Target::pull_request("https://github.com/org/repo/pull/42", None).unwrap();
        let transport = Transport::new(&target, None, &process, &fixture, &fixture);
        transport
            .github_approve_once("repos/org/repo/pulls/42/reviews", &json!({}))
            .unwrap();
        assert_eq!(process.calls.get(), 1);
    }

    #[test]
    fn provider_approvals_accept_status_acknowledgements_but_reject_refusals() {
        let target = target();
        for body in [&b""[..], &b"not JSON"[..], &b"\xff"[..]] {
            let fixture = Fixture::new(vec![response(200, body)]);
            let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
            transport
                .ado_approve_once("reviewers/1", &json!({"vote":10}))
                .unwrap();
            assert_eq!(fixture.calls.borrow().len(), 1);
            assert!(fixture.waits.borrow().is_empty());
        }

        let fixture = Fixture::new(vec![response(429, b"limited")]);
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let error = transport
            .ado_approve_once("reviewers/1", &json!({"vote":10}))
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::RateLimited
        );
        assert_eq!(fixture.calls.borrow().len(), 1);
        assert!(fixture.waits.borrow().is_empty());

        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "text/html".to_owned());
        let fixture = Fixture::new(vec![Ok(HttpResponse::new(
            200,
            headers,
            b"sign in".to_vec(),
        ))]);
        let mut transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        let error = transport
            .ado_approve_once("reviewers/1", &json!({"vote":10}))
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(fixture.calls.borrow().len(), 1);
        assert!(fixture.waits.borrow().is_empty());
    }

    #[test]
    fn github_write_retry_requires_failed_response_and_actual_refusal_status() {
        struct GithubProcess {
            replies: RefCell<VecDeque<ProcessOutput>>,
            calls: Cell<usize>,
        }

        impl Process for GithubProcess {
            fn execute(
                &self,
                program: &str,
                arguments: &[String],
                _: &[u8],
            ) -> io::Result<ProcessOutput> {
                assert_eq!(program, "gh");
                assert!(arguments.iter().any(|argument| argument == "--include"));
                self.calls.set(self.calls.get() + 1);
                Ok(self
                    .replies
                    .borrow_mut()
                    .pop_front()
                    .expect("unexpected request"))
            }
        }

        let process = GithubProcess {
            replies: RefCell::new(VecDeque::from([
                ProcessOutput::new(false, b"{}".to_vec(), b"HTTP 429".to_vec()),
                ProcessOutput::new(
                    false,
                    br#"{"errors":[{"message":"rate limit"}]}"#.to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"id":"accepted""#
                        .to_vec(),
                    b"rate limit".to_vec(),
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 429

{"id":"accepted""#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 429

{"data":{"created":true}}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"message":"rate limit","id":123}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 429

{"errors":[{"type":"RATE_LIMITED"},{"message":"other failure"}]}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(true, b"HTTP/2 429\n\n{}".to_vec(), vec![]),
                ProcessOutput::new(
                    false,
                    b"HTTP/2 403\n\n{\"message\":\"forbidden\"}".to_vec(),
                    vec![],
                ),
                ProcessOutput::new(false, b"HTTP/2 429\n\n{}".to_vec(), vec![]),
                ProcessOutput::new(false, vec![], b"connection reset".to_vec()),
                ProcessOutput::new(false, b"HTTP/2 429\n\n".to_vec(), vec![]),
                ProcessOutput::new(true, b"HTTP/2 200\n\n{}".to_vec(), vec![]),
            ])),
            calls: Cell::new(0),
        };
        let fixture = Fixture::new(vec![]);
        let target = Target::repository("https://github.com/org/repo").unwrap();
        let transport = Transport::new(&target, None, &process, &fixture, &fixture);
        for expected in [
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
        ] {
            let error = transport
                .github_write_retrying_refusals("gists", &json!({}))
                .unwrap_err();
            assert_eq!(classification(&error), expected);
        }
        assert_eq!(
            transport
                .github_write_retrying_refusals("gists", &json!({}))
                .unwrap(),
            json!({})
        );
        assert_eq!(
            classification(
                &transport
                    .github_write_retrying_refusals("gists", &json!({}))
                    .unwrap_err()
            ),
            ss_ai_runtime::ErrorKind::PermissionDenied
        );
        let error = transport
            .github_write_retrying_refusals("gists", &json!({}))
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(
            transport
                .github_write_retrying_refusals("gists", &json!({}))
                .unwrap(),
            json!({})
        );
        assert_eq!(process.calls.get(), 13);
        assert_eq!(fixture.waits.borrow().len(), 2);
        assert!(process.replies.borrow().is_empty());
    }

    #[test]
    fn overview_write_retries_only_uncontradicted_refusals() {
        /// A single response exposes any unintended replay immediately.
        struct Reply {
            output: RefCell<Option<ProcessOutput>>,
            calls: Cell<usize>,
        }

        impl Process for Reply {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                self.calls.set(self.calls.get() + 1);
                Ok(self.output.borrow_mut().take().expect("unexpected replay"))
            }
        }

        let target = Target::repository("https://github.com/org/repo").unwrap();
        for (status, body, stderr) in [
            (403, r#"{"message":"forbidden"}"#, "rate limit"),
            (403, "{}", "rate limit"),
            (403, "", "rate limit"),
            (403, r#"{"message":"rate limit"}"#, "forbidden"),
            (403, r#"{"message":"rate limit"}"#, "forbidden (HTTP 429)"),
            (
                403,
                r#"{"message":"permission denied, not rate limit"}"#,
                "",
            ),
            (429, r#"{"message":"forbidden"}"#, ""),
            (
                429,
                r#"{"errors":[{"message":"permission denied, not rate limit"}]}"#,
                "",
            ),
            (429, "", "forbidden"),
            (429, "[]", ""),
            (429, r#"{"id":"created"}"#, ""),
            (429, r#"{"message":"rate limit""#, ""),
        ] {
            let process = Reply {
                output: RefCell::new(Some(ProcessOutput::new(
                    false,
                    format!("HTTP/2 {status}\n\n{body}").into_bytes(),
                    stderr.as_bytes().to_vec(),
                ))),
                calls: Cell::new(0),
            };
            let clock = Fixture::new(vec![]);
            let transport = Transport::new(&target, None, &process, &clock, &clock);
            let error = transport
                .github_write_retrying_refusals("gists", &json!({}))
                .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "{status} {body}"
            );
            assert_eq!(process.calls.get(), 1);
            assert_eq!(clock.waits.borrow().len(), 0);
        }
    }

    #[test]
    fn renewal_write_does_not_retry_even_a_definite_rate_refusal() {
        /// A single refusal checks that renewal does not repeat without authority.
        struct Refused(Cell<usize>);

        impl Process for Refused {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                assert_eq!(self.0.get(), 0, "unexpected replay");
                self.0.set(1);
                Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2 429\n\n{\"message\":\"rate limit\"}".to_vec(),
                    vec![],
                ))
            }
        }

        let process = Refused(Cell::new(0));
        let clock = Fixture::new(vec![]);
        let target = Target::repository("https://github.com/org/repo").unwrap();
        let transport = Transport::new(&target, None, &process, &clock, &clock);
        let error = transport
            .github_write_once("reviews", &json!({}))
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::RateLimited
        );
        assert_eq!(process.0.get(), 1);
        assert_eq!(clock.waits.borrow().len(), 0);
    }

    #[test]
    fn ado_interrupted_refusal_preserves_write_evidence_and_read_error() {
        struct Interrupted(Cell<usize>);

        impl Clock for Interrupted {
            fn now(&self) -> Timestamp {
                Timestamp::UNIX_EPOCH
            }

            fn wait(&self, _: Duration) -> Result<(), AppError> {
                assert_eq!(self.0.get(), 0, "unexpected wait");
                self.0.set(1);
                Err(io::Error::other("scripted wait interruption").into())
            }
        }

        let target = Target::repository("https://dev.azure.com/org/project/_git/repo").unwrap();
        for mode in ["json-write", "patch-write", "read", "write-once"] {
            let fixture = Fixture::new(vec![Ok(HttpResponse::new(
                429,
                BTreeMap::new(),
                Vec::new(),
            ))]);
            let clock = Interrupted(Cell::new(0));
            let mut transport = Transport::new(&target, None, &fixture, &fixture, &clock);
            let error = match mode {
                "json-write" => transport
                    .request("resource", "POST", Some(&json!({})))
                    .map(|_| ()),
                "patch-write" => transport
                    .ado_json_patch("resource", "PATCH", &json!([]), &[], "7.1")
                    .map(|_| ()),
                "read" => transport.request("resource", "GET", None).map(|_| ()),
                "write-once" => transport
                    .ado_write_once("resource", "POST", &json!({}))
                    .map(|_| ()),
                _ => panic!("unknown mode"),
            }
            .unwrap_err();
            assert_eq!(fixture.calls.borrow().len(), 1, "{mode}");
            if mode == "write-once" {
                assert_eq!(
                    classification(&error),
                    ss_ai_runtime::ErrorKind::RateLimited
                );
                assert_eq!(clock.0.get(), 0);
            } else {
                assert_eq!(clock.0.get(), 1);
                assert_eq!(
                    classification(&error),
                    if mode == "read" {
                        ss_ai_runtime::ErrorKind::Service
                    } else {
                        ss_ai_runtime::ErrorKind::RateLimited
                    },
                    "{mode}"
                );
            }
        }
    }

    #[test]
    fn graphql_mutations_retry_only_established_rate_refusals() {
        struct GithubProcess {
            replies: RefCell<VecDeque<ProcessOutput>>,
            calls: Cell<usize>,
        }

        impl Process for GithubProcess {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                self.calls.set(self.calls.get() + 1);
                Ok(self
                    .replies
                    .borrow_mut()
                    .pop_front()
                    .expect("unexpected request"))
            }
        }

        let process = GithubProcess {
            replies: RefCell::new(VecDeque::from([
                ProcessOutput::new(false, b"HTTP/2 503\n\n{}".to_vec(), vec![]),
                ProcessOutput::new(true, b"HTTP/2 200\n\nnot-json".to_vec(), vec![]),
                ProcessOutput::new(
                    true,
                    b"HTTP/2 200\n\n{\"errors\":[{\"message\":\"invalid anchor\"}]}".to_vec(),
                    vec![],
                ),
                ProcessOutput::new(false, vec![], b"HTTP 403 gh auth login".to_vec()),
                ProcessOutput::new(false, b"HTTP/2 429\n\n".to_vec(), vec![]),
                ProcessOutput::new(
                    true,
                    br#"HTTP/2 200

{"data":{"ok":true}}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"data":null,"errors":[{"type":"RATE_LIMITED","message":"rate limit"}]}"#
                        .to_vec(),
                    vec![],
                ),
                ProcessOutput::new(
                    true,
                    b"HTTP/2 200\n\n{\"data\":{\"ok\":true}}".to_vec(),
                    vec![],
                ),
                ProcessOutput::new(false, b"HTTP/2 429\n\n{}".to_vec(), vec![]),
                ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"data":{"created":{"id":"accepted"}},"errors":[{"type":"RATE_LIMITED"}]}"#
                        .to_vec(),
                    vec![],
                ),
            ])),
            calls: Cell::new(0),
        };
        let fixture = Fixture::new(vec![]);
        let target = Target::repository("https://github.com/org/repo").unwrap();
        let transport = Transport::new(&target, None, &process, &fixture, &fixture);
        for expected_calls in 1..=4 {
            let error = transport
                .graphql_mutation("mutation { test }", &json!({}), "test")
                .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            );
            assert_eq!(process.calls.get(), expected_calls);
        }
        let response = transport
            .graphql_mutation("mutation { test }", &json!({}), "test")
            .unwrap();
        assert_eq!(response["data"]["ok"], true);
        assert_eq!(process.calls.get(), 6);
        assert_eq!(
            transport
                .graphql_mutation("mutation { test }", &json!({}), "test")
                .unwrap()["data"]["ok"],
            true
        );
        assert_eq!(process.calls.get(), 8);
        let error = transport
            .graphql_mutation("mutation { test }", &json!({}), "test")
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(process.calls.get(), 10);
        assert_eq!(fixture.waits.borrow().len(), 3);
        assert!(process.replies.borrow().is_empty());
    }

    #[test]
    fn graphql_partial_or_conflicting_responses_never_authorize_replay() {
        struct SingleResponse {
            output: RefCell<Option<ProcessOutput>>,
            calls: Cell<usize>,
        }

        impl Process for SingleResponse {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                self.calls.set(self.calls.get() + 1);
                Ok(self.output.borrow_mut().take().expect("unexpected replay"))
            }
        }

        let cases = [
            (
                403,
                json!({"data":{"created":{"id":"accepted"}},"errors":[{"type":"RATE_LIMITED","message":"rate limit"}]}),
                "",
            ),
            (
                403,
                json!({"data":{"created":{"id":"accepted"}},"errors":[{"message":"forbidden"}]}),
                "",
            ),
            (
                429,
                json!({"data":{"created":{"id":"accepted"}},"errors":[{"type":"RATE_LIMITED"}]}),
                "",
            ),
            (
                403,
                json!({"data":null,"errors":[{"type":"RATE_LIMITED"},{"message":"other failure"}]}),
                "",
            ),
            (
                429,
                json!({"data":null,"errors":[{"type":"RATE_LIMITED"},{"message":"other failure"}]}),
                "",
            ),
            (
                403,
                json!({"data":null,"errors":[{"type":"RATE_LIMITED","message":"permission denied"}]}),
                "",
            ),
            (429, json!({"errors":"malformed"}), ""),
            (403, json!({"message":"forbidden"}), "rate limit"),
            (401, json!({"data":{"created":{"id":"accepted"}}}), ""),
        ];
        let target = Target::repository("https://github.com/org/repo").unwrap();
        for (status, body, stderr) in cases {
            let process = SingleResponse {
                output: RefCell::new(Some(ProcessOutput::new(
                    false,
                    format!("HTTP/2 {status}\n\n{body}").into_bytes(),
                    stderr.as_bytes().to_vec(),
                ))),
                calls: Cell::new(0),
            };
            let clock = Fixture::new(vec![]);
            let transport = Transport::new(&target, None, &process, &clock, &clock);
            let error = transport
                .graphql_mutation("mutation { test }", &json!({}), "test")
                .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "{status} {body}"
            );
            assert_eq!(process.calls.get(), 1);
            assert_eq!(clock.waits.borrow().len(), 0);
        }
        for (status, body, stderr) in [
            (403, r#"{"data":{"created":{"id":"accepted"}"#, "rate limit"),
            (403, r#"{"data":{"created":{"id":"accepted"}"#, "forbidden"),
            (429, r#"{"data":{"created":{"id":"accepted"}"#, ""),
            (403, "", "rate limit"),
        ] {
            let process = SingleResponse {
                output: RefCell::new(Some(ProcessOutput::new(
                    false,
                    format!("HTTP/2 {status}\n\n{body}").into_bytes(),
                    stderr.as_bytes().to_vec(),
                ))),
                calls: Cell::new(0),
            };
            let clock = Fixture::new(vec![]);
            let transport = Transport::new(&target, None, &process, &clock, &clock);
            let error = transport
                .graphql_mutation("mutation { test }", &json!({}), "test")
                .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "{status} {body}"
            );
            assert_eq!(process.calls.get(), 1);
            assert_eq!(clock.waits.borrow().len(), 0);
        }
    }

    #[test]
    fn interrupted_refusal_wait_retains_definite_failure_for_each_write_mode() {
        struct Interrupted {
            calls: Cell<usize>,
            waits: Cell<usize>,
        }

        impl Process for Interrupted {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                assert_eq!(self.calls.get(), 0, "unexpected replay");
                self.calls.set(1);
                Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2 429\n\n{}".to_vec(),
                    vec![],
                ))
            }
        }

        impl Clock for Interrupted {
            fn now(&self) -> Timestamp {
                Timestamp::UNIX_EPOCH
            }

            fn wait(&self, _: Duration) -> Result<(), AppError> {
                assert_eq!(self.waits.get(), 0, "unexpected wait");
                self.waits.set(1);
                Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "scripted interruption",
                ))
            }
        }

        for graphql in [true, false] {
            let process = Interrupted {
                calls: Cell::new(0),
                waits: Cell::new(0),
            };
            let http = Fixture::new(vec![]);
            let target = Target::repository("https://github.com/org/repo").unwrap();
            let transport = Transport::new(&target, None, &process, &http, &process);
            let error = if graphql {
                transport.graphql_mutation("mutation { test }", &json!({}), "test")
            } else {
                transport.github_write_retrying_refusals("gists", &json!({}))
            }
            .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::ExplicitRateLimited
            );
            assert_eq!(process.calls.get(), 1);
            assert_eq!(process.waits.get(), 1);
        }
    }

    #[test]
    fn graphql_mutation_refusal_requires_one_exact_rate_limited_field() {
        let refusal = json!({
            "data":{"createIssue":null},
            "errors":[{
                "path":["createIssue"],
                "type":"UNPROCESSABLE",
                "message":"was submitted too quickly; wait a few minutes before you try again"
            }]
        });
        assert!(github_graphql_mutation_refusal(
            &refusal,
            "createIssue",
            Some(200),
            ""
        ));
        for (response, status, stderr) in [
            (
                json!({"id":"accepted","data":{"createIssue":null},"errors":refusal["errors"]}),
                Some(200),
                "",
            ),
            (
                json!({"message":"resource not accessible by integration","data":null,"errors":refusal["errors"]}),
                Some(403),
                "",
            ),
            (
                json!({"data":{"createIssue":null,"other":null},"errors":refusal["errors"]}),
                Some(403),
                "",
            ),
            (
                json!({"data":{"createIssue":{"id":"accepted"}},"errors":refusal["errors"]}),
                Some(200),
                "",
            ),
            (
                json!({"data":{"createIssue":null},"errors":[{"path":["other"],"type":"RATE_LIMITED","message":"rate limit"}]}),
                Some(403),
                "",
            ),
            (
                json!({"data":{"createIssue":null},"errors":[{"type":"FORBIDDEN","message":"rate limit"}]}),
                Some(403),
                "",
            ),
            (refusal, Some(200), "permission denied"),
        ] {
            assert!(!github_graphql_mutation_refusal(
                &response,
                "createIssue",
                status,
                stderr
            ));
        }
    }

    #[test]
    fn transaction_managed_refusal_records_delay_without_replaying() {
        struct RateRefusal {
            calls: Cell<usize>,
        }
        impl Process for RateRefusal {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                self.calls.set(self.calls.get() + 1);
                Ok(ProcessOutput::new(
                    false,
                    br#"HTTP/2 403
retry-after: 17

{"data":{"addPullRequestReview":null},"errors":[{"path":["addPullRequestReview"],"type":"UNPROCESSABLE","message":"was submitted too quickly"}]}"#
                        .to_vec(),
                    vec![],
                ))
            }
        }

        let process = RateRefusal {
            calls: Cell::new(0),
        };
        let fixture = Fixture::new(vec![]);
        let target = Target::repository("https://github.com/org/repo").unwrap();
        let transport = Transport::new(&target, None, &process, &fixture, &fixture);
        let error = transport
            .graphql_mutation_transaction_managed(
                "mutation { addPullRequestReview }",
                &json!({}),
                "addPullRequestReview",
            )
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::ExplicitRateLimited
        );
        assert_eq!(process.calls.get(), 1);
        assert!(fixture.waits.borrow().is_empty());
        assert_eq!(
            transport.take_github_rate_limit_delay(),
            Some(Duration::from_secs(17))
        );
    }

    #[test]
    fn mutation_pacing_adapts_after_throttling_using_the_injected_clock() {
        let fixture = Fixture::new(vec![]);
        let target = Target::repository("https://github.com/org/repo").unwrap();
        let transport = Transport::new(&target, None, &fixture, &fixture, &fixture);
        transport.pace_github_mutation().unwrap();
        transport.pace_github_mutation().unwrap();
        transport.note_github_throttle();
        transport.pace_github_mutation().unwrap();
        assert_eq!(
            fixture.waits.borrow().as_slice(),
            [Duration::from_secs(2), Duration::from_secs(4)]
        );
    }
}

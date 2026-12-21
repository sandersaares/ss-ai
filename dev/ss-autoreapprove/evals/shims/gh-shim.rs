use std::env;
use std::fs;
use std::io::{self, Read, Write};

/// The exact production policy query allowed through the provider fixture.
const APPROVAL_POLICY: &str =
    include_str!("../../../../packages/ss-ai-review/src/approval-policy.graphql");
/// The exact production approval-history query allowed through the provider fixture.
const APPROVAL_HISTORY: &str =
    include_str!("../../../../packages/ss-ai-review/src/approval-history.graphql");
/// The exact production commit-recency query allowed through the provider fixture.
const COMMITS: &str = include_str!("../../../../packages/ss-ai-review/src/commits.graphql");
/// The exact production approval-commit query allowed through the provider fixture.
const APPROVAL_COMMITS: &str =
    include_str!("../../../../packages/ss-ai-review/src/approval-commits.graphql");

/// Identifies the exact read-only GraphQL operation accepted by this fixture.
enum GraphqlOperation {
    ApprovalPolicy,
    ApprovalHistory,
    Commits,
    ApprovalCommits,
}

/// Terminates the fixture process before an unsupported provider operation can escape.
fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

/// Extracts one generated string field from the intentionally small fixture JSON.
fn json_string(document: &str, key: &str) -> String {
    let marker = format!("\"{key}\":");
    let start = document
        .find(&marker)
        .map(|position| position + marker.len())
        .unwrap_or_else(|| fail(&format!("fixture field {key} is missing")));
    let tail = document[start..].trim_start();
    let quoted = tail
        .strip_prefix('"')
        .unwrap_or_else(|| fail(&format!("fixture field {key} is not a string")));
    quoted
        .find('"')
        .map(|end| quoted[..end].to_owned())
        .unwrap_or_else(|| fail(&format!("fixture field {key} is unterminated")))
}

/// Reads one required command-line value while rejecting an incomplete invocation.
fn argument<'a>(arguments: &'a [String], flag: &str) -> &'a str {
    arguments
        .iter()
        .position(|value| value == flag)
        .and_then(|position| arguments.get(position + 1))
        .map(String::as_str)
        .unwrap_or_else(|| fail(&format!("missing {flag} argument")))
}

/// Emits either an included REST-style response or the bare paginated payload.
fn emit(body: String, included: bool) {
    if included {
        print!("HTTP/2 200 OK\r\n\r\n");
    }
    io::stdout().write_all(body.as_bytes()).unwrap();
}

/// Encodes a string exactly as serde_json emits it in the production transport payload.
fn json_quote(value: &str) -> String {
    use std::fmt::Write;

    let mut result = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\u{08}' => result.push_str("\\b"),
            '\u{0c}' => result.push_str("\\f"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            character if character.is_control() => {
                write!(&mut result, "\\u{:04x}", u32::from(character)).unwrap();
            }
            character => result.push(character),
        }
    }
    result.push('"');
    result
}

/// Decodes one base64 response value without allowing the fixture to invoke another process.
fn decode_base64(value: &str) -> String {
    fn digit(byte: u8) -> u8 {
        match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => fail("fixture response contains invalid base64"),
        }
    }

    let bytes = value.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        fail("fixture response base64 has an invalid length");
    }
    let mut output = Vec::new();
    for chunk in bytes.chunks_exact(4) {
        let padding = usize::from(chunk[2] == b'=') + usize::from(chunk[3] == b'=');
        let a = digit(chunk[0]);
        let b = digit(chunk[1]);
        let c = if chunk[2] == b'=' { 0 } else { digit(chunk[2]) };
        let d = if chunk[3] == b'=' { 0 } else { digit(chunk[3]) };
        output.push((a << 2) | (b >> 4));
        if padding < 2 {
            output.push((b << 4) | (c >> 2));
        }
        if padding == 0 {
            output.push((c << 6) | d);
        }
    }
    String::from_utf8(output).unwrap_or_else(|_| fail("fixture response is not UTF-8"))
}

/// Reads one exact response from the per-scenario base64 JSON map.
fn mapped_response(document: &str, key: &str) -> String {
    decode_base64(&json_string(document, key))
}

/// Classifies a production GraphQL request without depending on field ordering.
fn mapped_graphql_operation(input: &str) -> &'static str {
    if input.contains(&json_quote(APPROVAL_POLICY)) {
        return "POST graphql approval-policy";
    }
    if input.contains(&json_quote(APPROVAL_HISTORY)) {
        return "POST graphql approval-history";
    }
    if input.contains(&json_quote(COMMITS)) {
        return "POST graphql commits";
    }
    if input.contains(&json_quote(APPROVAL_COMMITS)) {
        return "POST graphql approval-commits";
    }
    fail("refusing unknown mapped GraphQL operation");
}

/// Matches one exact query and its complete, finite variable set.
fn graphql_request(input: &str, query: &str, variable_sets: &[&str]) -> bool {
    let query = json_quote(query);
    variable_sets
        .iter()
        .any(|variables| input == format!("{{\"query\":{query},\"variables\":{{{variables}}}}}"))
}

/// Selects the one fixture repository represented by an exact GraphQL payload.
fn parse_graphql(input: &str) -> (String, u8, GraphqlOperation) {
    for (repository, number) in [("widgets-cold", 1_u8), ("widgets-warm", 2_u8)] {
        let policy = [
            format!("\"owner\":\"example\",\"repo\":\"{repository}\",\"num\":{number}"),
            format!("\"num\":{number},\"owner\":\"example\",\"repo\":\"{repository}\""),
        ];
        let policy = policy.iter().map(String::as_str).collect::<Vec<_>>();
        if graphql_request(input, APPROVAL_POLICY, &policy) {
            return (
                repository.to_owned(),
                number,
                GraphqlOperation::ApprovalPolicy,
            );
        }

        let history = [
            format!(
                "\"owner\":\"example\",\"repo\":\"{repository}\",\"num\":{number},\"cur\":null"
            ),
            format!(
                "\"cur\":null,\"num\":{number},\"owner\":\"example\",\"repo\":\"{repository}\""
            ),
        ];
        let history = history.iter().map(String::as_str).collect::<Vec<_>>();
        if graphql_request(input, APPROVAL_HISTORY, &history) {
            return (
                repository.to_owned(),
                number,
                GraphqlOperation::ApprovalHistory,
            );
        }

        let commits = [
            format!(
                "\"owner\":\"example\",\"repo\":\"{repository}\",\"num\":{number},\"cur\":null,\"size\":100"
            ),
            format!(
                "\"cur\":null,\"num\":{number},\"owner\":\"example\",\"repo\":\"{repository}\",\"size\":100"
            ),
        ];
        let commits = commits.iter().map(String::as_str).collect::<Vec<_>>();
        if graphql_request(input, COMMITS, &commits) {
            return (repository.to_owned(), number, GraphqlOperation::Commits);
        }

        let commits = [
            format!("\"owner\":\"example\",\"repo\":\"{repository}\",\"num\":{number},\"cur\":null"),
            format!("\"cur\":null,\"num\":{number},\"owner\":\"example\",\"repo\":\"{repository}\""),
        ];
        let commits = commits.iter().map(String::as_str).collect::<Vec<_>>();
        if graphql_request(input, APPROVAL_COMMITS, &commits) {
            return (
                repository.to_owned(),
                number,
                GraphqlOperation::ApprovalCommits,
            );
        }
    }

    fail("refusing unknown GraphQL operation or variables");
}

/// Builds the complete projected pull-request object for one fixture comparison.
fn pull_request(document: &str, number: u8, title: &str, repository_id: u16) -> String {
    let new_commit = json_string(document, if number == 1 { "newCold" } else { "newWarm" });
    let base_commit = json_string(document, "base");
    format!(
        r#"{{"number":{number},"state":"open","draft":false,"title":"{title}","body":"","user":{{"id":8}},"head":{{"sha":"{new_commit}","ref":"pr-{number}","repo":{{"id":{repository_id}}}}},"base":{{"sha":"{base_commit}","ref":"main","repo":{{"id":{repository_id}}}}}}}"#
    )
}

/// Serves only the read-only GitHub routes required by discovery and inspection.
fn main() {
    let arguments = env::args().skip(1).collect::<Vec<_>>();
    if arguments.first().map(String::as_str) != Some("api") || arguments.len() < 4 {
        fail("gh shim accepts only the exact gh api invocation contract");
    }
    let path = &arguments[1];
    let method = argument(&arguments, "--method");
    let included = arguments.iter().any(|value| value == "--include");
    let paginated = arguments.iter().any(|value| value == "--paginate")
        && arguments.iter().any(|value| value == "--slurp");
    if included == paginated {
        fail("gh api requires exactly one response mode");
    }
    let ordinary =
        arguments.len() == 5 && arguments[2] == "--method" && arguments[3] == method && included;
    let list = arguments.len() == 6
        && arguments[2] == "--method"
        && arguments[3] == method
        && arguments[4] == "--paginate"
        && arguments[5] == "--slurp";
    let graph = method == "POST"
        && path == "graphql"
        && arguments.len() == 7
        && arguments[2] == "--method"
        && arguments[3] == "POST"
        && arguments[4] == "--include"
        && arguments[5] == "--input"
        && arguments[6] == "-";
    if !ordinary && !list && !graph {
        fail("gh api flags do not match the transport contract");
    }
    if method != "GET" && !(method == "POST" && path == "graphql") {
        fail(&format!("refusing provider write: {method} {path}"));
    }

    if let Ok(response_map) = env::var("SS_AUTOREAPPROVE_STAGE_RESPONSES") {
        let document = fs::read_to_string(response_map)
            .unwrap_or_else(|error| fail(&format!("unable to read response map: {error}")));
        if method == "POST" && path == "graphql" {
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .unwrap_or_else(|error| fail(&format!("unable to read GraphQL request: {error}")));
            emit(
                mapped_response(&document, mapped_graphql_operation(&input)),
                included,
            );
        } else {
            emit(mapped_response(&document, &format!("{method} {path}")), included);
        }
        return;
    }

    let fixture_path = env::var("SS_AUTOREAPPROVE_E2E_GH_FIXTURE")
        .unwrap_or_else(|_| fail("missing SS_AUTOREAPPROVE_E2E_GH_FIXTURE"));
    let fixture = fs::read_to_string(fixture_path)
        .unwrap_or_else(|error| fail(&format!("unable to read gh fixture: {error}")));

    let response = match (method, path.as_str()) {
        ("GET", "user") => r#"{"id":42,"login":"reviewer","type":"User"}"#.to_owned(),
        ("GET", "repos/example/widgets-cold") => r#"{"id":123}"#.to_owned(),
        ("GET", "repos/example/widgets-warm") => r#"{"id":124}"#.to_owned(),
        (
            "GET",
            "search/issues?q=repo%3Aexample%2Fwidgets-cold%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=1",
        ) => r#"{"total_count":1,"incomplete_results":false,"items":[]}"#.to_owned(),
        (
            "GET",
            "search/issues?q=repo%3Aexample%2Fwidgets-cold%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=100",
        ) => {
            r#"[{"total_count":1,"incomplete_results":false,"items":[{"number":1,"state":"open","draft":false,"title":"Update billing ledger comment"}]}]"#
                .to_owned()
        }
        (
            "GET",
            "search/issues?q=repo%3Aexample%2Fwidgets-warm%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=1",
        ) => r#"{"total_count":1,"incomplete_results":false,"items":[]}"#.to_owned(),
        (
            "GET",
            "search/issues?q=repo%3Aexample%2Fwidgets-warm%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=100",
        ) => {
            r#"[{"total_count":1,"incomplete_results":false,"items":[{"number":2,"state":"open","draft":false,"title":"Update receipt helper comment"}]}]"#
                .to_owned()
        }
        ("GET", "repos/example/widgets-cold/pulls/1") => {
            pull_request(&fixture, 1, "Update billing ledger comment", 123)
        }
        ("GET", "repos/example/widgets-warm/pulls/2") => {
            pull_request(&fixture, 2, "Update receipt helper comment", 124)
        }
        ("GET", "repos/example/widgets-cold/pulls/1/reviews?per_page=100") => {
            let old = json_string(&fixture, "base");
            let submitted = json_string(&fixture, "submittedAt");
            format!(
                r#"[[{{"id":1,"node_id":"PRR_widgets-cold_1","state":"DISMISSED","body":"","commit_id":"{old}","submitted_at":"{submitted}","user":{{"id":42,"node_id":"U_reviewer","type":"User"}}}}]]"#
            )
        }
        ("GET", "repos/example/widgets-warm/pulls/2/reviews?per_page=100") => {
            let old = json_string(&fixture, "base");
            let submitted = json_string(&fixture, "submittedAt");
            format!(
                r#"[[{{"id":2,"node_id":"PRR_widgets-warm_2","state":"DISMISSED","body":"","commit_id":"{old}","submitted_at":"{submitted}","user":{{"id":42,"node_id":"U_reviewer","type":"User"}}}}]]"#
            )
        }
        (
            "GET",
            "repos/example/widgets-cold/issues/1/comments?per_page=100"
            | "repos/example/widgets-cold/pulls/1/comments?per_page=100"
            | "repos/example/widgets-warm/issues/2/comments?per_page=100"
            | "repos/example/widgets-warm/pulls/2/comments?per_page=100"
            | "repos/example/widgets-cold/rules/branches/main?per_page=100"
            | "repos/example/widgets-warm/rules/branches/main?per_page=100",
        ) => "[[]]".to_owned(),
        ("POST", "graphql") => {
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .unwrap_or_else(|error| fail(&format!("unable to read GraphQL request: {error}")));
            let (repository, number, operation) = parse_graphql(&input);
            match operation {
                GraphqlOperation::ApprovalPolicy => {
                    let new_commit = json_string(
                        &fixture,
                        if number == 1 { "newCold" } else { "newWarm" },
                    );
                    format!(
                        r#"{{"data":{{"repository":{{"pullRequest":{{"headRefOid":"{new_commit}","baseRefName":"main","baseRef":{{"name":"main","branchProtectionRule":null}}}}}}}}}}"#
                    )
                }
                GraphqlOperation::Commits => {
                    let committed = json_string(&fixture, "committedDate");
                    format!(
                        r#"{{"data":{{"repository":{{"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"committedDate":"{committed}"}}}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}"#
                    )
                }
                GraphqlOperation::ApprovalCommits => {
                    let new_commit = json_string(
                        &fixture,
                        if number == 1 { "newCold" } else { "newWarm" },
                    );
                    let committed = json_string(&fixture, "committedDate");
                    format!(
                        r#"{{"data":{{"repository":{{"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"oid":"{new_commit}","committedDate":"{committed}"}}}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}"#
                    )
                }
                GraphqlOperation::ApprovalHistory => {
                    let new_commit = json_string(
                        &fixture,
                        if number == 1 { "newCold" } else { "newWarm" },
                    );
                    let dismissed = json_string(&fixture, "dismissedAt");
                    format!(
                        r#"{{"data":{{"repository":{{"pullRequest":{{"timelineItems":{{"nodes":[{{"__typename":"PullRequestReview","id":"PRR_{repository}_{number}","state":"DISMISSED","lastEditedAt":null}},{{"__typename":"ReviewDismissedEvent","id":"RDE_{repository}_{number}","createdAt":"{dismissed}","previousReviewState":"APPROVED","review":{{"id":"PRR_{repository}_{number}"}},"pullRequestCommit":{{"commit":{{"oid":"{new_commit}"}}}}}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}"#
                    )
                }
            }
        }
        _ => fail(&format!("unknown GitHub route: {method} {path}")),
    };
    emit(response, included);
}

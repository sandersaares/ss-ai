use std::env;
use std::fs;
use std::io::{self, Read, Write};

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

/// Builds the complete projected pull-request object for one fixture comparison.
fn pull_request(
    document: &str,
    _repository: &str,
    number: u8,
    title: &str,
    repository_id: u16,
) -> String {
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
    let ordinary = arguments.len() == 5
        && arguments[2] == "--method"
        && arguments[3] == method
        && included;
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

    let fixture_path = env::var("SS_AUTOREAPPROVE_E2E_GH_FIXTURE")
        .unwrap_or_else(|_| fail("missing SS_AUTOREAPPROVE_E2E_GH_FIXTURE"));
    let fixture = fs::read_to_string(fixture_path)
        .unwrap_or_else(|error| fail(&format!("unable to read gh fixture: {error}")));
    let (repository, number, repository_id) = if path.contains("widgets-cold") {
        ("widgets-cold", 1_u8, 123_u16)
    } else if path.contains("widgets-warm") {
        ("widgets-warm", 2_u8, 124_u16)
    } else {
        ("", 0, 0)
    };

    let response = match (method, path.as_str()) {
        ("GET", "user") => r#"{"id":42,"login":"reviewer","type":"User"}"#.to_owned(),
        ("GET", "repos/example/widgets-cold") => r#"{"id":123}"#.to_owned(),
        ("GET", "repos/example/widgets-warm") => r#"{"id":124}"#.to_owned(),
        ("GET", path)
            if path.starts_with("search/issues?q=repo%3Aexample%2Fwidgets-") =>
        {
            if repository.is_empty() {
                fail("search route names an unknown repository");
            }
            let title = if number == 1 {
                "Update billing ledger comment"
            } else {
                "Update receipt helper comment"
            };
            if path.ends_with("per_page=1") {
                format!(r#"{{"total_count":1,"incomplete_results":false,"items":[]}}"#)
            } else if path.ends_with("per_page=100") {
                format!(
                    r#"[{{"total_count":1,"incomplete_results":false,"items":[{{"number":{number},"state":"open","draft":false,"title":"{title}"}}]}}]"#
                )
            } else {
                fail("unexpected search page size");
            }
        }
        ("GET", path)
            if path == format!("repos/example/{repository}/pulls/{number}") =>
        {
            let title = if number == 1 {
                "Update billing ledger comment"
            } else {
                "Update receipt helper comment"
            };
            pull_request(&fixture, repository, number, title, repository_id)
        }
        ("GET", path)
            if path == format!("repos/example/{repository}/pulls/{number}/reviews?per_page=100") =>
        {
            let old = json_string(&fixture, "base");
            let submitted = json_string(&fixture, "submittedAt");
            format!(
                r#"[[{{"id":{number},"node_id":"PRR_{repository}_{number}","state":"DISMISSED","body":"","commit_id":"{old}","submitted_at":"{submitted}","user":{{"id":42,"node_id":"U_reviewer","type":"User"}}}}]]"#
            )
        }
        ("GET", path)
            if path == format!("repos/example/{repository}/issues/{number}/comments?per_page=100")
                || path
                    == format!("repos/example/{repository}/pulls/{number}/comments?per_page=100")
                || path == "repos/example/widgets-cold/rules/branches/main?per_page=100"
                || path == "repos/example/widgets-warm/rules/branches/main?per_page=100" =>
        {
            "[[]]".to_owned()
        }
        ("POST", "graphql") => {
            if !arguments.iter().any(|value| value == "--input")
                || argument(&arguments, "--input") != "-"
            {
                fail("GraphQL requests require --input -");
            }
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .unwrap_or_else(|error| fail(&format!("unable to read GraphQL request: {error}")));
            if input.contains("mutation") {
                fail("refusing GraphQL mutation");
            }
            let cold = input.contains("widgets-cold");
            let warm = input.contains("widgets-warm");
            if cold == warm {
                fail("GraphQL request must identify exactly one fixture repository");
            }
            let (repo_name, pr_number) = if cold { ("widgets-cold", 1) } else { ("widgets-warm", 2) };
            if input.contains("ApprovalPolicy") {
                let new_commit = json_string(
                    &fixture,
                    if cold { "newCold" } else { "newWarm" },
                );
                format!(
                    r#"{{"data":{{"repository":{{"pullRequest":{{"headRefOid":"{new_commit}","baseRefName":"main","baseRef":{{"name":"main","branchProtectionRule":null}}}}}}}}}}"#
                )
            } else if input.contains("committedDate") {
                let committed = json_string(&fixture, "committedDate");
                format!(
                    r#"{{"data":{{"repository":{{"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"committedDate":"{committed}"}}}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}"#
                )
            } else if input.contains("timelineItems") {
                let new_commit = json_string(
                    &fixture,
                    if cold { "newCold" } else { "newWarm" },
                );
                let dismissed = json_string(&fixture, "dismissedAt");
                format!(
                    r#"{{"data":{{"repository":{{"pullRequest":{{"timelineItems":{{"nodes":[{{"__typename":"PullRequestReview","id":"PRR_{repo_name}_{pr_number}","state":"DISMISSED"}},{{"__typename":"ReviewDismissedEvent","id":"RDE_{repo_name}_{pr_number}","createdAt":"{dismissed}","previousReviewState":"APPROVED","review":{{"id":"PRR_{repo_name}_{pr_number}"}},"pullRequestCommit":{{"commit":{{"oid":"{new_commit}"}}}}}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}"#
                )
            } else {
                fail("unexpected GraphQL operation");
            }
        }
        _ => fail(&format!("unknown GitHub route: {method} {path}")),
    };
    emit(response, included);
}

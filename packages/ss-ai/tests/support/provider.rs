// Standalone native process fixture compiled on demand by the integration tests.
// It requires no installed provider CLI or credentials and never reaches a remote service.
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process;

/// Routes native process scenarios without an installed provider CLI or live credentials.
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if let Some(root) = env::var_os("FIXTURE_PROCESS_REPLAY") {
        replay(Path::new(&root), &args);
        return;
    }
    match args.first().map(String::as_str) {
        Some("pipe") => {
            // Exceed ordinary pipe capacity before reading, catching sequential pipe deadlocks.
            io::stdout().write_all(&vec![b'o'; 256 * 1024]).unwrap();
            io::stderr().write_all(&vec![b'e'; 256 * 1024]).unwrap();
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes).unwrap();
            io::stdout().write_all(&bytes).unwrap();
        }
        Some("arguments") => {
            for arg in args.iter().skip(1) {
                writeln!(io::stdout(), "{arg}").unwrap();
            }
        }
        Some("account") => {
            assert_eq!(
                args,
                [
                    "account",
                    "get-access-token",
                    "--resource",
                    "499b84ac-1321-427f-aa17-267ca6975798",
                    "--query",
                    "accessToken",
                    "--output",
                    "tsv",
                    "--tenant",
                    "tenant with spaces & punctuation"
                ]
            );
            println!("fixture-oauth");
        }
        Some("api") => github(&args),
        _ => panic!("Unexpected fixture arguments: {args:?}"),
    }
}

/// Replays test-owned process exchanges without installed tools or network access.
fn replay(root: &Path, args: &[String]) {
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input).unwrap();
    let calls = root.join("calls");
    fs::create_dir_all(&calls).unwrap();
    let call = calls.join(format!("{:08}", fs::read_dir(&calls).unwrap().count()));
    fs::create_dir_all(&call).unwrap();
    fs::write(call.join("arguments"), args.join("\0")).unwrap();
    fs::write(call.join("input"), input.clone()).unwrap();
    let mut exchanges: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.eq("calls"))
        })
        .collect();
    // Repeated reads may have different replies before and after publication.
    exchanges.sort();
    for exchange in exchanges {
        if exchange.join("consumed").exists()
            || fs::read(exchange.join("arguments")).unwrap() != args.join("\0").as_bytes()
            || fs::read(exchange.join("input")).unwrap() != input
        {
            continue;
        }
        if let Some(path) = env::var_os("FIXTURE_DURABLE_INTENT") {
            let snapshot = Path::new(&path);
            if snapshot.exists() && String::from_utf8_lossy(&input).contains("mutation") {
                fs::write(exchange.join("durable-intent"), fs::read(snapshot).unwrap()).unwrap();
            }
        }
        fs::write(exchange.join("consumed"), []).unwrap();
        io::stdout()
            .write_all(&fs::read(exchange.join("stdout")).unwrap())
            .unwrap();
        io::stderr()
            .write_all(&fs::read(exchange.join("stderr")).unwrap())
            .unwrap();
        return;
    }
    panic!("Unexpected replay request: {args:?}");
}

/// Keeps remote responses and mutable claim files inside the caller's private fixture.
fn github(args: &[String]) {
    if env::var_os("FIXTURE_CAPTURE").is_some() {
        github_capture(args);
        return;
    }

    let path = &args[1];
    let method = &args[args.iter().position(|arg| arg == "--method").unwrap() + 1];
    let root = env::var_os("FIXTURE_ROOT").unwrap();
    let claim = Path::new(&root).join("remote-claim.json");
    let date = env::var("FIXTURE_COMMIT_DATE").unwrap();

    let response = match (method.as_str(), path.as_str()) {
        ("GET", "user") => r#"{"id":42,"login":"reviewer","type":"User"}"#.to_owned(),
        ("GET", "repos/example/widgets") => r#"{"id":123}"#.to_owned(),
        ("GET", "repos/example/widgets/pulls?state=open&per_page=100") => {
            if env::var_os("FIXTURE_NO_CANDIDATES").is_some() {
                "[[]]".to_owned()
            } else {
                "[[],[{\"number\":10,\"state\":\"open\",\"draft\":false,\"title\":\"fixture\"}]]"
                    .to_owned()
            }
        }
        (
            "GET",
            "search/issues?q=repo%3Aexample%2Fwidgets%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=1",
        ) => {
            if env::var_os("FIXTURE_NO_CANDIDATES").is_some() {
                r#"{"total_count":0,"incomplete_results":false,"items":[]}"#.to_owned()
            } else {
                r#"{"total_count":1,"incomplete_results":false,"items":[]}"#.to_owned()
            }
        }
        (
            "GET",
            "search/issues?q=repo%3Aexample%2Fwidgets%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=100",
        ) => {
            if env::var_os("FIXTURE_NO_CANDIDATES").is_some() {
                r#"[{"total_count":0,"incomplete_results":false,"items":[]}]"#.to_owned()
            } else {
                r#"[{"total_count":1,"incomplete_results":false,"items":[{"number":10,"state":"open","draft":false,"title":"fixture"}]}]"#.to_owned()
            }
        }
        ("GET", "repos/example/widgets/pulls/10") => {
            let state = if env::var_os("FIXTURE_PR_CLOSED").is_some() {
                "closed"
            } else {
                "open"
            };
            format!(
                r#"{{"state":"{state}","draft":false,"user":{{"id":99,"login":"author"}},"head":{{"sha":"source-10"}}}}"#
            )
        }
        ("GET", "repos/example/widgets/pulls/10/requested_reviewers?per_page=100") => {
            if Path::new(&root).join("registration.json").exists() {
                r#"[{"users":[{"id":42,"login":"reviewer"}],"teams":[]}]"#.to_owned()
            } else {
                r#"[{"users":[],"teams":[]}]"#.to_owned()
            }
        }
        ("GET", "repos/example/widgets/pulls/10/reviews?per_page=100") => "[[]]".to_owned(),
        ("POST", "graphql") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).unwrap();
            assert!(input.contains("committedDate"));
            format!(
                r#"{{"data":{{"repository":{{"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"committedDate":"{date}"}}}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}"#
            )
        }
        ("POST", "repos/example/widgets/issues/10/comments") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).unwrap();
            fs::write(&claim, input).unwrap();
            if env::var_os("FIXTURE_LOST_RESPONSE").is_some() {
                eprintln!("transport closed after request");
                process::exit(1);
            }
            r#"{"id":55}"#.to_owned()
        }
        ("PATCH", "repos/example/widgets/issues/comments/55") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).unwrap();
            fs::write(&claim, &input).unwrap();
            let body = input
                .strip_prefix("{\"body\":")
                .unwrap()
                .strip_suffix('}')
                .unwrap();
            format!(r#"{{"id":55,"body":{body}}}"#)
        }
        ("GET", "repos/example/widgets/issues/10/comments?per_page=100") => {
            match fs::read_to_string(&claim) {
                Ok(input) => {
                    let body = input
                        .strip_prefix("{\"body\":")
                        .unwrap()
                        .strip_suffix('}')
                        .unwrap();
                    format!(
                        r#"[[{{"id":55,"body":{body},"created_at":"{date}","updated_at":"{date}","user":{{"id":42,"login":"reviewer"}}}}]]"#
                    )
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => "[[]]".to_owned(),
                Err(error) => panic!("{error}"),
            }
        }
        // Must match the comment identifier returned by this fixture's POST/GET/PATCH claim routes.
        ("DELETE", "repos/example/widgets/issues/comments/55") => {
            _ = fs::remove_file(&claim);
            String::new()
        }
        ("POST", "repos/example/widgets/pulls/10/requested_reviewers") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).unwrap();
            assert_eq!(input, r#"{"reviewers":["reviewer"]}"#);
            fs::write(Path::new(&root).join("registration.json"), input).unwrap();
            "{}".to_owned()
        }
        _ => panic!("Unexpected fixture operation: {method} {path}"),
    };
    print!("{response}");
}

/// Serves capture reads from caller-owned responses and rejects all provider writes.
fn github_capture(args: &[String]) {
    let path = &args[1];
    let method = &args[args.iter().position(|arg| arg == "--method").unwrap() + 1];
    let response = match (method.as_str(), path.as_str()) {
        ("GET", "user") => "user",
        ("GET", "repos/octo/widget/pulls/7") => "pullRequest",
        ("GET", "repos/octo/widget/pulls/7/reviews?per_page=100") => "reviews",
        ("GET", "repos/octo/widget/issues/7/comments?per_page=100") => "issueComments",
        ("GET", "repos/octo/widget/pulls/7/requested_reviewers?per_page=100") => {
            "requestedReviewers"
        }
        (
            "GET",
            "repos/octo/widget/compare/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb...aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ) => "compare",
        ("POST", "graphql") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).unwrap();
            assert!(input.contains("\"query\":\"query"));
            assert!(!input.contains("mutation"));
            if input.contains("reviewThreads(") {
                "reviewThreads"
            } else if input.contains("reviews(first:") {
                "reviewEdits"
            } else if input.contains("timelineItems(") {
                "timeline"
            } else if input.contains("comments(first:") {
                "issueEdits"
            } else {
                panic!("Unexpected capture GraphQL query: {input}");
            }
        }
        _ => panic!("Unexpected capture request: {method} {path}"),
    };
    let root = env::var_os("FIXTURE_ROOT").unwrap();
    let bytes = fs::read(
        Path::new(&root)
            .join("responses")
            .join(format!("{response}.json")),
    )
    .unwrap();
    io::stdout().write_all(&bytes).unwrap();
}

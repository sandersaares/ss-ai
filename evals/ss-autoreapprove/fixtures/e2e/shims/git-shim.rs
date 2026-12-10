use std::env;
use std::ffi::OsString;
use std::process::{Command, Stdio};

/// Terminates the fixture process so unsupported requests cannot reach real Git.
fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

/// Rewrites one explicitly allow-listed provider URL to the evaluator's local bare repository.
fn rewrite_fetch(arguments: Vec<OsString>) -> Vec<OsString> {
    let repo = env::var_os("SS_AUTOREAPPROVE_E2E_FIXTURE_REPO")
        .unwrap_or_else(|| fail("missing SS_AUTOREAPPROVE_E2E_FIXTURE_REPO"));
    let allowed = env::var("SS_AUTOREAPPROVE_E2E_FIXTURE_URLS")
        .unwrap_or_else(|_| fail("missing SS_AUTOREAPPROVE_E2E_FIXTURE_URLS"))
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut result = arguments;
    let destination = result
        .iter()
        .position(|argument| {
            argument
                .to_str()
                .is_some_and(|value| !value.starts_with('-'))
        })
        .unwrap_or_else(|| fail("fetch destination is missing"));
    let value = result[destination]
        .to_str()
        .unwrap_or_else(|| fail("fetch destination is not UTF-8"));
    if !allowed.iter().any(|candidate| candidate == value) {
        fail(&format!("refusing unrecognized fetch destination: {value}"));
    }
    result[destination] = repo;
    result
}

/// Filters Git commands and delegates only isolated fixture operations to real Git.
fn main() {
    let real_git = env::var_os("SS_AUTOREAPPROVE_E2E_REAL_GIT")
        .unwrap_or_else(|| fail("missing SS_AUTOREAPPROVE_E2E_REAL_GIT"));
    let mut arguments = env::args_os().skip(1).collect::<Vec<_>>();
    let mut command_position = 0;
    while command_position < arguments.len() {
        let value = arguments[command_position]
            .to_str()
            .unwrap_or_else(|| fail("git argument is not UTF-8"));
        if value == "-c" {
            command_position += 2;
        } else if value.starts_with('-') {
            command_position += 1;
        } else {
            break;
        }
    }
    if command_position >= arguments.len() {
        fail("git subcommand is missing");
    }
    let command = arguments[command_position]
        .to_str()
        .unwrap_or_else(|| fail("git subcommand is missing"));
    match command {
        "init" => {
            if !arguments.iter().any(|argument| argument == "--bare")
                || !arguments.iter().any(|argument| argument == "--template=")
            {
                fail("refusing a non-isolated bare init");
            }
        }
        "fetch" => {
            let fetch_arguments = arguments.split_off(command_position + 1);
            arguments.extend(rewrite_fetch(fetch_arguments));
        }
        "cat-file" | "diff" | "rev-parse" | "show" | "show-ref" => {}
        "clone" | "push" | "pull" | "ls-remote" | "remote" | "submodule" => {
            fail(&format!("refusing network-capable git command: {command}"));
        }
        _ => fail(&format!("refusing unknown git command: {command}")),
    }

    let status = Command::new(real_git)
        .args(arguments)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .unwrap_or_else(|error| fail(&format!("unable to execute real git: {error}")));
    std::process::exit(status.code().unwrap_or(1));
}

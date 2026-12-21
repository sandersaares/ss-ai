use std::env;
use std::ffi::OsString;
use std::process::{Command, Stdio};

/// Terminates the fixture process so unsupported requests cannot reach real Git.
fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

/// Identifies a fetch refspec without admitting arbitrary non-fetch operands.
fn is_refspec(value: &str) -> bool {
    if value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return true;
    }

    let value = value.strip_prefix('+').unwrap_or(value);
    let (source, destination) = match value.split_once(':') {
        Some((source, destination)) if !source.is_empty() && !destination.is_empty() => {
            (source, destination)
        }
        Some(_) => return false,
        None => (value, value),
    };
    let valid_ref = |part: &str| {
        (part == "HEAD"
            || part.starts_with("refs/heads/")
            || part.starts_with("refs/tags/")
            || part == "refs/remotes/origin/*")
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-./*".contains(&byte))
    };
    valid_ref(source) && valid_ref(destination)
}

/// Parses the exact evaluation fetch contract and rewrites only its remote destination.
fn rewrite_fetch(arguments: Vec<OsString>) -> Vec<OsString> {
    let repo = env::var_os("SS_AUTOREAPPROVE_E2E_FIXTURE_REPO")
        .unwrap_or_else(|| fail("missing SS_AUTOREAPPROVE_E2E_FIXTURE_REPO"));
    let allowed = env::var("SS_AUTOREAPPROVE_E2E_FIXTURE_URLS")
        .unwrap_or_else(|_| fail("missing SS_AUTOREAPPROVE_E2E_FIXTURE_URLS"))
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut result = arguments;
    let mut destination = None;
    let mut options = true;
    let mut position = 0;
    while position < result.len() && options {
        let value = result[position]
            .to_str()
            .unwrap_or_else(|| fail("fetch argument is not UTF-8"));
        match value {
            "--" => {
                options = false;
                position += 1;
            }
            "--no-tags"
            | "--quiet"
            | "--no-write-fetch-head"
            | "--no-recurse-submodules"
            | "--no-auto-maintenance" => position += 1,
            "--depth" => {
                let depth = result
                    .get(position + 1)
                    .and_then(|argument| argument.to_str())
                    .unwrap_or_else(|| fail("fetch --depth is missing its value"));
                if depth.is_empty()
                    || !depth.bytes().all(|byte| byte.is_ascii_digit())
                    || depth.bytes().all(|byte| byte == b'0')
                {
                    fail("fetch --depth value is not a positive integer");
                }
                position += 2;
            }
            value if value.starts_with("--depth=") => {
                let depth = value
                    .strip_prefix("--depth=")
                    .unwrap_or_else(|| fail("invalid fetch depth"));
                if depth.is_empty()
                    || !depth.bytes().all(|byte| byte.is_ascii_digit())
                    || depth.bytes().all(|byte| byte == b'0')
                {
                    fail("fetch --depth value is not a positive integer");
                }
                position += 1;
            }
            "--filter=tree:0" | "--filter=blob:none" | "--unshallow" => position += 1,
            value if value.starts_with('-') => {
                fail(&format!("refusing unsupported fetch option: {value}"));
            }
            _ => {
                destination = Some(position);
                options = false;
            }
        }
    }

    let destination = destination
        .or_else(|| (position < result.len()).then_some(position))
        .unwrap_or_else(|| fail("fetch destination is missing"));
    let refspecs = &result[destination + 1..];
    if refspecs.is_empty() {
        fail("fetch endpoint refspecs are missing");
    }
    for refspec in refspecs {
        let value = refspec
            .to_str()
            .unwrap_or_else(|| fail("fetch refspec is not UTF-8"));
        if !is_refspec(value) {
            fail(&format!("refusing invalid fetch refspec: {value}"));
        }
    }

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
        "cat-file" | "diff" | "diff-tree" | "log" | "rev-list" | "rev-parse" | "show"
        | "show-ref" => {}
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

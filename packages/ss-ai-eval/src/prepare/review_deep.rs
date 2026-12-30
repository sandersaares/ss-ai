//! Prepares the captured pull-request fixture used by deep-review scope tests.

use std::fs;
use std::path::Path;
use std::process::Command;

use ohno::AppError;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_runtime::{ErrorKind, LockMode, NativeProcess, ResourceLock, SystemClock, fail};

use super::{checkout_root, copy_directory, output_root};

/// Prepares one deterministic pinned-commit source and immutable diff.
pub fn prepare(output: Option<&Path>) -> Result<(), AppError> {
    let checkout = checkout_root();
    let fixture =
        checkout.join("evals/ss-review-deep/fixtures/scope/explicit-pr-remains-change-review");
    let default = checkout
        .join("evals/ss-review-deep/fixtures/.eval-cache/scope/explicit-pr-remains-change-review");
    let output = output_root(output, &default)?;
    let source_root = Path::new(&format!("{}-source", output.display())).to_path_buf();
    let clock = SystemClock::default();
    let _lock = ResourceLock::open(&output, LockMode::Exclusive, &clock)?;

    remove_if_exists(&output)?;
    remove_if_exists(&source_root)?;
    copy_directory(&fixture, &output)?;
    fs::create_dir_all(source_root.join("src"))?;
    fs::remove_file(output.join("review-source.json")).or_else(ignore_not_found)?;

    git(&source_root, &["init", "--quiet"])?;
    git(
        &source_root,
        &["config", "user.email", "fixture@example.invalid"],
    )?;
    git(&source_root, &["config", "user.name", "Fixture"])?;
    fs::write(
        source_root.join("src/widget.rs"),
        "pub fn render() -> &'static str { \"Hello!\" }\n",
    )?;
    git(&source_root, &["add", "--all"])?;
    git(&source_root, &["commit", "-m", "base", "--quiet"])?;
    let base = git(&source_root, &["rev-parse", "HEAD"])?;

    fs::copy(
        fixture.join("snapshot/src/widget.rs"),
        source_root.join("src/widget.rs"),
    )?;
    git(&source_root, &["add", "--all"])?;
    git(&source_root, &["commit", "-m", "head", "--quiet"])?;
    let head = git(&source_root, &["rev-parse", "HEAD"])?;

    let process = NativeProcess::new(&output);
    prepare_source(
        &PrepareSourceOptions {
            session_state: &output,
            worktree_root_override: None,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&source_root),
            source_root: None,
            pinned_commit: Some(&head),
            base_commit: Some(&base),
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: true,
            refresh: false,
        },
        &process,
        &clock,
    )?;
    let diff = git(&source_root, &["diff", "--no-ext-diff", &base, &head, "--"])?;
    fs::write(output.join("change.diff"), diff)?;
    println!(
        "Prepared native pull request capture at {}.",
        output.display()
    );
    Ok(())
}

pub(super) fn remove_if_exists(path: &Path) -> Result<(), AppError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_error) if path.is_file() => fs::remove_file(path).map_err(AppError::from),
        Err(error) => Err(error.into()),
    }
}

fn ignore_not_found(error: std::io::Error) -> Result<(), std::io::Error> {
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

fn git(root: &Path, arguments: &[&str]) -> Result<String, AppError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()?;
    if !output.status.success() {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "git {} failed: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

//! Stages the isolated hello-robots self-review skill.

use std::env;
use std::fs;
use std::path::Path;

use ohno::AppError;
use ss_ai_runtime::{ErrorKind, LockMode, ResourceLock, SystemClock, fail};

use super::{checkout_root, copy_directory, output_root};
use crate::paths::{is_within, normalize_path, same_file};

/// Stages one isolated skill root and binds its focus cache recipe.
pub fn prepare(output: Option<&Path>) -> Result<(), AppError> {
    let checkout = checkout_root();
    let default = checkout.join("evals/ss-review/fixtures/.eval-cache/hello-robots");
    let output = output_root(output, &default)?;
    let configured_checkout =
        required_environment_path("SS_REVIEW_E2E_CHECKOUT", "active checkout")?;
    if !same_file(&checkout, &configured_checkout)? || !same_file(&checkout, &env::current_dir()?)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Set SS_REVIEW_E2E_CHECKOUT to this active checkout and run from the checkout root",
        ));
    }
    let cache_directory = required_environment_path(
        "SS_REVIEW_HELLO_ROBOTS_CACHE_DIR",
        "isolated cache directory",
    )?;
    let temporary = normalize_path(&env::temp_dir())?;
    if !is_within(&cache_directory, &temporary)?
        || cache_directory == temporary
        || is_within(&cache_directory, &checkout)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The hello-robots cache must be private, under the OS temp root, and outside the checkout",
        ));
    }
    fs::create_dir_all(&cache_directory)?;

    let destination = output.join("skills/ss-review");
    let staging = output.join("skills/.ss-review.staging");
    fs::create_dir_all(output.join("skills"))?;
    let clock = SystemClock::default();
    let _lock = ResourceLock::open(&output.join("hello-robots"), LockMode::Exclusive, &clock)?;
    super::review_deep::remove_if_exists(&staging)?;
    fs::create_dir_all(&staging)?;
    copy_directory(&checkout.join("skills/ss-review"), &staging)?;
    fs::copy(
        checkout.join("evals/ss-review/fixtures/e2e/hello-robots/empty-focus-areas.md"),
        staging.join("focus-areas.md"),
    )?;

    let recipe_path = staging.join("pwsh-calls/prepare-focus-areas.md");
    let mut recipe = fs::read_to_string(&recipe_path)?;
    let argument = "--cache-directory \"{{CACHE_DIRECTORY}}\"";
    if !recipe.contains(argument) {
        return Err(fail(
            ErrorKind::InvalidState,
            "The staged focus-area recipe is missing its cache placeholder argument",
        ));
    }
    recipe = recipe.replace(
        argument,
        &format!("--cache-directory \"{}\"", cache_directory.display()),
    );
    let row = "| `CACHE_DIRECTORY` | External focus-area cache root. |";
    if !recipe.contains(row) {
        return Err(fail(
            ErrorKind::InvalidState,
            "The staged focus-area recipe is missing its cache placeholder description",
        ));
    }
    recipe = recipe.replace(
        row,
        &format!(
            "| `CACHE_DIRECTORY` | Isolated cache path pre-bound to `{}`. |",
            cache_directory.display()
        ),
    );
    fs::write(&recipe_path, recipe)?;

    super::review_deep::remove_if_exists(&destination)?;
    fs::rename(&staging, &destination)?;
    println!(
        "Staged hello-robots ss-review at {}.",
        destination.display()
    );
    Ok(())
}

fn required_environment_path(
    name: &str,
    description: &str,
) -> Result<std::path::PathBuf, AppError> {
    let path = env::var_os(name)
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                format!("Set {name} to the {description}"),
            )
        })?;
    if !path.is_absolute() {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("{name} must be an absolute path"),
        ));
    }
    normalize_path(&path)
}

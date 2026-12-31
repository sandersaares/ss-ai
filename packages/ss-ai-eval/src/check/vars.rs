//! Template interpolation and ordered variable resolution.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ohno::AppError;
use serde_json::Value;
use ss_ai_runtime::{ErrorKind, fail};

use crate::check::{VarBinding, VarSource};

/// Values available while interpolating check input.
#[derive(Clone, Debug)]
pub(crate) struct VarContext {
    workspace: PathBuf,
    checkout: PathBuf,
    temp: PathBuf,
    values: BTreeMap<String, String>,
}

impl VarContext {
    /// Creates a context from canonical evaluation roots.
    pub(crate) fn new(workspace: PathBuf, checkout: PathBuf, temp: PathBuf) -> Self {
        Self {
            workspace,
            checkout,
            temp,
            values: BTreeMap::new(),
        }
    }

    /// Resolves all bindings in declaration order.
    pub(crate) fn resolve_bindings(&mut self, bindings: &[VarBinding]) -> Result<(), AppError> {
        for binding in bindings {
            let value = match &binding.source {
                VarSource::Literal { value } => self.interpolate(value)?,
                VarSource::PointerFile { path, pointer } => {
                    let path = self.path(path)?;
                    let document: Value = serde_json::from_slice(&fs::read(path)?)?;
                    scalar_text(pointer_value(&document, pointer)?)?
                }
                VarSource::JsonPointer { var, pointer } => {
                    let text = self.value(var)?;
                    let document: Value = serde_json::from_str(&text)?;
                    scalar_text(pointer_value(&document, pointer)?)?
                }
                VarSource::FindUniqueParent { root, file_name } => {
                    unique_parent(&self.path(root)?, &self.interpolate(file_name)?)?
                }
                VarSource::ParentOf { var } => Path::new(&self.value(var)?)
                    .parent()
                    .ok_or_else(|| fail(ErrorKind::InvalidInput, "Bound path has no parent"))?
                    .to_string_lossy()
                    .into_owned(),
                VarSource::GitRevParse { repo, rev } => {
                    git_rev_parse(&self.path(repo)?, &self.interpolate(rev)?)?
                }
            };
            self.values.insert(binding.name.clone(), value);
        }
        Ok(())
    }

    /// Captures a value from a successful tool receipt.
    pub(crate) fn bind(&mut self, name: &str, value: String) {
        self.values.insert(name.to_owned(), value);
    }

    /// Interpolates canonical roots, environment variables, and prior bindings.
    pub(crate) fn interpolate(&self, text: &str) -> Result<String, AppError> {
        let mut output = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            let (prefix, token_start) = rest.split_at(start);
            let after_open = token_start
                .strip_prefix("{{")
                .ok_or_else(|| fail(ErrorKind::InvalidState, "Template opener moved"))?;
            if let Some(prefix) = prefix.strip_suffix('\\') {
                output.push_str(prefix);
                output.push_str("{{");
                rest = after_open;
                continue;
            }
            output.push_str(prefix);
            let Some((token, after_close)) = after_open.split_once("}}") else {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "Template contains an unterminated interpolation",
                ));
            };
            let replacement = match token {
                "WORKSPACE" => self.workspace.to_string_lossy().into_owned(),
                "CHECKOUT" => self.checkout.to_string_lossy().into_owned(),
                "TEMP" => self.temp.to_string_lossy().into_owned(),
                "DIRECTORY_SEPARATOR" => std::path::MAIN_SEPARATOR_STR.to_owned(),
                token => {
                    if let Some(name) = token.strip_prefix("ENV:") {
                        env::var(name).map_err(|error| {
                            fail(
                                ErrorKind::InvalidInput,
                                format!("Environment variable {name} is unavailable: {error}"),
                            )
                        })?
                    } else {
                        self.value(token)?
                    }
                }
            };
            output.push_str(&replacement);
            rest = after_close;
        }
        output.push_str(rest);
        Ok(output)
    }

    /// Resolves a template to a filesystem path.
    pub(crate) fn path(&self, text: &str) -> Result<PathBuf, AppError> {
        let path = self.interpolate(text)?;
        let path = if path.starts_with(r"\\?\") {
            path.replace('/', r"\")
        } else {
            path
        };
        Ok(PathBuf::from(path))
    }

    /// Returns one bound value.
    fn value(&self, name: &str) -> Result<String, AppError> {
        self.values.get(name).cloned().ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                format!("Variable {name} has not been bound"),
            )
        })
    }
}

fn pointer_value<'a>(document: &'a Value, pointer: &str) -> Result<&'a Value, AppError> {
    document.pointer(pointer).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            format!("JSON pointer {pointer} does not select a value"),
        )
    })
}

fn scalar_text(value: &Value) -> Result<String, AppError> {
    match value {
        Value::String(text) => Ok(text.clone()),
        other => Ok(serde_json::to_string(other)?),
    }
}

fn unique_parent(root: &Path, file_name: &str) -> Result<String, AppError> {
    let mut pending = vec![root.to_path_buf()];
    let mut parents = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else if entry.file_name().to_string_lossy() == file_name
                && let Some(parent) = entry.path().parent()
            {
                parents.push(parent.to_path_buf());
            }
        }
    }
    if parents.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "Expected one parent containing {file_name}, found {}",
                parents.len()
            ),
        ));
    }
    let parent = parents
        .first()
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Unique parent disappeared"))?;
    Ok(parent.to_string_lossy().into_owned())
}

fn git_rev_parse(repo: &Path, revision: &str) -> Result<String, AppError> {
    let output = Command::new("git")
        .args(["rev-parse", revision])
        .current_dir(repo)
        .output()?;
    if !output.status.success() {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "git rev-parse {revision} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

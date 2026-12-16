//! Native pull-request coordinate and provider comparison resolution.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ohno::AppError;
use serde_json::Value;
use ss_ai_runtime::{ErrorKind, Process, caused_by, fail};
use url::Url;

/// Identifies one validated browser pull-request URL.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct PullRequestCoordinates {
    /// Selects the provider adapter.
    pub provider: PullRequestProvider,
    /// Canonical repository slug without host-specific transport details.
    pub repository_identity: String,
    /// Provider pull-request identifier.
    pub pull_request_id: u64,
    /// Azure DevOps REST collection root.
    pub collection_url: Option<String>,
}

/// Identifies supported pull-request providers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PullRequestProvider {
    /// GitHub.com pull requests.
    GitHub,
    /// Azure DevOps pull requests.
    AzureDevOps,
}

/// Provides validated immutable commits and a matching local fetch remote.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ResolvedPullRequest {
    /// Selects the validated provider.
    pub provider: PullRequestProvider,
    /// Names the canonical provider repository.
    pub repository_identity: String,
    /// Names the selected configured Git remote.
    pub remote_name: String,
    /// Names the provider's target commit.
    pub base_commit: String,
    /// Names the provider's source commit.
    pub head_commit: String,
    /// Names the provider's target ref.
    pub base_ref_name: String,
    /// Names the provider's source ref.
    pub head_ref_name: String,
}

/// Parses one credential-free supported provider pull-request URL.
pub fn parse_pr_url(raw: &str) -> Result<PullRequestCoordinates, AppError> {
    let url = Url::parse(raw).map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
            "Cannot parse pull request URL",
            error,
        )
    })?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Pull request URL must be HTTPS without credentials",
        ));
    }
    let parts = decoded_segments(&url)?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if matches!(host.as_str(), "github.com" | "www.github.com")
        && parts.len() == 4
        && parts.get(2).is_some_and(|part| part == "pull")
    {
        let owner = parts.first().expect("the segment count was validated");
        let repository = parts.get(1).expect("the segment count was validated");
        return Ok(PullRequestCoordinates {
            provider: PullRequestProvider::GitHub,
            repository_identity: format!("github.com/{owner}/{repository}").to_ascii_lowercase(),
            pull_request_id: parse_pr_id(parts.get(3).expect("the segment count was validated"))?,
            collection_url: None,
        });
    }

    let git_index = parts.iter().position(|part| part == "_git");
    let azure_host = matches!(host.as_str(), "dev.azure.com" | "www.dev.azure.com")
        || host.ends_with(".visualstudio.com");
    if azure_host
        && git_index.is_some_and(|index| {
            index >= 1
                && parts.len() == index.saturating_add(4)
                && parts
                    .get(index.saturating_add(2))
                    .is_some_and(|part| part == "pullrequest")
        })
    {
        let git_index = git_index.expect("the guard established the separator");
        let project_index = git_index.saturating_sub(1);
        let organization = if matches!(host.as_str(), "dev.azure.com" | "www.dev.azure.com") {
            parts
                .first()
                .expect("Azure DevOps URLs include an organization")
                .clone()
        } else {
            host.split('.').next().unwrap_or_default().to_owned()
        };
        let project = parts
            .get(project_index)
            .expect("the separator has one preceding project segment")
            .clone();
        let repository = parts
            .get(git_index.saturating_add(1))
            .expect("the separator has a following repository segment")
            .clone();
        let collection_parts = parts
            .get(..project_index)
            .expect("the selected Git separator follows the collection path");
        let mut collection_url =
            format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
        if let Some(port) = url.port() {
            collection_url.push(':');
            collection_url.push_str(&port.to_string());
        }
        if !collection_parts.is_empty() {
            collection_url.push('/');
            collection_url.push_str(&collection_parts.join("/"));
        }
        return Ok(PullRequestCoordinates {
            provider: PullRequestProvider::AzureDevOps,
            repository_identity: format!("{organization}/{project}/{repository}")
                .to_ascii_lowercase(),
            pull_request_id: parse_pr_id(
                parts
                    .get(git_index.saturating_add(3))
                    .expect("the URL shape includes an identifier"),
            )?,
            collection_url: Some(collection_url),
        });
    }
    Err(fail(
        ErrorKind::InvalidInput,
        "URL is not a supported GitHub or Azure DevOps pull request",
    ))
}

/// Canonicalizes supported HTTPS, SSH, and SCP-like Git repository URLs.
pub fn canonical_repository_identity(remote_url: &str) -> Result<String, AppError> {
    let text = remote_url.trim().trim_end_matches('/');
    let (host, path) = if let Some((prefix, path)) = text.split_once(':')
        && !text.contains("://")
        && prefix.contains('@')
        && !prefix.contains('/')
        && !path.is_empty()
    {
        (
            prefix
                .rsplit('@')
                .next()
                .expect("the prefix contains an at sign")
                .to_owned(),
            path.to_owned(),
        )
    } else {
        let url = Url::parse(text).map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Cannot parse Git remote URL",
                error,
            )
        })?;
        if !matches!(url.scheme(), "https" | "ssh") {
            return Err(fail(
                ErrorKind::InvalidInput,
                "Git remote URL must use HTTPS or SSH",
            ));
        }
        (
            url.host_str()
                .ok_or_else(|| fail(ErrorKind::InvalidInput, "Git remote URL has no host"))?
                .to_owned(),
            url.path().trim_start_matches('/').to_owned(),
        )
    };
    let decoded = percent_decode(&path)?;
    let decoded = decoded.trim_matches('/');
    let suffix_length = decoded
        .to_ascii_lowercase()
        .strip_suffix(".git")
        .map_or(0, |_| 4);
    let decoded = decoded
        .get(..decoded.len().saturating_sub(suffix_length))
        .expect("the selected suffix length cannot exceed the decoded path")
        .to_owned();
    let parts = decoded
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let host = host.to_ascii_lowercase();
    let identity = if matches!(host.as_str(), "github.com" | "www.github.com") {
        let [owner, repository] = parts.as_slice() else {
            return Err(fail(
                ErrorKind::InvalidInput,
                "GitHub remote does not identify one owner and repository",
            ));
        };
        format!("github.com/{owner}/{repository}")
    } else if host == "ssh.dev.azure.com"
        && parts.len() >= 4
        && parts
            .first()
            .is_some_and(|part| part.eq_ignore_ascii_case("v3"))
    {
        let organization = parts
            .get(1)
            .expect("the length guard includes this segment");
        let project = parts
            .get(2)
            .expect("the length guard includes this segment");
        let repository = parts
            .get(3)
            .expect("the length guard includes this segment");
        format!("{organization}/{project}/{repository}")
    } else if host.ends_with(".visualstudio.com") {
        let project_index: usize = if parts
            .first()
            .is_some_and(|part| part.eq_ignore_ascii_case("DefaultCollection"))
        {
            1
        } else {
            0
        };
        let git_index = parts
            .iter()
            .position(|part| part.eq_ignore_ascii_case("_git"))
            .ok_or_else(|| fail(ErrorKind::InvalidInput, "Azure remote has no _git segment"))?;
        if git_index != project_index.saturating_add(1)
            || parts.len() != git_index.saturating_add(2)
        {
            return Err(fail(
                ErrorKind::InvalidInput,
                "Azure DevOps remote does not identify one project and repository",
            ));
        }
        format!(
            "{}/{}/{}",
            host.split('.').next().unwrap_or_default(),
            parts
                .get(project_index)
                .expect("the validated project index addresses one segment"),
            parts
                .get(git_index.saturating_add(1))
                .expect("the validated Git separator has one repository segment")
        )
    } else if matches!(host.as_str(), "dev.azure.com" | "www.dev.azure.com") {
        if parts.len() != 4
            || !parts
                .get(2)
                .is_some_and(|part| part.eq_ignore_ascii_case("_git"))
        {
            return Err(fail(
                ErrorKind::InvalidInput,
                "Azure DevOps remote does not identify one organization, project, and repository",
            ));
        }
        format!(
            "{}/{}/{}",
            parts
                .first()
                .expect("the length guard includes organization"),
            parts.get(1).expect("the length guard includes project"),
            parts.get(3).expect("the length guard includes repository")
        )
    } else {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("Unsupported Git remote host {host}"),
        ));
    };
    Ok(identity.to_ascii_lowercase())
}

/// Selects the one distinct configured remote matching a provider repository.
pub fn select_matching_remote(
    remotes: &[(String, String)],
    expected_identity: &str,
) -> Result<String, AppError> {
    let mut primary_urls = BTreeMap::new();
    for (name, url) in remotes {
        // Git fetch uses the first configured URL for a remote. Secondary push or
        // fallback URLs therefore cannot make that remote a valid fetch source.
        primary_urls.entry(name).or_insert(url);
    }
    let matching = primary_urls
        .into_iter()
        .filter_map(|(name, url)| {
            canonical_repository_identity(url)
                .ok()
                .filter(|identity| identity.eq_ignore_ascii_case(expected_identity))
                .map(|_| name.clone())
        })
        .collect::<BTreeSet<_>>();
    if matching.is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("No named Git remote matches pull-request repository {expected_identity}"),
        ));
    }
    if matching.len() > 1 {
        return Err(fail(
            ErrorKind::InvalidInput,
            "More than one distinct named Git remote matches the pull-request repository",
        ));
    }
    Ok(matching
        .into_iter()
        .next()
        .expect("matching set is nonempty"))
}

/// Validates provider data against the requested pull request and local identity.
pub fn resolve_provider_comparison(
    coordinates: &PullRequestCoordinates,
    record: &Value,
) -> Result<ResolvedPullRequest, AppError> {
    if coordinates.pull_request_id == 0 {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Pull request identifier must be a positive integer",
        ));
    }
    let (base_commit, head_commit, base_ref_name, head_ref_name) = match coordinates.provider {
        PullRequestProvider::GitHub => {
            let record_url = required_string(record, "url", "GitHub provider record")?;
            let record_coordinates = parse_pr_url(record_url)?;
            if record_coordinates.provider != coordinates.provider
                || !record_coordinates
                    .repository_identity
                    .eq_ignore_ascii_case(&coordinates.repository_identity)
                || record_coordinates.pull_request_id != coordinates.pull_request_id
            {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    format!(
                        "GitHub provider record identifies '{record_url}', not the requested pull request"
                    ),
                ));
            }
            if record
                .get("number")
                .is_some_and(|number| number.as_u64() != Some(coordinates.pull_request_id))
            {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "GitHub provider record number conflicts with its pull request URL",
                ));
            }
            (
                required_string(record, "baseRefOid", "GitHub provider record")?,
                required_string(record, "headRefOid", "GitHub provider record")?,
                required_string(record, "baseRefName", "GitHub provider record")?,
                required_string(record, "headRefName", "GitHub provider record")?,
            )
        }
        PullRequestProvider::AzureDevOps => {
            if record.get("pullRequestId").and_then(Value::as_u64)
                != Some(coordinates.pull_request_id)
            {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "Azure DevOps provider record identifies a different pull request",
                ));
            }
            let repository = record
                .get("repository")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidInput,
                        "Azure provider record has no repository",
                    )
                })?;
            let remote_url = repository
                .get("remoteUrl")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidInput,
                        "Azure DevOps provider record is missing its canonical repository URL",
                    )
                })?;
            let identity = canonical_repository_identity(remote_url)?;
            if !identity.eq_ignore_ascii_case(&coordinates.repository_identity) {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    format!(
                        "Azure DevOps provider record identifies '{identity}', not '{}'",
                        coordinates.repository_identity
                    ),
                ));
            }
            let repository_name = repository
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let project_name = repository
                .get("project")
                .and_then(|project| project.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let expected = coordinates
                .repository_identity
                .split('/')
                .collect::<Vec<_>>();
            if expected
                .get(1)
                .is_some_and(|value| !value.eq_ignore_ascii_case(project_name))
                || expected
                    .get(2)
                    .is_some_and(|value| !value.eq_ignore_ascii_case(repository_name))
            {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "Azure DevOps provider repository name or project conflicts with the requested URL",
                ));
            }
            (
                nested_string(record, "lastMergeTargetCommit", "commitId")?,
                nested_string(record, "lastMergeSourceCommit", "commitId")?,
                required_string(record, "targetRefName", "Azure DevOps provider record")?,
                required_string(record, "sourceRefName", "Azure DevOps provider record")?,
            )
        }
    };
    for (name, object_id) in [("baseCommit", base_commit), ("headCommit", head_commit)] {
        if !is_full_oid(object_id) {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("Provider comparison '{name}' is not a full Git object ID"),
            ));
        }
    }
    if coordinates.provider == PullRequestProvider::AzureDevOps
        && let Some(merge_commit) = record
            .get("lastMergeCommit")
            .and_then(|object| object.get("commitId"))
            .and_then(Value::as_str)
        && (merge_commit.eq_ignore_ascii_case(base_commit)
            || merge_commit.eq_ignore_ascii_case(head_commit))
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Azure DevOps generated merge commit cannot supply a documentation-audit comparison endpoint",
        ));
    }
    Ok(ResolvedPullRequest {
        provider: coordinates.provider,
        repository_identity: coordinates.repository_identity.clone(),
        remote_name: String::new(),
        base_commit: base_commit.to_owned(),
        head_commit: head_commit.to_owned(),
        base_ref_name: base_ref_name.to_owned(),
        head_ref_name: head_ref_name.to_owned(),
    })
}

/// Resolves one PR and ensures both provider commits exist in the local repository.
pub fn resolve_and_fetch_pr(
    process: &dyn Process,
    repo_path: &Path,
    pr_url: &str,
    provider_record_path: Option<&Path>,
) -> Result<ResolvedPullRequest, AppError> {
    let coordinates = parse_pr_url(pr_url)?;
    let remotes = git_remotes(process, repo_path)?;
    let remote_name = select_matching_remote(&remotes, &coordinates.repository_identity)?;
    let record = if let Some(path) = provider_record_path {
        serde_json::from_slice(&fs::read(path).map_err(|error| {
            caused_by(
                ErrorKind::Io,
                format!("Cannot read provider record {}", path.display()),
                error,
            )
        })?)
        .map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Cannot parse provider record",
                error,
            )
        })?
    } else {
        load_live_record(process, &coordinates, pr_url)?
    };
    let mut resolved = resolve_provider_comparison(&coordinates, &record)?;
    resolved.remote_name = remote_name;
    ensure_commit(
        process,
        repo_path,
        &resolved.remote_name,
        &resolved.base_commit,
    )?;
    ensure_commit(
        process,
        repo_path,
        &resolved.remote_name,
        &resolved.head_commit,
    )?;
    Ok(resolved)
}

/// Loads the provider response from its authenticated CLI.
fn load_live_record(
    process: &dyn Process,
    coordinates: &PullRequestCoordinates,
    pr_url: &str,
) -> Result<Value, AppError> {
    let (program, arguments) = match coordinates.provider {
        PullRequestProvider::GitHub => (
            "gh",
            vec![
                "pr".to_owned(),
                "view".to_owned(),
                pr_url.to_owned(),
                "--json".to_owned(),
                "url,baseRefOid,headRefOid,baseRefName,headRefName,number".to_owned(),
            ],
        ),
        PullRequestProvider::AzureDevOps => {
            let extension = process
                .execute(
                    "az",
                    &[
                        "extension".to_owned(),
                        "show".to_owned(),
                        "--name".to_owned(),
                        "azure-devops".to_owned(),
                        "--output".to_owned(),
                        "none".to_owned(),
                    ],
                    &[],
                )
                .map_err(|error| {
                    caused_by(
                        ErrorKind::InvalidInput,
                        "Azure DevOps CLI is required for live pull request resolution",
                        error,
                    )
                })?;
            if !extension.success {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "The Azure DevOps Azure CLI extension is required for live pull request resolution",
                ));
            }
            (
                "az",
                vec![
                    "repos".to_owned(),
                    "pr".to_owned(),
                    "show".to_owned(),
                    "--id".to_owned(),
                    coordinates.pull_request_id.to_string(),
                    "--organization".to_owned(),
                    coordinates
                        .collection_url
                        .as_deref()
                        .expect("Azure coordinates always include a collection URL")
                        .to_owned(),
                    "--detect".to_owned(),
                    "false".to_owned(),
                    "--output".to_owned(),
                    "json".to_owned(),
                ],
            )
        }
    };
    let output = process.execute(program, &arguments, &[]).map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
            "Cannot invoke provider CLI for pull request resolution",
            error,
        )
    })?;
    if !output.success {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Provider pull request lookup failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
            "Cannot parse provider response",
            error,
        )
        .into()
    })
}

/// Enumerates configured remote URLs through Git's key/value output.
fn git_remotes(
    process: &dyn Process,
    repository: &Path,
) -> Result<Vec<(String, String)>, AppError> {
    let output = process
        .isolated_git(
            repository,
            &[
                "config".to_owned(),
                "--get-regexp".to_owned(),
                "^remote\\..*\\.url$".to_owned(),
            ],
        )
        .map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Cannot enumerate Git remotes",
                error,
            )
        })?;
    if !output.success && output.exit_code != Some(1) {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Cannot enumerate Git remotes: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)
        .map_err(AppError::from)?
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(char::is_whitespace)?;
            let name = key
                .strip_prefix("remote.")
                .and_then(|key| key.strip_suffix(".url"))?;
            Some((name.to_owned(), url.trim().to_owned()))
        })
        .collect::<Vec<_>>())
}

/// Verifies a commit locally or fetches the exact object from the selected remote.
fn ensure_commit(
    process: &dyn Process,
    repository: &Path,
    remote: &str,
    object_id: &str,
) -> Result<(), AppError> {
    let object = format!("{object_id}^{{commit}}");
    let probe = process
        .isolated_git(
            repository,
            &["cat-file".to_owned(), "-e".to_owned(), object.clone()],
        )
        .map_err(|error| caused_by(ErrorKind::InvalidInput, "Cannot inspect Git commit", error))?;
    if probe.success {
        return Ok(());
    }
    let fetch = process
        .execute(
            "git",
            &[
                "-C".to_owned(),
                repository.to_string_lossy().into_owned(),
                "fetch".to_owned(),
                "--no-tags".to_owned(),
                "--no-write-fetch-head".to_owned(),
                remote.to_owned(),
                object_id.to_owned(),
            ],
            &[],
        )
        .map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Cannot fetch provider commit",
                error,
            )
        })?;
    if !fetch.success {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Cannot fetch provider commit {object_id}: {}",
                String::from_utf8_lossy(&fetch.stderr).trim()
            ),
        ));
    }
    let verified = process
        .isolated_git(
            repository,
            &["cat-file".to_owned(), "-e".to_owned(), object],
        )
        .map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Cannot verify fetched Git commit",
                error,
            )
        })?;
    if verified.success {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidInput,
            format!("Fetched provider commit {object_id} is not a commit object"),
        ))
    }
}

/// Decodes URL path segments using the URL library's component rules.
fn decoded_segments(url: &Url) -> Result<Vec<String>, AppError> {
    url.path()
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .map(percent_decode)
        .collect()
}

/// Decodes one percent-encoded UTF-8 path component.
fn percent_decode(value: &str) -> Result<String, AppError> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut index = 0;
    let source = value.as_bytes();
    while index < source.len() {
        if source
            .get(index)
            .is_some_and(|character| *character == b'%')
        {
            let high = source
                .get(index.saturating_add(1))
                .and_then(|byte| char::from(*byte).to_digit(16))
                .ok_or_else(|| fail(ErrorKind::InvalidInput, "Invalid percent escape in URL"))?;
            let low = source
                .get(index.saturating_add(2))
                .and_then(|byte| char::from(*byte).to_digit(16))
                .ok_or_else(|| fail(ErrorKind::InvalidInput, "Invalid percent escape in URL"))?;
            bytes.push(
                u8::try_from((high << 4) | low)
                    .expect("two hexadecimal digits always fit in one byte"),
            );
            index = index.saturating_add(3);
        } else {
            bytes.push(
                *source
                    .get(index)
                    .expect("the loop bounds the source byte index"),
            );
            index = index.saturating_add(1);
        }
    }
    String::from_utf8(bytes)
        .map_err(|error| caused_by(ErrorKind::InvalidInput, "URL path is not UTF-8", error).into())
}

/// Parses an ordinary positive provider pull-request number.
fn parse_pr_id(value: &str) -> Result<u64, AppError> {
    let identifier = value.parse::<u64>().map_err(|error| -> AppError {
        let error = caused_by(
            ErrorKind::InvalidInput,
            "Pull request identifier must be a positive integer",
            error,
        );
        error.into()
    })?;
    if identifier == 0 {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Pull request identifier must be a positive integer",
        ));
    }
    Ok(identifier)
}

/// Requires a nonempty string field in a provider record.
fn required_string<'a>(value: &'a Value, field: &str, context: &str) -> Result<&'a str, AppError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                format!("{context} is missing {field}"),
            )
        })
}

/// Requires one nested commit identifier in a provider record.
fn nested_string<'a>(value: &'a Value, object: &str, field: &str) -> Result<&'a str, AppError> {
    value
        .get(object)
        .and_then(|object| object.get(field))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                format!("Azure DevOps provider record is missing {object}.{field}"),
            )
        })
}

/// Accepts full SHA-1 and SHA-256 Git commit spellings.
fn is_full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;
    use std::path::Path;

    use serde_json::json;
    use ss_ai_runtime::{Process, ProcessOutput};

    use super::{
        PullRequestCoordinates, PullRequestProvider, canonical_repository_identity, ensure_commit,
        parse_pr_url, resolve_provider_comparison, select_matching_remote,
    };

    #[test]
    fn parses_github_and_azure_pull_request_urls() {
        let github = parse_pr_url("https://github.com/example/project/pull/123").unwrap();
        assert_eq!(github.provider, PullRequestProvider::GitHub);
        assert_eq!(github.repository_identity, "github.com/example/project");
        assert_eq!(github.pull_request_id, 123);

        let azure =
            parse_pr_url("https://dev.azure.com/example/Docs/_git/guide/pullrequest/9").unwrap();
        assert_eq!(azure.provider, PullRequestProvider::AzureDevOps);
        assert_eq!(azure.repository_identity, "example/docs/guide");
        assert_eq!(azure.pull_request_id, 9);
    }

    #[test]
    fn rejects_unsupported_or_credentialed_pull_request_urls() {
        for url in [
            "http://github.com/example/project/pull/123",
            "https://user:secret@github.com/example/project/pull/123",
            "https://example.test/owner/repo/pull/123",
            "https://github.com/example/project/issues/123",
            "https://github.com/example/project/pull/0",
        ] {
            parse_pr_url(url).unwrap_err();
        }
        let coordinates = PullRequestCoordinates {
            provider: PullRequestProvider::GitHub,
            repository_identity: "github.com/example/project".to_owned(),
            pull_request_id: 0,
            collection_url: None,
        };
        resolve_provider_comparison(
            &coordinates,
            &json!({
                "url": "https://github.com/example/project/pull/0",
                "number": 0,
                "baseRefOid": "a".repeat(40),
                "headRefOid": "b".repeat(40),
                "baseRefName": "main",
                "headRefName": "feature/docs"
            }),
        )
        .unwrap_err();
    }

    #[test]
    fn rejects_unsupported_remote_url_schemes() {
        for remote in [
            "http://github.com/example/project.git",
            "git://github.com/example/project.git",
        ] {
            canonical_repository_identity(remote).unwrap_err();
        }
    }

    #[test]
    fn canonicalizes_supported_remote_forms() {
        for (remote, expected) in [
            (
                "https://user:secret@www.github.com/example/project.git",
                "github.com/example/project",
            ),
            (
                "git@github.com:example/project.git",
                "github.com/example/project",
            ),
            (
                "ssh://git@ssh.dev.azure.com/v3/example/Docs/guide",
                "example/docs/guide",
            ),
            (
                "https://example.visualstudio.com/DefaultCollection/Docs/_git/guide",
                "example/docs/guide",
            ),
            (
                "https://dev.azure.com/example/Docs/_git/guide",
                "example/docs/guide",
            ),
        ] {
            assert_eq!(canonical_repository_identity(remote).unwrap(), expected);
        }
    }

    #[test]
    fn selects_one_distinct_matching_remote() {
        assert_eq!(
            select_matching_remote(
                &[
                    (
                        "unrelated".to_owned(),
                        "https://github.com/other/project".to_owned()
                    ),
                    (
                        "origin".to_owned(),
                        "git@github.com:Example/Project.git".to_owned()
                    ),
                ],
                "github.com/example/project",
            )
            .unwrap(),
            "origin"
        );
        select_matching_remote(
            &[
                (
                    "first".to_owned(),
                    "https://github.com/example/project".to_owned(),
                ),
                (
                    "second".to_owned(),
                    "git@github.com:example/project.git".to_owned(),
                ),
            ],
            "github.com/example/project",
        )
        .unwrap_err();
        select_matching_remote(&[], "github.com/example/project").unwrap_err();
    }

    #[test]
    fn selects_remote_only_when_its_primary_url_matches() {
        select_matching_remote(
            &[
                (
                    "origin".to_owned(),
                    "https://github.com/other/project".to_owned(),
                ),
                (
                    "origin".to_owned(),
                    "https://github.com/example/project".to_owned(),
                ),
            ],
            "github.com/example/project",
        )
        .unwrap_err();
    }

    #[test]
    fn fetches_commits_with_nonisolated_git_execution() {
        let process = RecordingFetch::default();
        ensure_commit(
            &process,
            Path::new("repository"),
            "origin",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        let calls = process.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert!(matches!(calls.first().unwrap(), (kind, _) if kind == "isolated"));
        assert!(
            matches!(calls.get(1).unwrap(), (kind, arguments) if kind == "execute"
            && arguments.first().is_some_and(|argument| argument == "-C")
            && arguments.contains(&"fetch".to_owned()))
        );
        assert!(matches!(calls.get(2).unwrap(), (kind, _) if kind == "isolated"));
    }

    /// Records whether commit fetches retain the inherited Git configuration.
    #[derive(Default)]
    struct RecordingFetch {
        /// Captures launcher selection and complete arguments for one fetch.
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl Process for RecordingFetch {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            _input: &[u8],
        ) -> io::Result<ProcessOutput> {
            assert_eq!(program, "git");
            self.calls
                .borrow_mut()
                .push(("execute".to_owned(), arguments.to_owned()));
            Ok(ProcessOutput::new(true, Vec::new(), Vec::new()))
        }

        fn isolated_git_with_input(
            &self,
            _directory: &Path,
            arguments: &[String],
            _input: &[u8],
        ) -> io::Result<ProcessOutput> {
            self.calls
                .borrow_mut()
                .push(("isolated".to_owned(), arguments.to_owned()));
            let isolated_calls = self
                .calls
                .borrow()
                .iter()
                .filter(|(kind, _)| kind == "isolated")
                .count();
            Ok(ProcessOutput::new(
                isolated_calls > 1,
                Vec::new(),
                Vec::new(),
            ))
        }
    }

    #[test]
    fn github_provider_comparison_rejects_different_pull_request() {
        let coordinates = parse_pr_url("https://github.com/example/project/pull/123").unwrap();
        let record = json!({
            "url": "https://github.com/other/project/pull/123",
            "number": 123,
            "baseRefOid": "a".repeat(40),
            "headRefOid": "b".repeat(40),
            "baseRefName": "main",
            "headRefName": "feature/docs"
        });
        assert!(
            resolve_provider_comparison(&coordinates, &record)
                .unwrap_err()
                .to_string()
                .contains("not the requested pull request")
        );
    }

    #[test]
    fn resolves_github_and_legacy_azure_provider_endpoints() {
        let github = parse_pr_url("https://github.com/example/project/pull/123").unwrap();
        let github_record = json!({
            "url": "https://github.com/example/project/pull/123",
            "number": 123,
            "baseRefOid": "a".repeat(40),
            "headRefOid": "b".repeat(40),
            "baseRefName": "main",
            "headRefName": "feature/docs"
        });
        let resolved = resolve_provider_comparison(&github, &github_record).unwrap();
        assert_eq!(resolved.base_commit, "a".repeat(40));
        assert_eq!(resolved.head_commit, "b".repeat(40));

        let azure = parse_pr_url(
            "https://example.visualstudio.com/DefaultCollection/Docs/_git/guide/pullrequest/9",
        )
        .unwrap();
        let azure_record = json!({
            "pullRequestId": 9,
            "repository": {
                "name": "guide",
                "remoteUrl": "https://example.visualstudio.com/DefaultCollection/Docs/_git/guide",
                "project": {"name": "Docs"}
            },
            "lastMergeTargetCommit": {"commitId": "a".repeat(40)},
            "lastMergeSourceCommit": {"commitId": "b".repeat(40)},
            "targetRefName": "refs/heads/main",
            "sourceRefName": "refs/heads/feature/docs"
        });
        resolve_provider_comparison(&azure, &azure_record).unwrap();
    }

    #[test]
    fn rejects_cross_organization_and_generated_merge_ado_records() {
        let coordinates =
            parse_pr_url("https://one.visualstudio.com/Docs/_git/guide/pullrequest/9").unwrap();
        let record = json!({
            "pullRequestId": 9,
            "repository": {
                "name": "guide",
                "remoteUrl": "https://two.visualstudio.com/Docs/_git/guide",
                "project": {"name": "Docs"}
            },
            "lastMergeTargetCommit": {"commitId": "a".repeat(40)},
            "lastMergeSourceCommit": {"commitId": "b".repeat(40)},
            "targetRefName": "refs/heads/main",
            "sourceRefName": "refs/heads/feature/docs",
            "lastMergeCommit": {"commitId": "a".repeat(40)}
        });
        resolve_provider_comparison(&coordinates, &record).unwrap_err();
    }

    #[test]
    fn rejects_generated_azure_merge_commit_when_repository_matches() {
        let coordinates =
            parse_pr_url("https://one.visualstudio.com/Docs/_git/guide/pullrequest/9").unwrap();
        let record = json!({
            "pullRequestId": 9,
            "repository": {
                "name": "guide",
                "remoteUrl": "https://one.visualstudio.com/Docs/_git/guide",
                "project": {"name": "Docs"}
            },
            "lastMergeTargetCommit": {"commitId": "a".repeat(40)},
            "lastMergeSourceCommit": {"commitId": "b".repeat(40)},
            "targetRefName": "refs/heads/main",
            "sourceRefName": "refs/heads/feature/docs",
            "lastMergeCommit": {"commitId": "a".repeat(40)}
        });
        assert!(
            resolve_provider_comparison(&coordinates, &record)
                .unwrap_err()
                .to_string()
                .contains("generated merge commit")
        );
    }

    #[test]
    fn rejects_partial_provider_commit_identifiers() {
        let coordinates = parse_pr_url("https://github.com/example/project/pull/123").unwrap();
        let record = json!({
            "url": "https://github.com/example/project/pull/123",
            "number": 123,
            "baseRefOid": "a".repeat(39),
            "headRefOid": "b".repeat(40),
            "baseRefName": "main",
            "headRefName": "feature/docs"
        });
        assert!(
            resolve_provider_comparison(&coordinates, &record)
                .unwrap_err()
                .to_string()
                .contains("full Git object ID")
        );
    }
}

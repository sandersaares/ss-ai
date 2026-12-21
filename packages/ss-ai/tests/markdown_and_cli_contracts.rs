//! Keeps skill Markdown examples and CLI recipes aligned with production contracts.

#![allow(
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::format_collect,
    clippy::arithmetic_side_effects,
    clippy::string_slice,
    clippy::range_plus_one,
    clippy::while_let_loop,
    reason = "The integration test parses bounded repository-owned Markdown fixture text"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use jsonschema::draft202012;
use serde_json::{Value, json};
use ss_ai::parse_command_args;
use ss_ai_assessment::FocusAreaBatchVerdictInput;
use ss_ai_review_workflow::contracts::{
    FilterDecision, ReviewerAttempt, ReviewerInput, WriteupAttempt,
};
use ss_ai_review_workflow::focus_area_groups::FocusAreaGroups;
use ss_ai_review_workflow::learning::{ApprovedLearningPlan, LearningProposals};
use ss_ai_review_workflow::worker_input::phase_skill_documents;
use ss_ai_review_workflow::workflow_input::MergeClusterOutcomeFile;
use tempfile::tempdir;

/// Counts the independently checked Markdown contract surfaces.
#[derive(Default)]
struct Coverage {
    markdown_files: usize,
    json_blocks: usize,
    path_references: usize,
    cli_invocations: usize,
    cli_argument_variants: usize,
    text_fenced_cli_invocations: usize,
    text_fenced_cli_files: usize,
}

/// Retains one fenced block with its language and source coordinates.
struct Fence {
    language: String,
    body: String,
    start_line: usize,
    previous_line: String,
}

/// Captures one parsed Markdown heading and its bounded section.
struct MarkdownHeading {
    level: usize,
    line: usize,
    slug: String,
    body_non_empty: bool,
}

/// Captures one local Markdown link outside fenced code and inline code.
struct MarkdownLink {
    line: usize,
    destination: String,
}

/// Captures one inline-code token that may name a checked-in Markdown document.
struct MarkdownCodeSpan {
    line: usize,
    text: String,
}

/// Bounds one directly composed worker dispatch to its own delivered inputs.
struct MarkdownDirectDispatch {
    name: String,
    start_line: usize,
    end_line: usize,
}

/// Keeps the structural Markdown facts used by cross-document validation.
struct MarkdownDocument {
    path: PathBuf,
    headings: Vec<MarkdownHeading>,
    links: Vec<MarkdownLink>,
    code_spans: Vec<MarkdownCodeSpan>,
    direct_dispatches: Vec<MarkdownDirectDispatch>,
}

/// Validates every durable skill contract and reports deterministic coverage.
#[test]
fn skill_markdown_matches_generated_contracts_and_production_cli() {
    let repository_root = repository_root();
    let skills_root = repository_root.join("skills");
    let mut markdown_paths = Vec::new();
    collect_markdown(&skills_root, &mut markdown_paths);
    collect_markdown(&repository_root.join("agents"), &mut markdown_paths);
    markdown_paths.sort();
    let documents = markdown_paths
        .iter()
        .map(|path| {
            parse_markdown_document(
                path.clone(),
                &fs::read_to_string(path).expect("Markdown is valid UTF-8"),
            )
        })
        .collect::<Vec<_>>();
    validate_reference_contract(&repository_root, &documents)
        .unwrap_or_else(|error| panic!("{error}"));

    let mut coverage = Coverage {
        markdown_files: markdown_paths.len(),
        ..Coverage::default()
    };
    for path in markdown_paths {
        validate_markdown(&repository_root, &path, &mut coverage);
    }

    validate_shard_semantics();
    eprintln!(
        "Validated {} Markdown files, {} JSON blocks, {} paths, {} CLI invocations ({} across {} text-fenced files), and {} CLI argument variants.",
        coverage.markdown_files,
        coverage.json_blocks,
        coverage.path_references,
        coverage.cli_invocations,
        coverage.text_fenced_cli_invocations,
        coverage.text_fenced_cli_files,
        coverage.cli_argument_variants
    );
}

/// Rejects links to heading names that do not exist.
#[test]
fn rejects_missing_heading_fragment() {
    assert_reference_failure(
        "[policy](policy.md#missing)\n",
        "## Present\n\nPolicy body.\n",
        "occurs 0 times",
    );
}

/// Rejects stale fragments after an authority heading is renamed.
#[test]
fn rejects_renamed_heading_fragment() {
    assert_reference_failure(
        "[policy](policy.md#old-policy)\n",
        "## New policy\n\nPolicy body.\n",
        "occurs 0 times",
    );
}

/// Rejects repeated slugs that make an authority link ambiguous.
#[test]
fn rejects_duplicate_heading_slug() {
    assert_reference_failure(
        "[policy](policy.md#policy)\n",
        "## Policy\n\nFirst body.\n\n## Policy\n\nSecond body.\n",
        "occurs 2 times",
    );
}

/// Rejects fragments whose section has no substantive body.
#[test]
fn rejects_empty_referenced_section() {
    assert_reference_failure(
        "[policy](policy.md#policy)\n",
        "## Policy\n\n<!-- reserved -->\n\n## Next\n\nBody.\n",
        "section body is empty",
    );
}

/// Rejects bare inline-code names that resolve to checked-in Markdown.
#[test]
fn rejects_bare_checked_in_markdown_reference() {
    let repository = Path::new("C:/contract-test");
    let skill = repository.join("skills/sample");
    let documents = vec![
        parse_markdown_document(
            skill.join("source.md"),
            "Use `policy.md` when assessing the output.\n",
        ),
        parse_markdown_document(skill.join("policy.md"), "## Policy\n\nPolicy body.\n"),
    ];
    let error = validate_reference_contract(repository, &documents)
        .expect_err("bare checked-in Markdown reference must fail");
    assert!(error.contains("use a Markdown link"), "{error}");
}

/// Resolves nested relative bare references outside the skill root join.
#[test]
fn rejects_document_relative_bare_nested_guide_reference() {
    let repository = Path::new("C:/contract-test");
    let skill = repository.join("skills/sample");
    let documents = vec![
        parse_markdown_document(
            skill.join("data-guides/source.md"),
            "Apply `../policy.md` when assessing the output.\n",
        ),
        parse_markdown_document(skill.join("policy.md"), "## Policy\n\nPolicy body.\n"),
    ];
    let error = validate_reference_contract(repository, &documents)
        .expect_err("nested bare reference must fail");
    assert!(error.contains("use a Markdown link"), "{error}");
}

/// Resolves an unambiguous checked-in basename cited by an agent.
#[test]
fn rejects_agent_bare_checked_in_basename_reference() {
    let repository = Path::new("C:/contract-test");
    let documents = vec![
        parse_markdown_document(
            repository.join("agents/prep.agent.md"),
            "Use `query-pr-context.md` for canonical capture access.\n",
        ),
        parse_markdown_document(
            repository.join("skills/sample/pwsh-calls/query-pr-context.md"),
            "## Query\n\nQuery body.\n",
        ),
    ];
    let error = validate_reference_contract(repository, &documents)
        .expect_err("agent basename reference must fail");
    assert!(error.contains("use a Markdown link"), "{error}");
}

/// Parses authority links whose label and destination span physical lines.
#[test]
fn rejects_broken_multiline_authority_link() {
    assert_reference_failure(
        "[policy]\n(policy.md#missing)\n",
        "## Policy\n\nPolicy body.\n",
        "occurs 0 times",
    );
}

/// Rejects a worker authority that its dispatch bundle cannot deliver.
#[test]
fn rejects_unreachable_worker_authority() {
    let root = PathBuf::from("C:/contract-test/skills/sample");
    let source = parse_markdown_document(
        root.join("review.md"),
        "[Apply this policy](policy.md#policy).\n",
    );
    let target = parse_markdown_document(root.join("policy.md"), "## Policy\n\nPolicy body.\n");
    let documents = [
        (normalize_path(&source.path), &source),
        (normalize_path(&target.path), &target),
    ]
    .into_iter()
    .collect();
    let error = validate_primary_worker_reachability(&source, &root, &documents, &BTreeSet::new())
        .expect_err("unreachable worker authority must fail");
    assert!(
        error.contains("unreachable from the worker dispatch"),
        "{error}"
    );
}

/// Fails when an otherwise valid worker delivery loses its cited authority.
#[test]
fn rejects_removed_worker_authority_delivery() {
    let root = PathBuf::from("C:/contract-test/skills/sample");
    let source = parse_markdown_document(
        root.join("review.md"),
        "[Apply this policy](policy.md#policy).\n",
    );
    let target = parse_markdown_document(root.join("policy.md"), "## Policy\n\nPolicy body.\n");
    let documents = [
        (normalize_path(&source.path), &source),
        (normalize_path(&target.path), &target),
    ]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    let delivered = BTreeSet::from([normalize_path(&target.path)]);
    validate_primary_worker_reachability(&source, &root, &documents, &delivered)
        .expect("authority reaches the worker");
    let error = validate_primary_worker_reachability(&source, &root, &documents, &BTreeSet::new())
        .expect_err("removing the cited authority must fail");
    assert!(error.contains("unreachable"), "{error}");
}

/// Guards the production adjudication delivery contract against citation loss.
#[test]
fn rejects_adjudication_delivery_without_authored_finding_content() {
    let repository = repository_root();
    let skill = normalize_path(&repository.join("skills/ss-review"));
    let phase_documents = phase_skill_documents("adjudicate").expect("valid phase");
    let documents = phase_documents
        .iter()
        .map(|path| {
            let path = skill.join(path);
            parse_markdown_document(
                path.clone(),
                &fs::read_to_string(&path).expect("phase authority is readable"),
            )
        })
        .collect::<Vec<_>>();
    let index = documents
        .iter()
        .map(|document| (normalize_path(&document.path), document))
        .collect::<BTreeMap<_, _>>();
    let source = index
        .get(&normalize_path(&skill.join("data-guides/finding-plans.md")))
        .expect("finding plans are delivered");
    let reachable = phase_documents
        .iter()
        .filter(|path| **path != "finding-writeup.md")
        .map(|path| normalize_path(&skill.join(path)))
        .collect::<BTreeSet<_>>();
    let error = validate_primary_worker_reachability(source, &skill, &index, &reachable)
        .expect_err("adjudication must deliver the cited writeup contract");
    assert!(error.contains("finding-writeup.md"), "{error}");
}

/// Rejects authority fragments proven only by another direct dispatch.
#[test]
fn rejects_direct_dispatch_authority_delivery_leakage() {
    let repository = Path::new("C:/contract-test");
    let skill = repository.join("skills/ss-review");
    let skill_document = parse_markdown_document(
        skill.join("SKILL.md"),
        "<!-- direct-dispatch: first -->\n[policy](policy.md)\n<!-- /direct-dispatch -->\n<!-- direct-dispatch: second -->\n[apply policy](policy.md#policy)\n<!-- /direct-dispatch -->\n",
    );
    let policy = parse_markdown_document(skill.join("policy.md"), "## Policy\n\nPolicy body.\n");
    let documents = [
        (normalize_path(&skill_document.path), &skill_document),
        (normalize_path(&policy.path), &policy),
    ]
    .into_iter()
    .collect();
    let error = validate_skill_phase_dispatch_authorities(&documents)
        .expect_err("authority from another dispatch must not satisfy delivery");
    assert!(error.contains("same dispatch inputs"), "{error}");
}

/// Keeps comment markers inside fenced code from changing later Markdown state.
#[test]
fn fenced_html_comment_does_not_hide_following_authority_link() {
    let parsed = parse_markdown_document(
        PathBuf::from("source.md"),
        "````text\n<!-- unclosed\n````\n[policy](policy.md#policy)\n",
    );
    assert_eq!(parsed.links.len(), 1);
    assert_eq!(parsed.links[0].destination, "policy.md#policy");
}

/// Ignores fence openers inside an active HTML comment until its terminator.
#[test]
fn html_comment_fence_opener_does_not_swallow_following_link() {
    let parsed = parse_markdown_document(
        PathBuf::from("source.md"),
        "<!--\n```text\n[hidden](hidden.md)\n-->\n[visible](visible.md)\n",
    );
    assert_eq!(parsed.links.len(), 1);
    assert_eq!(parsed.links[0].destination, "visible.md");
}

/// Requires a same-character, sufficiently long, whitespace-only fence close.
#[test]
fn invalid_fence_close_keeps_following_text_in_code_block() {
    let parsed = parse_markdown_document(
        PathBuf::from("source.md"),
        "```text\n[hidden](hidden.md)\n``` trailing text\n[still hidden](still-hidden.md)\n```\n[visible](visible.md)\n",
    );
    assert_eq!(parsed.links.len(), 1);
    assert_eq!(parsed.links[0].destination, "visible.md");
}

/// Preserves content bounded by equal-length multi-backtick runs.
#[test]
fn parses_equal_length_inline_code_runs() {
    let parsed = parse_markdown_document(
        PathBuf::from("source.md"),
        "Use ``review.md`` when citing the template.\n",
    );
    assert_eq!(parsed.code_spans.len(), 1);
    assert_eq!(parsed.code_spans[0].text, "review.md");
}

/// Ignores comment markers in inline code while retaining real comment boundaries.
#[test]
fn inline_code_comment_marker_does_not_open_html_comment() {
    let parsed = parse_markdown_document(
        PathBuf::from("source.md"),
        "Use `<!--` and ``a <!-- b`` as literal code.\n<!-- [hidden](hidden.md) -->\n[visible](visible.md)\n",
    );
    assert_eq!(parsed.code_spans.len(), 2);
    assert_eq!(parsed.links.len(), 1);
    assert_eq!(parsed.links[0].destination, "visible.md");
}

/// Runs one synthetic authority-link case through the pure Markdown validator.
fn assert_reference_failure(source: &str, target: &str, expected: &str) {
    let repository = Path::new("C:/contract-test");
    let skill = repository.join("skills/sample");
    let documents = vec![
        parse_markdown_document(skill.join("source.md"), source),
        parse_markdown_document(skill.join("policy.md"), target),
    ];
    let error = validate_reference_contract(repository, &documents)
        .expect_err("invalid authority link must fail");
    assert!(error.contains(expected), "{error}");
}

/// Executes recipe commands far enough to validate stateful producer-consumer boundaries.
#[test]
fn worker_preparation_recipes_execute_against_real_session_state() {
    let workspace = tempdir().expect("temporary recipe workspace");
    let session = workspace.path().join("session with spaces");
    let source = workspace.path().join("source");
    fs::create_dir_all(&session).expect("recipe session");
    fs::create_dir_all(&source).expect("recipe source");
    fs::write(source.join("sample.rs"), "pub fn sample() {}\n").expect("recipe source file");
    let prepared = run_recipe_command(
        &[
            "workflow".to_owned(),
            "prepare-source".to_owned(),
            "--session-state".to_owned(),
            session.to_string_lossy().into_owned(),
            "--kind".to_owned(),
            "directorySnapshot".to_owned(),
            "--source-root".to_owned(),
            source.to_string_lossy().into_owned(),
        ],
        true,
    );
    let prepared: Value = serde_json::from_slice(&prepared).expect("prepare-source output");
    assert!(prepared.is_object());
    let source_record: Value = serde_json::from_slice(
        &fs::read(session.join("review-source.json")).expect("review source record"),
    )
    .expect("review source JSON");
    assert!(source_record["generation"].as_u64().is_some());

    let scope = workspace.path().join("scope.md");
    fs::write(&scope, "Review the selected source.\n").expect("recipe scope");
    fs::write(
        session.join("references.md"),
        "References are authoritative.\n",
    )
    .expect("recipe references");
    let context = workspace.path().join("pr-context.json");
    let mut context_value: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/ss-review-query-capture.json"
    ))
    .expect("recipe PR context");
    context_value["pullRequestUrl"] = json!("https://github.com/example/widgets/pull/1");
    context_value["repositoryUrl"] = json!("https://github.com/example/widgets");
    fs::write(
        &context,
        serde_json::to_vec_pretty(&context_value).expect("recipe context JSON"),
    )
    .expect("recipe context");
    fs::copy(&context, session.join("pr-context.json")).expect("discoverable recipe context");

    let skill_root = repository_root().join("skills/ss-review");
    let assignment_recipe =
        recipe_commands(&skill_root.join("pwsh-calls/prepare-worker-assignment.md"))
            .into_iter()
            .find(|command| command.contains("workflow worker-assignment"))
            .expect("worker assignment recipe");
    let output = workspace.path().join("overview assignment");
    let assignment_arguments = recipe_arguments(
        &assignment_recipe,
        &[
            ("{{PHASE}}", "overview"),
            ("{{SESSION_STATE}}", session.to_string_lossy().as_ref()),
            ("{{SCOPE_PATH}}", scope.to_string_lossy().as_ref()),
            ("{{OUTPUT_DIRECTORY}}", output.to_string_lossy().as_ref()),
            ("{{ATTEMPT_DIRECTORY}}", output.to_string_lossy().as_ref()),
            ("{{SKILL_ROOT}}", skill_root.to_string_lossy().as_ref()),
        ],
        &["--scope-path"],
    );
    let assignment: Value =
        serde_json::from_slice(&run_recipe_command(&assignment_arguments, true))
            .expect("worker assignment output");
    let assignment_path = Path::new(
        assignment["assignmentPath"]
            .as_str()
            .expect("assignment output path"),
    );
    let assignment: Value =
        serde_json::from_slice(&fs::read(assignment_path).expect("assignment bytes"))
            .expect("assignment JSON");
    assert_eq!(
        Path::new(
            assignment["contextPath"]
                .as_str()
                .expect("auto-discovered context")
        )
        .canonicalize()
        .expect("assignment context"),
        session
            .join("pr-context.json")
            .canonicalize()
            .expect("session context")
    );

    fs::write(session.join("pr-context.json"), b"{\"schemaVersion\":999}")
        .expect("malformed discovered capture");
    run_recipe_command(&assignment_arguments, false);

    for recipe in [
        "prepare-filter-workers.md",
        "prepare-review-workers.md",
        "prepare-writeup-workers.md",
        "prepare-writeup-assignments.md",
        "prepare-adjudicator-assignments.md",
    ] {
        let command = recipe_commands(&skill_root.join("pwsh-calls").join(recipe))
            .into_iter()
            .next()
            .expect("preparation recipe command");
        let arguments = recipe_arguments(
            &command,
            &[
                ("{{MANIFEST_PATH}}", "missing-manifest.json"),
                ("{{FILTER_MANIFEST_PATH}}", "missing-filter-manifest.json"),
                ("{{CANDIDATES_PATH}}", "missing-candidates.json"),
                ("{{SESSION_STATE}}", session.to_string_lossy().as_ref()),
                ("{{OUTPUT_DIRECTORY}}", output.to_string_lossy().as_ref()),
                ("{{SKILL_ROOT}}", skill_root.to_string_lossy().as_ref()),
                ("{{ITEM}}", "reviewer-001:writeup-001"),
            ],
            &[],
        );
        let output = run_recipe_command(&arguments, false);
        assert_stateful_handler_failure(&output, recipe);
    }
}

fn assert_stateful_handler_failure(output: &[u8], recipe: &str) {
    let stderr = String::from_utf8_lossy(output);
    assert!(
        !stderr.contains("Usage:") && !stderr.contains("unexpected argument"),
        "{recipe} failed in Clap argument parsing: {stderr}"
    );
    let (kind, message) = stderr
        .trim()
        .split_once(": ")
        .unwrap_or_else(|| panic!("{recipe} did not emit a classified handler error: {stderr}"));
    assert!(
        matches!(
            kind,
            "invalidInput" | "invalidState" | "incompleteState" | "io"
        ),
        "{recipe} emitted an unexpected error classification: {stderr}"
    );
    assert!(
        !message.trim().is_empty(),
        "{recipe} emitted a handler error without a message"
    );
}

fn recipe_commands(path: &Path) -> Vec<String> {
    fences(&fs::read_to_string(path).expect("recipe Markdown"))
        .into_iter()
        .flat_map(|fence| cli_commands(&fence.body))
        .collect()
}

fn recipe_arguments(
    command: &str,
    replacements: &[(&str, &str)],
    included_flags: &[&str],
) -> Vec<String> {
    let selected = optional_groups(command)
        .iter()
        .enumerate()
        .filter_map(|(index, group)| {
            included_flags
                .iter()
                .any(|flag| group.contains(flag))
                .then_some(index)
        })
        .collect();
    let rendered = render_optional_groups(command, &selected);
    let mut rendered = rendered;
    for (placeholder, replacement) in replacements {
        rendered = rendered.replace(placeholder, &replacement.replace('\\', "/"));
    }
    shell_tokens(&normalize_command(&rendered))[1..].to_vec()
}

fn run_recipe_command(arguments: &[String], expected_success: bool) -> Vec<u8> {
    if !expected_success {
        parse_command_args(std::iter::once("ss-ai").chain(arguments.iter().map(String::as_str)))
            .unwrap_or_else(|error| {
                panic!("negative recipe failed in Clap argument parsing: {arguments:?}: {error}")
            });
    }

    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(arguments)
        .output()
        .expect("run recipe command");
    assert_eq!(
        output.status.success(),
        expected_success,
        "recipe failed unexpectedly: {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if expected_success {
        output.stdout
    } else {
        output.stderr
    }
}

/// Parses Markdown structure without interpreting fenced examples as workflow text.
fn parse_markdown_document(path: PathBuf, markdown: &str) -> MarkdownDocument {
    let mut headings = Vec::new();
    let mut substantive_lines = Vec::new();
    let mut fence_marker: Option<(char, usize)> = None;
    let mut inside_html_comment = false;
    let mut visible_document = String::new();
    let mut direct_dispatches = Vec::new();
    let mut open_dispatch: Option<(String, usize)> = None;

    for (index, raw_line) in markdown.lines().enumerate() {
        let line_number = index + 1;
        let trimmed = raw_line.trim_start();
        if let Some((marker, length)) = fence_marker {
            if fence_end(trimmed, marker, length) {
                fence_marker = None;
            }
            // Fenced text is completely isolated from Markdown and comment state.
            visible_document.push('\n');
            substantive_lines.push(false);
            continue;
        }
        if !inside_html_comment && let Some(marker) = fence_start(trimmed) {
            fence_marker = Some(marker);
            visible_document.push('\n');
            substantive_lines.push(false);
            continue;
        }

        if let Some(name) = direct_dispatch_start(raw_line) {
            open_dispatch = Some((name, line_number));
        } else if direct_dispatch_end(raw_line) {
            if let Some((name, start_line)) = open_dispatch.take() {
                direct_dispatches.push(MarkdownDirectDispatch {
                    name,
                    start_line,
                    end_line: line_number,
                });
            }
        }

        let (visible, in_comment) = remove_html_comments(raw_line, inside_html_comment);
        inside_html_comment = in_comment;
        let visible_trimmed = visible.trim();
        substantive_lines.push(!visible_trimmed.is_empty());
        if let Some((level, heading)) = atx_heading(visible_trimmed) {
            headings.push(MarkdownHeading {
                level,
                line: line_number,
                slug: heading_slug(heading),
                body_non_empty: false,
            });
            substantive_lines[line_number - 1] = false;
        }
        visible_document.push_str(&visible);
        visible_document.push('\n');
    }

    if let Some((name, start_line)) = open_dispatch {
        direct_dispatches.push(MarkdownDirectDispatch {
            name,
            start_line,
            end_line: substantive_lines.len().saturating_add(1),
        });
    }

    let (links, code_spans) = markdown_tokens(&visible_document);

    for heading_index in 0..headings.len() {
        let heading = &headings[heading_index];
        let start = heading.line;
        let end = headings[heading_index + 1..]
            .iter()
            .find(|candidate| candidate.level <= heading.level)
            .map_or(substantive_lines.len(), |candidate| candidate.line - 1);
        let body_non_empty = substantive_lines[start..end].contains(&true);
        headings[heading_index].body_non_empty = body_non_empty;
    }

    MarkdownDocument {
        path,
        headings,
        links,
        code_spans,
        direct_dispatches,
    }
}

/// Identifies a GFM-style backtick or tilde fence.
fn fence_start(line: &str) -> Option<(char, usize)> {
    let marker = line.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let length = line
        .chars()
        .take_while(|candidate| *candidate == marker)
        .count();
    (length >= 3).then_some((marker, length))
}

/// Recognizes a valid CommonMark closing fence.
fn fence_end(line: &str, marker: char, opening_length: usize) -> bool {
    let length = line
        .chars()
        .take_while(|candidate| *candidate == marker)
        .count();
    length >= opening_length && line.chars().skip(length).all(char::is_whitespace)
}

/// Extracts the stable name from a direct-dispatch boundary.
fn direct_dispatch_start(line: &str) -> Option<String> {
    line.trim()
        .strip_prefix("<!-- direct-dispatch: ")
        .and_then(|value| value.strip_suffix(" -->"))
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

/// Recognizes the end of a direct-dispatch block.
fn direct_dispatch_end(line: &str) -> bool {
    line.trim() == "<!-- /direct-dispatch -->"
}

/// Removes HTML comments while ignoring markers inside inline code.
fn remove_html_comments(line: &str, mut inside_comment: bool) -> (String, bool) {
    let mut visible = String::new();
    let mut remainder = line;
    let code_ranges = inline_code_ranges(line);
    let mut offset = 0;
    loop {
        if inside_comment {
            let Some(end) = remainder.find("-->") else {
                return (visible, true);
            };
            offset += end + 3;
            remainder = &remainder[end + 3..];
            inside_comment = false;
            continue;
        }
        let Some(start) = (loop {
            let Some(relative) = remainder.find("<!--") else {
                break None;
            };
            let start = offset + relative;
            if !contains_offset(&code_ranges, start) {
                break Some(relative);
            }
            let skipped = relative + 4;
            visible.push_str(&remainder[..skipped]);
            offset += skipped;
            remainder = &remainder[skipped..];
        }) else {
            visible.push_str(remainder);
            return (visible, false);
        };
        visible.push_str(&remainder[..start]);
        offset += start + 4;
        remainder = &remainder[start + 4..];
        inside_comment = true;
    }
}

/// Extracts an ATX heading and its level.
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let remainder = &line[hashes..];
    if !remainder.is_empty() && !remainder.starts_with(char::is_whitespace) {
        return None;
    }
    Some((hashes, remainder.trim().trim_end_matches([' ', '#']).trim()))
}

/// Produces the GitHub-compatible anchor slug used by authority links.
fn heading_slug(heading: &str) -> String {
    let mut plain = String::new();
    let mut remainder = heading;
    while !remainder.is_empty() {
        if let Some(text) = remainder.strip_prefix('`') {
            let close = text.find('`').unwrap_or(text.len());
            plain.push_str(&text[..close]);
            remainder = &text[close..];
            if let Some(rest) = remainder.strip_prefix('`') {
                remainder = rest;
            }
            continue;
        }
        if let Some(after_open) = remainder.strip_prefix('[') {
            let Some(close) = after_open.find(']') else {
                plain.push('[');
                remainder = after_open;
                continue;
            };
            plain.push_str(&after_open[..close]);
            remainder = &after_open[close + 1..];
            if let Some(after_destination) = remainder.strip_prefix('(') {
                if let Some(close_destination) = after_destination.find(')') {
                    remainder = &after_destination[close_destination + 1..];
                }
            }
            continue;
        }
        let ch = remainder.chars().next().expect("nonempty remainder");
        remainder = &remainder[ch.len_utf8()..];
        if ch != '*' {
            plain.push(ch);
        }
    }

    plain
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
                Some(ch)
            } else if ch.is_whitespace() {
                Some('-')
            } else {
                None
            }
        })
        .collect()
}

/// Extracts links and code spans while ignoring link syntax inside inline code.
fn markdown_tokens(markdown: &str) -> (Vec<MarkdownLink>, Vec<MarkdownCodeSpan>) {
    let code_ranges = inline_code_ranges(markdown);
    let spans = code_ranges
        .iter()
        .map(|range| MarkdownCodeSpan {
            line: line_at(markdown, range.start),
            text: markdown[range.clone()].to_owned(),
        })
        .collect::<Vec<_>>();
    let mut links = Vec::new();
    let mut cursor = 0;
    let mut link_ranges = Vec::new();
    while let Some(relative_open) = markdown[cursor..].find('[') {
        let open = cursor + relative_open;
        if contains_offset(&code_ranges, open) {
            cursor = open + 1;
            continue;
        }
        let Some(relative_close_label) = markdown[open + 1..].find(']') else {
            cursor = open + 1;
            continue;
        };
        let close_label = open + 1 + relative_close_label;
        let mut destination_open = close_label + 1;
        while destination_open < markdown.len()
            && markdown[destination_open..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace)
        {
            destination_open += markdown[destination_open..]
                .chars()
                .next()
                .expect("destination cursor is in bounds")
                .len_utf8();
        }
        if markdown.as_bytes().get(destination_open) != Some(&b'(') {
            cursor = close_label + 1;
            continue;
        }
        let destination_start = destination_open + 1;
        let Some(relative_end) = markdown[destination_start..].find(')') else {
            cursor = destination_start;
            continue;
        };
        let end = destination_start + relative_end;
        let destination = markdown[destination_start..end]
            .split_once(" \"")
            .map_or(&markdown[destination_start..end], |(target, _)| target);
        links.push(MarkdownLink {
            line: line_at(markdown, open),
            destination: destination.trim().trim_matches(['<', '>']).to_owned(),
        });
        link_ranges.push(open..=end);
        cursor = end + 1;
    }

    let spans = spans
        .into_iter()
        .zip(code_ranges)
        .filter_map(|(span, range)| {
            (!link_ranges
                .iter()
                .any(|link| *link.start() <= range.start && range.end <= *link.end()))
            .then_some(span)
        })
        .collect();
    (links, spans)
}

/// Returns the one-based line containing one byte offset.
fn line_at(text: &str, offset: usize) -> usize {
    text[..offset].bytes().filter(|byte| *byte == b'\n').count() + 1
}

/// Finds equal-length backtick inline-code spans and their byte ranges.
fn inline_code_ranges(line: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(relative_start) = line[cursor..].find('`') {
        let start = cursor + relative_start;
        let length = line[start..]
            .chars()
            .take_while(|character| *character == '`')
            .count();
        let content_start = start + length;
        let mut search = content_start;
        let Some(end) = (loop {
            let Some(relative_close) = line[search..].find('`') else {
                break None;
            };
            let candidate = search + relative_close;
            let close_length = line[candidate..]
                .chars()
                .take_while(|character| *character == '`')
                .count();
            if close_length == length {
                break Some(candidate);
            }
            search = candidate + close_length;
        }) else {
            cursor = content_start;
            continue;
        };
        if end > content_start {
            ranges.push(content_start..end);
        };
        cursor = end + length;
    }
    ranges
}

/// Checks whether a byte offset belongs to one inline-code span.
fn contains_offset(ranges: &[std::ops::Range<usize>], offset: usize) -> bool {
    ranges.iter().any(|range| range.contains(&offset))
}

/// Validates anchor identity, section substance, bare references, and worker reachability.
fn validate_reference_contract(
    repository_root: &Path,
    documents: &[MarkdownDocument],
) -> Result<(), String> {
    let documents = documents
        .iter()
        .map(|document| (normalize_path(&document.path), document))
        .collect::<BTreeMap<_, _>>();

    for document in documents.values() {
        validate_document_anchors(document, &documents)?;
        validate_bare_document_references(repository_root, document, &documents)?;
    }
    validate_skill_phase_dispatch_authorities(&documents)?;
    validate_worker_authority_reachability(repository_root, &documents)
}

/// Validates all fragment links in one parsed document.
fn validate_document_anchors(
    source: &MarkdownDocument,
    documents: &BTreeMap<PathBuf, &MarkdownDocument>,
) -> Result<(), String> {
    for link in &source.links {
        let destination = link.destination.as_str();
        let Some((target_text, fragment)) = destination.split_once('#') else {
            continue;
        };
        let target = if target_text.is_empty() {
            normalize_path(&source.path)
        } else if destination.starts_with('/')
            || destination.contains("://")
            || destination.starts_with("mailto:")
        {
            continue;
        } else {
            normalize_path(
                &source
                    .path
                    .parent()
                    .expect("Markdown has a parent")
                    .join(target_text),
            )
        };
        let target_document = documents.get(&target).ok_or_else(|| {
            format!(
                "{}:{} references heading fragment in unscanned Markdown target {}",
                source.path.display(),
                link.line,
                target.display()
            )
        })?;
        let matches = target_document
            .headings
            .iter()
            .filter(|heading| heading.slug == fragment)
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(format!(
                "{}:{} references #{} in {}, but that slug occurs {} times",
                source.path.display(),
                link.line,
                fragment,
                target.display(),
                matches.len()
            ));
        }
        if !matches[0].body_non_empty {
            return Err(format!(
                "{}:{} references #{} in {}, but its section body is empty",
                source.path.display(),
                link.line,
                fragment,
                target.display()
            ));
        }
    }
    Ok(())
}

/// Rejects inline-code references when the named checked-in Markdown file exists.
fn validate_bare_document_references(
    repository_root: &Path,
    source: &MarkdownDocument,
    documents: &BTreeMap<PathBuf, &MarkdownDocument>,
) -> Result<(), String> {
    let Some(root) = authority_root(repository_root, &source.path) else {
        return Ok(());
    };
    for span in &source.code_spans {
        let token = span.text.trim();
        if token.is_empty()
            || token.chars().any(char::is_whitespace)
            || token.contains(['{', '}', '$', '<', '>'])
        {
            continue;
        }
        let token = token.strip_prefix("./").unwrap_or(token);
        let (path, _) = token.split_once('#').unwrap_or((token, ""));
        if !path.ends_with(".md") {
            continue;
        }
        let relative_target = normalize_path(
            &source
                .path
                .parent()
                .expect("Markdown document has a parent")
                .join(path),
        );
        let root_target = normalize_path(&root.join(path));
        let basename = Path::new(path).file_name();
        let basename_matches = documents
            .keys()
            .filter(|candidate| {
                candidate.file_name() == basename
                    && bare_reference_scope(repository_root, &source.path, candidate)
            })
            .cloned()
            .collect::<BTreeSet<_>>();
        let resolves = documents.contains_key(&relative_target)
            || documents.contains_key(&root_target)
            || basename_matches.len() == 1;
        if resolves {
            return Err(format!(
                "{}:{} uses bare inline-code Markdown reference `{token}`; use a Markdown link with an explicit heading fragment when citing a rule",
                source.path.display(),
                span.line
            ));
        }
    }
    Ok(())
}

/// Limits basename lookup to the authority scope that an agent or skill can cite.
fn bare_reference_scope(repository_root: &Path, source: &Path, candidate: &Path) -> bool {
    if source.starts_with(&repository_root.join("agents")) {
        return true;
    }
    authority_root(repository_root, source).is_some_and(|root| candidate.starts_with(root))
}

/// Confirms worker guidance can reach every linked non-recipe authority.
fn validate_worker_authority_reachability(
    repository_root: &Path,
    documents: &BTreeMap<PathBuf, &MarkdownDocument>,
) -> Result<(), String> {
    let skill_root = normalize_path(&repository_root.join("skills/ss-review"));
    for phase in [
        "references",
        "focusAreas",
        "overview",
        "filter",
        "review",
        "writeup",
        "adjudicate",
        "autoApprove",
    ] {
        let delivered = phase_skill_documents(phase)
            .map_err(|error| error.to_string())?
            .iter()
            .map(|path| normalize_path(&skill_root.join(path)))
            .collect::<BTreeSet<_>>();
        for path in &delivered {
            let document = documents
                .get(path)
                .ok_or_else(|| format!("missing delivered worker authority {}", path.display()))?;
            validate_primary_worker_reachability(document, &skill_root, documents, &delivered)?;
        }
    }
    Ok(())
}

/// Ensures `SKILL.md` rule citations are backed by phase dispatch inputs.
fn validate_skill_phase_dispatch_authorities(
    documents: &BTreeMap<PathBuf, &MarkdownDocument>,
) -> Result<(), String> {
    let Some(skill) = documents.values().find(|document| {
        document
            .path
            .file_name()
            .is_some_and(|name| name == "SKILL.md")
            && document
                .path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "ss-review")
    }) else {
        return Ok(());
    };
    for dispatch in &skill.direct_dispatches {
        let supplied = skill
            .links
            .iter()
            .filter(|link| {
                link.line >= dispatch.start_line
                    && link.line < dispatch.end_line
                    && !link.destination.contains('#')
            })
            .map(|link| link.destination.as_str())
            .collect::<BTreeSet<_>>();
        for link in &skill.links {
            let Some((target, _)) = link
                .destination
                .split_once('#')
                .filter(|_| link.line >= dispatch.start_line && link.line < dispatch.end_line)
            else {
                continue;
            };
            if target.is_empty() || supplied.contains(target) {
                continue;
            }
            let target_path = normalize_path(
                &skill
                    .path
                    .parent()
                    .expect("SKILL.md has a parent")
                    .join(target),
            );
            if target_path
                .extension()
                .is_some_and(|extension| extension != "md")
            {
                continue;
            }
            if !documents.contains_key(&target_path) {
                continue;
            }
            return Err(format!(
                "{}:{} dispatch '{}' cites {target} as authority without listing that authority in the same dispatch inputs",
                skill.path.display(),
                link.line,
                dispatch.name
            ));
        }
    }
    Ok(())
}

/// Applies the reachability invariant to one synthetic or checked-in worker prompt.
fn validate_primary_worker_reachability(
    source: &MarkdownDocument,
    skill_root: &Path,
    documents: &BTreeMap<PathBuf, &MarkdownDocument>,
    reachable: &BTreeSet<PathBuf>,
) -> Result<(), String> {
    for link in &source.links {
        let destination = link.destination.split('#').next().unwrap_or_default();
        if destination.is_empty()
            || destination.contains("://")
            || destination.starts_with("mailto:")
        {
            continue;
        }
        let target = normalize_path(
            &source
                .path
                .parent()
                .expect("worker guidance has a parent")
                .join(destination),
        );
        if !documents.contains_key(&target)
            || destination.starts_with("pwsh-calls/")
            || destination.contains("/pwsh-calls/")
            || destination.starts_with("tool-calls/")
            || destination.contains("/tool-calls/")
        {
            continue;
        }
        if !target.starts_with(skill_root) || reachable.contains(&target) {
            continue;
        }
        return Err(format!(
            "{}:{} links checked-in authority {} that is unreachable from the worker dispatch",
            source.path.display(),
            link.line,
            target.display()
        ));
    }
    Ok(())
}

/// Resolves the skill-wide or agent-wide root used for checked-in references.
fn authority_root(repository_root: &Path, markdown_path: &Path) -> Option<PathBuf> {
    let skills = repository_root.join("skills");
    if let Ok(relative) = markdown_path.strip_prefix(&skills) {
        let skill = relative.components().next()?.as_os_str();
        return Some(skills.join(skill));
    }
    let agents = repository_root.join("agents");
    markdown_path.starts_with(&agents).then_some(agents)
}

/// Removes `.` and `..` components without requiring the target to exist.
fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                _ = output.pop();
            }
            _ => output.push(component.as_os_str()),
        }
    }
    output
}

/// Walks the checkout without creating mutable test data.
fn collect_markdown(directory: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("skill directory is readable") {
        let path = entry.expect("skill directory entry is readable").path();
        if path.is_dir() {
            collect_markdown(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            output.push(path);
        }
    }
}

/// Applies the JSON, path, and command contracts to one Markdown document.
fn validate_markdown(repository_root: &Path, path: &Path, coverage: &mut Coverage) {
    let contents = fs::read_to_string(path).expect("Markdown is valid UTF-8");
    validate_paths(repository_root, path, &contents, coverage);

    let skill_root = skill_root(repository_root, path);
    let mut has_text_fenced_cli = false;
    for fence in fences(&contents) {
        if fence.language == "json" {
            coverage.json_blocks += 1;
            validate_json_block(&skill_root, path, &fence);
        }
        if !matches!(fence.language.as_str(), "json" | "yaml" | "mermaid") {
            for command in cli_commands(&fence.body) {
                coverage.cli_invocations += 1;
                if fence.language == "text" {
                    coverage.text_fenced_cli_invocations += 1;
                    has_text_fenced_cli = true;
                }
                for arguments in cli_argument_variants(&command) {
                    coverage.cli_argument_variants += 1;
                    parse_command_args(&arguments).unwrap_or_else(|error| {
                        panic!(
                            "{}:{} contains an invalid CLI command {arguments:?}: {error}",
                            path.display(),
                            fence.start_line
                        )
                    });
                }
            }
        }
    }
    if has_text_fenced_cli {
        coverage.text_fenced_cli_files += 1;
    }
}

/// Validates every Markdown link and recognized skill-root-relative reference.
fn validate_paths(
    repository_root: &Path,
    markdown_path: &Path,
    contents: &str,
    coverage: &mut Coverage,
) {
    let mut references = BTreeSet::new();
    for link in parse_markdown_document(markdown_path.to_path_buf(), contents).links {
        if let Some(path) = local_link_target(&link.destination) {
            references.insert(
                markdown_path
                    .parent()
                    .expect("Markdown has parent")
                    .join(path),
            );
        }
    }

    let root = skill_root(repository_root, markdown_path);
    for prefix in ["schemas/", "data-guides/", "pwsh-calls/", "tool-calls/"] {
        for reference in rooted_references(contents, prefix) {
            references.insert(root.join(reference));
        }
    }

    for reference in references {
        coverage.path_references += 1;
        let reference = strip_fragment(reference);
        assert!(
            reference.exists(),
            "{} references missing path {}",
            markdown_path.display(),
            reference.display()
        );
    }
}

/// Converts a Markdown destination into an existing checkout-relative target.
fn local_link_target(destination: &str) -> Option<&str> {
    let destination = destination.trim().trim_matches(['<', '>']);
    if destination.is_empty()
        || destination.starts_with('#')
        || destination.starts_with('/')
        || destination.contains("://")
        || destination.starts_with("mailto:")
        || destination.contains("{{")
        || destination.chars().any(char::is_whitespace)
    {
        None
    } else {
        Some(destination)
    }
}

/// Finds bounded path tokens under a recognized skill-relative directory.
fn rooted_references(markdown: &str, prefix: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut remainder = markdown;
    while let Some(start) = remainder.find(prefix) {
        if start > 0
            && remainder[..start]
                .chars()
                .next_back()
                .is_some_and(|ch| matches!(ch, '/' | '\\'))
        {
            remainder = &remainder[start + prefix.len()..];
            continue;
        }
        let end = remainder[start + prefix.len()..]
            .find(|ch: char| !is_path_character(ch))
            .map_or(remainder.len(), |offset| start + prefix.len() + offset);
        let mut reference = remainder[start..end].trim_end_matches(['.', ',', ';', ':']);
        if let Some((path, _)) = reference.split_once('#') {
            reference = path;
        }
        if reference.len() > prefix.len() {
            found.insert(reference.to_owned());
        }
        remainder = &remainder[end..];
    }
    found
}

/// Identifies characters that can occur in the repository's Markdown path tokens.
fn is_path_character(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '/' | '\\' | '-' | '_' | '.' | '#')
}

/// Removes a Markdown heading fragment before checking the filesystem.
fn strip_fragment(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let Some((path, _)) = text.split_once('#') else {
        return path;
    };
    PathBuf::from(path)
}

/// Resolves the root owned by one installed skill.
fn skill_root(repository_root: &Path, markdown_path: &Path) -> PathBuf {
    if markdown_path.starts_with(repository_root.join("agents")) {
        return repository_root.join("agents");
    }
    let relative = markdown_path
        .strip_prefix(repository_root.join("skills"))
        .expect("Markdown belongs below skills or agents");
    let skill = relative
        .components()
        .next()
        .expect("Markdown has a skill directory")
        .as_os_str();
    repository_root.join("skills").join(skill)
}

/// Enumerates fenced Markdown blocks without interpreting untrusted Markdown as markup.
fn fences(markdown: &str) -> Vec<Fence> {
    let lines = markdown.lines().collect::<Vec<_>>();
    let mut fences = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim_start();
        if !line.starts_with("```") {
            index += 1;
            continue;
        }
        let language = line[3..].split_whitespace().next().unwrap_or("").to_owned();
        let start = index;
        index += 1;
        let body_start = index;
        while index < lines.len() && !lines[index].trim_start().starts_with("```") {
            index += 1;
        }
        let body = lines[body_start..index].join("\n");
        fences.push(Fence {
            language,
            body,
            start_line: start + 1,
            previous_line: if start == 0 {
                String::new()
            } else {
                lines[start - 1].to_owned()
            },
        });
        index += 1;
    }
    fences
}

/// Validates a JSON example against its annotation and any production Rust type.
fn validate_json_block(skill_root: &Path, markdown_path: &Path, fence: &Fence) {
    let annotation = fence
        .previous_line
        .trim()
        .strip_prefix("<!-- contract: ")
        .and_then(|value| value.strip_suffix(" -->"))
        .unwrap_or_else(|| {
            panic!(
                "{}:{} has a JSON fence without an immediate contract annotation",
                markdown_path.display(),
                fence.start_line
            )
        });

    let body = instantiate_placeholders(&fence.body);
    let value: Value = serde_json::from_str(&body).unwrap_or_else(|error| {
        panic!(
            "{}:{} contains invalid JSON: {error}",
            markdown_path.display(),
            fence.start_line
        )
    });
    if annotation.starts_with("none (") && annotation.ends_with(')') {
        return;
    }

    let (schema_relative, fragment) = annotation
        .split_once('#')
        .map_or((annotation, None), |(schema, fragment)| {
            (schema, Some(fragment.to_owned()))
        });
    let schema_path = skill_root.join(schema_relative);
    assert!(
        schema_path.is_file(),
        "{}:{} references missing schema {}",
        markdown_path.display(),
        fence.start_line,
        schema_path.display()
    );
    let schema: Value = serde_json::from_slice(&fs::read(schema_path).expect("schema is readable"))
        .expect("generated schema is valid JSON");
    let selected = select_schema(schema, fragment.as_deref());
    let validator = draft202012::new(&selected).expect("selected contract is valid JSON Schema");
    assert!(
        validator.is_valid(&value),
        "{}:{} does not satisfy {annotation}: {:?}",
        markdown_path.display(),
        fence.start_line,
        validator
            .iter_errors(&value)
            .map(|error| format!("{error}"))
            .collect::<Vec<_>>()
    );
    validate_rust_contract(schema_relative, fragment.as_deref(), &value);
}

/// Replaces illustrative placeholders without changing the JSON document shape.
fn instantiate_placeholders(json: &str) -> String {
    let mut value = json.to_owned();
    for (placeholder, replacement) in [
        ("{{FOCUS_AREA_ID}}", "focus-001"),
        ("{{FINDING_ID}}", "F1"),
        ("{{CHAPTER_ID}}", "chapter-001"),
        ("{{CHANGE_ID}}", "change-001"),
        ("{{PROVIDER_COMMENT_ID}}", "comment-001"),
        ("{{AUTHOR_ACCOUNT_ID}}", "author-001"),
        (
            "{{FIXING_COMMIT}}",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ),
        ("{{GUIDELINE_SUMMARY}}", "Follow the mandatory guideline."),
        ("{{EVIDENCE_REFERENCE}}", "evidence-001"),
        ("{{AFFECTED_EFFECT}}", "The affected observable behavior."),
        (
            "{{EXEMPTION_RATIONALE}}",
            "The cited request directly fixes the effect.",
        ),
        ("{{REASON}}", "The finding satisfies the policy."),
        ("<manifest reviewer ID>", "reviewer-001"),
    ] {
        value = value.replace(placeholder, replacement);
    }
    value
}

/// Selects a definition while retaining the generated document's complete references.
fn select_schema(schema: Value, fragment: Option<&str>) -> Value {
    let Some(fragment) = fragment else {
        return schema;
    };
    let definitions = schema
        .get("$defs")
        .cloned()
        .expect("fragment-bound schema has definitions");
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": format!("#{fragment}"),
        "$defs": definitions
    })
}

/// Checks examples through the public Rust structs that own corresponding records.
fn validate_rust_contract(schema_path: &str, fragment: Option<&str>, value: &Value) {
    match (schema_path, fragment.unwrap_or("")) {
        ("schemas/workflow-data.schema.json", "/$defs/filterDecision") => {
            assert_deserialized(serde_json::from_value::<FilterDecision>(value.clone()));
        }
        ("schemas/workflow-data.schema.json", "/$defs/focusAreaGroups") => {
            assert_deserialized(serde_json::from_value::<FocusAreaGroups>(value.clone()));
        }
        ("schemas/workflow-data.schema.json", "/$defs/mergeClusterOutcomeFile") => {
            assert_deserialized(serde_json::from_value::<MergeClusterOutcomeFile>(
                value.clone(),
            ));
        }
        ("schemas/workflow-data.schema.json", "/$defs/reviewerAttempt") => {
            assert_deserialized(serde_json::from_value::<ReviewerAttempt>(value.clone()));
        }
        ("schemas/workflow-data.schema.json", "/$defs/reviewerInput") => {
            let input = serde_json::from_value::<ReviewerInput>(value.clone());
            assert!(
                input
                    .as_ref()
                    .is_ok_and(|input| input.validate_contract().is_ok())
            );
            assert_deserialized(input);
        }
        ("schemas/workflow-data.schema.json", "/$defs/writeupAttempt") => {
            assert_deserialized(serde_json::from_value::<WriteupAttempt>(value.clone()));
        }
        ("schemas/learning-workflow.schema.json", "/$defs/learningProposals") => {
            assert_deserialized(serde_json::from_value::<LearningProposals>(value.clone()));
        }
        ("schemas/learning-workflow.schema.json", "/$defs/approvedLearningPlan") => {
            assert_deserialized(serde_json::from_value::<ApprovedLearningPlan>(
                value.clone(),
            ));
        }
        ("schemas/focus-area-verdicts.schema.json", "") => {
            assert_deserialized(serde_json::from_value::<FocusAreaBatchVerdictInput>(
                value.clone(),
            ));
        }
        _ => {}
    }
}

/// Confirms one production wire type accepted a schema example.
fn assert_deserialized<T>(result: Result<T, serde_json::Error>) {
    result.unwrap_or_else(|error| {
        panic!(
            "{} does not deserialize as its production Rust contract: {error}",
            std::any::type_name::<T>()
        )
    });
}

/// Extracts each ss-ai invocation from a fence for argument-contract validation.
fn cli_commands(fence: &str) -> Vec<String> {
    let logical_lines = logical_lines(fence);
    let mut commands = Vec::new();
    for line in logical_lines {
        let mut remainder = line.as_str();
        loop {
            let Some(start) = remainder.find("ss-ai ") else {
                break;
            };
            if remainder[..start].trim_end().ends_with("Get-Command") {
                break;
            }
            let command_text = &remainder[start..];
            let separator = command_text
                .find("&&")
                .map(|start| (start, 2))
                .or_else(|| command_text.find("||").map(|start| (start, 2)))
                .or_else(|| command_text.find(';').map(|start| (start, 1)));
            let (end, separator_length) = separator.unwrap_or((command_text.len(), 0));
            let invocation = &command_text[..end];
            if shell_tokens(invocation)
                .first()
                .is_some_and(|token| token == "ss-ai")
            {
                commands.push(invocation.to_owned());
            }
            if end == command_text.len() {
                break;
            }
            remainder = &command_text[end + separator_length..];
        }
    }
    commands
}

/// Parses both the abbreviated form and the form containing optional groups.
fn cli_argument_variants(command: &str) -> Vec<Vec<String>> {
    let groups = optional_groups(command);
    if command.contains(" workflow worker-assignment ") {
        return worker_assignment_argument_variants(command, &groups);
    }

    let mut commands = vec![render_optional_groups(command, &BTreeSet::new())];
    for optional_group in 0..groups.len() {
        let candidate = render_optional_groups(command, &BTreeSet::from([optional_group]));
        if !commands.contains(&candidate) {
            commands.push(candidate);
        }
    }
    commands
        .into_iter()
        .map(|command| shell_tokens(&normalize_command(&command)))
        .collect()
}

/// Builds valid phase-specific combinations for the phase-switched assignment recipe.
fn worker_assignment_argument_variants(command: &str, groups: &[String]) -> Vec<Vec<String>> {
    let phase_groups = [
        ("references", &["--reviewer-directory"][..]),
        ("references", &["--scope-path"][..]),
        ("references", &["--expected-commit"][..]),
        ("filter", &["--filter-manifest-path", "--group-id"][..]),
        ("review", &["--manifest-path", "--reviewer-id"][..]),
        (
            "writeup",
            &["--manifest-path", "--reviewer-id", "--writeup-id"][..],
        ),
        (
            "autoApprove",
            &["--manifest-path", "--shard-manifest-path", "--shard-id"][..],
        ),
        ("adjudicate", &["--candidates-path", "--cluster-index"][..]),
    ];
    let mut commands = vec![render_optional_groups(command, &BTreeSet::new())];
    for (phase, flags) in phase_groups {
        let mut selected = groups
            .iter()
            .enumerate()
            .filter_map(|(index, group)| {
                flags
                    .iter()
                    .any(|flag| group.contains(flag))
                    .then_some(index)
            })
            .collect::<BTreeSet<_>>();
        let candidate = render_optional_groups(command, &selected).replace("{{PHASE}}", phase);
        if !commands.contains(&candidate) {
            commands.push(candidate.clone());
        }
        for flag in [
            "--context-path",
            "--include-pre-existing",
            "--repository-instructions",
        ] {
            for (index, group) in groups.iter().enumerate() {
                if group.contains(flag) {
                    selected.insert(index);
                }
            }
        }
        let candidate = render_optional_groups(command, &selected).replace("{{PHASE}}", phase);
        if !commands.contains(&candidate) {
            commands.push(candidate);
        }
    }
    commands
        .into_iter()
        .map(|command| shell_tokens(&normalize_command(&command)))
        .collect()
}

/// Joins PowerShell and shell continuation lines into one command.
fn logical_lines(fence: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw in fence.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let continuing = line.ends_with('`') || line.ends_with('\\');
        let segment = if continuing {
            line.trim_end_matches(['`', '\\'])
        } else {
            line
        };
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(segment.trim());
        if !continuing {
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Expands presentation-only command syntax into deterministic parser fixtures.
fn normalize_command(command: &str) -> String {
    let mut command = command.to_owned();
    command = command.replace("@scope", "--state-path fixture --pull-request-id 1");
    while let Some(start) = command.find("(Join-Path") {
        let Some(end) = command[start..].find(')') else {
            break;
        };
        command.replace_range(start..start + end + 1, "'joined-path.json'");
    }
    if command.contains("aggregate-review-phase") || command.contains("review-status") {
        command = command.replace("{{PHASE}}", "filter");
    } else if command.contains("validate-review-work") {
        command = command.replace("{{PHASE}}", "detection");
    }
    if command.contains(" review select ") {
        command = command.replace("{{SELECTION_MODE}}", "available");
    }
    for (placeholder, replacement) in [
        ("{{REPOSITORY_ARGUMENTS}}", "--repository owner/repository"),
        ("{{OPTIONAL_LOOP_INSTRUCTION_ARGUMENT}}", ""),
        ("{{DRY_RUN_ARGUMENT}}", ""),
        ("{{TENANT_ARGUMENTS}}", ""),
        ("{{REPOSITORY_URL}}", "https://github.com/owner/repository"),
        ("{{REPOSITORY}}", "https://github.com/owner/repository"),
        ("{{PR}}", "1"),
        ("{{AFTER_PR}}", "1"),
        ("{{PULL_REQUEST_ID}}", "1"),
        ("{{SELECTION_MODE}}", "fifo"),
        ("{{LOOP_MODE}}", "one-shot"),
        ("{{SHARD_ID}}", "shard-001"),
        ("{{OFFSET}}", "0"),
        ("{{LIMIT}}", "25"),
        ("{{UNIT_COUNT}}", "25"),
        ("{{AFTER_CHANGE}}", "0"),
        ("{{AFTER_UNIT}}", "0"),
        ("{{AFTER}}", "0"),
        ("{{START_LINE}}", "1"),
        ("{{LINE_COUNT}}", "20"),
        ("{{GENERATE_COUNT}}", "2"),
        ("{{CLUSTER_INDEX}}", "0"),
        ("{{ITEM_INDEX}}", "0"),
        ("{{SOURCE_GENERATION}}", "1"),
        ("{{COUNT}}", "1"),
        ("{{MAX_ITEMS}}", "100"),
        ("{{MAX_BYTES}}", "65536"),
        ("{{COMPARISON_MODE}}", "exact"),
        ("{{DESTINATION}}", "tracker"),
        ("{{DOCUMENT}}", "discussion"),
        ("{{REFERENCE}}", "discussion"),
        ("{{SIDE}}", "new"),
        ("{{PHASE}}", "references"),
        ("{{MODE}}", "change"),
        ("{{NOW_UTC}}", "2025-01-01T00:00:00Z"),
        ("{{EXPECTED_STATE}}", "completed"),
        ("{{KIND}}", "decisions"),
        ("{{APPROVE_FLAG}}", ""),
        ("{{WORKER_AUTHORITY}}", "semantic-classification"),
    ] {
        command = command.replace(placeholder, replacement);
    }
    command = command.replace("{{", "fixture-").replace("}}", "");
    command
}

/// Extracts root-level bracketed optional argument groups.
fn optional_groups(command: &str) -> Vec<String> {
    let mut groups = Vec::new();
    let mut group = String::new();
    let mut depth = 0;
    for ch in command.chars() {
        match ch {
            '[' => {
                if depth > 0 {
                    group.push(ch);
                }
                depth += 1;
            }
            ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    groups.push(std::mem::take(&mut group));
                } else {
                    group.push(ch);
                }
            }
            _ if depth > 0 => group.push(ch),
            _ => {}
        }
    }
    groups
}

/// Renders a recipe with the selected optional groups.
fn render_optional_groups(command: &str, included_groups: &BTreeSet<usize>) -> String {
    let mut result = String::new();
    let mut depth = 0;
    let mut group = 0;
    let mut include = false;
    for ch in command.chars() {
        match ch {
            '[' => {
                if depth == 0 {
                    include = included_groups.contains(&group);
                    group += 1;
                }
                depth += 1;
            }
            ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    include = false;
                }
            }
            _ if depth == 0 || include => result.push(ch),
            _ => {}
        }
    }
    result
}

/// Tokenizes common PowerShell and POSIX command quoting without invoking a shell.
fn shell_tokens(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            token.push(ch);
            escaped = false;
        } else if matches!(ch, '\\') && quote != Some('\'') {
            escaped = true;
        } else if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            } else {
                token.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !token.is_empty() {
                tokens.push(std::mem::take(&mut token));
            }
        } else {
            token.push(ch);
        }
    }
    if escaped {
        token.push('\\');
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

/// Exercises argument combinations that require semantic contract knowledge.
fn validate_shard_semantics() {
    let base = [
        "ss-ai",
        "workflow",
        "audit-add-decisions",
        "--path",
        "decisions.json",
        "--plan-path",
        "plan.json",
        "--recorded-utc",
        "2025-01-01T00:00:00Z",
        "--policy-classification",
    ];
    let mut missing_manifest = base.to_vec();
    missing_manifest.push("--shard-id");
    missing_manifest.push("shard-001");
    assert!(
        parse_command_args(missing_manifest).is_err(),
        "a shard id requires its active-pass manifest"
    );

    let mut complete = base.to_vec();
    complete.extend([
        "--shard-manifest-path",
        "manifest.json",
        "--shard-id",
        "shard-001",
    ]);
    parse_command_args(complete).expect("complete shard coordinates are parseable");
}

/// Resolves the checkout independently of the caller's working directory.
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ss-ai package is two levels below the repository root")
        .to_path_buf()
}

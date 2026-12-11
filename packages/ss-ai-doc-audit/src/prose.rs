//! Deterministic Markdown prose extraction and advisory linguistic metrics.

use std::sync::LazyLock;

use regex::Regex;

use crate::model::{Glossary, ProseMetrics};

/// Keeps sentence-length inspection advisory rather than a pull-request gate.
const LONG_SENTENCE_WORDS: usize = 30;

static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[[:alnum:]][[:alnum:]'-]*").expect("word regex is valid"));
static INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`+[^`\n]+`+").expect("inline-code regex is valid"));
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https?://[^[:space:]]+|www\.[^[:space:]]+").expect("URL regex is valid")
});
static LINK_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").expect("Markdown-link regex is valid"));
static ACRONYM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[A-Z][A-Z0-9-]{1,}").expect("acronym regex is valid"));

/// Extracts rendered prose while retaining blank lines between paragraphs.
#[must_use]
pub fn extract_prose(source: &str) -> String {
    extract_prose_with(source, false)
}

/// Preserves inline-code text for comparisons that must observe value edits.
#[must_use]
pub(crate) fn extract_change_prose(source: &str) -> String {
    extract_prose_with(source, true)
}

/// Implements prose extraction with an explicit inline-code preservation policy.
fn extract_prose_with(source: &str, preserve_inline_code: bool) -> String {
    let mut output = String::new();
    let mut fenced = false;
    let mut fence_marker = "";
    let mut in_html_comment = false;
    let mut in_front_matter = source
        .lines()
        .next()
        .is_some_and(|line| line.trim() == "---");

    for (index, line) in source.lines().enumerate() {
        if in_front_matter {
            if index > 0 && line.trim() == "---" {
                in_front_matter = false;
            }
            output.push('\n');
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            if fenced && fence_marker == marker {
                fenced = false;
                fence_marker = "";
            } else if !fenced {
                fenced = true;
                fence_marker = marker;
            }
            output.push('\n');
            continue;
        }
        if fenced {
            output.push('\n');
            continue;
        }
        let line = strip_html_comments(line, &mut in_html_comment);
        if line.trim().is_empty() {
            output.push('\n');
            continue;
        }
        let line = strip_markdown(&line, preserve_inline_code);
        output.push_str(&line);
        output.push('\n');
    }
    output
}

/// Removes HTML comment bytes, retaining a placeholder line through multi-line comments.
fn strip_html_comments(line: &str, in_comment: &mut bool) -> String {
    let mut output = String::new();
    let mut remaining = line;
    loop {
        if *in_comment {
            let Some(end) = remaining.find("-->") else {
                return output;
            };
            *in_comment = false;
            remaining = remaining
                .get(end.saturating_add(3)..)
                .expect("comment marker offset is a UTF-8 boundary");
        }
        let Some(start) = remaining.find("<!--") else {
            output.push_str(remaining);
            return output;
        };
        output.push_str(
            remaining
                .get(..start)
                .expect("comment marker offset is a UTF-8 boundary"),
        );
        remaining = remaining
            .get(start.saturating_add(4)..)
            .expect("comment marker offset is a UTF-8 boundary");
        *in_comment = true;
    }
}

/// Excludes non-prose Markdown syntax after preserving neutral inline-code nouns.
fn strip_markdown(line: &str, preserve_inline_code: bool) -> String {
    let mut inline_code = Vec::new();
    let line = INLINE_CODE.replace_all(line, |captures: &regex::Captures<'_>| {
        let literal = captures
            .get(0)
            .expect("inline-code match has the complete span")
            .as_str();
        inline_code.push(literal.to_owned());
        format!("\u{e000}{}\u{e001}", inline_code.len().saturating_sub(1))
    });
    let line = LINK_TARGET.replace_all(&line, "$1");
    let line = URL.replace_all(&line, "");
    let mut line = line.into_owned();
    for (index, literal) in inline_code.iter().enumerate() {
        let placeholder = format!("\u{e000}{index}\u{e001}");
        line = line.replace(
            &placeholder,
            if preserve_inline_code {
                literal
            } else {
                "Item"
            },
        );
    }
    line.trim_start_matches(['#', '>', '-', '*', '+'])
        .trim()
        .to_owned()
}

/// Calculates advisory document metrics and transparent glossary masking.
#[expect(
    clippy::cast_precision_loss,
    reason = "Advisory ratios intentionally use f64 and bounded documents lose no report-significant precision"
)]
pub fn measure(source_path: &str, source: &str, glossary: &Glossary) -> ProseMetrics {
    let prose = extract_prose(source);
    let original_words = word_count(&prose);
    let inline_code_count = INLINE_CODE.find_iter(source).count();
    let terms = glossary
        .accepted_terms
        .iter()
        .chain(glossary.domain_terms.iter())
        .cloned()
        .collect::<Vec<_>>();
    let (adjusted, masked_token_count) = mask_terms(&prose, &terms);
    let sentence_items = sentences(&prose);
    let lengths = sentence_items
        .iter()
        .map(|sentence| word_count(sentence))
        .collect::<Vec<_>>();
    let sentence_count = lengths.len();
    let sum: usize = lengths.iter().sum();
    let mean_sentence_length = if sentence_count == 0 {
        0.0
    } else {
        sum as f64 / sentence_count as f64
    };
    let mut sorted = lengths.clone();
    sorted.sort_unstable();
    let percentile_index = sorted
        .len()
        .saturating_sub(1)
        .saturating_mul(90)
        .checked_div(100)
        .unwrap_or(0);
    let p90_sentence_length = sorted.get(percentile_index).copied().unwrap_or(0);
    let max_sentence_length = sorted.last().copied().unwrap_or(0);
    let long_sentence_spans = sentence_items
        .iter()
        .zip(lengths.iter())
        .filter(|(_, words)| **words > LONG_SENTENCE_WORDS)
        .map(|(sentence, _)| sentence.trim().to_owned())
        .collect();
    let acronym_findings = acronyms(&adjusted);
    let filler_hits = filler_hits(&adjusted);
    let paragraph_sentence_counts = prose
        .split("\n\n")
        .filter(|paragraph| !paragraph.trim().is_empty())
        .map(|paragraph| sentences(paragraph).len())
        .collect();
    ProseMetrics {
        source_path: source_path.to_owned(),
        prose_word_count: original_words,
        sentence_count,
        paragraph_sentence_counts,
        mean_sentence_length,
        p90_sentence_length,
        max_sentence_length,
        long_sentence_spans,
        acronym_findings,
        filler_hits,
        inline_code_count,
        masked_token_count,
        masked_token_share: if original_words == 0 {
            0.0
        } else {
            masked_token_count as f64 / original_words as f64
        },
        prose: adjusted,
    }
}

/// Counts prose tokens using one shared token definition across report metrics and rewrites.
#[must_use]
pub fn word_count(text: &str) -> usize {
    WORD.find_iter(text).count()
}

/// Masks whole approved phrases case-insensitively and reports hidden token count.
fn mask_terms(prose: &str, terms: &[String]) -> (String, usize) {
    let mut masked = prose.to_owned();
    let mut count: usize = 0;
    let mut terms = terms
        .iter()
        .filter(|term| !term.trim().is_empty())
        .collect::<Vec<_>>();
    terms.sort_unstable_by_key(|term| std::cmp::Reverse(term.len()));
    for term in terms {
        let lower_term = term.to_ascii_lowercase();
        let mut cursor = 0;
        loop {
            let lower = masked.to_ascii_lowercase();
            let Some(relative) = lower.get(cursor..).and_then(|text| text.find(&lower_term)) else {
                break;
            };
            let start = cursor.saturating_add(relative);
            let end = start.saturating_add(term.len());
            let before_boundary = start == 0
                || masked
                    .as_bytes()
                    .get(start.saturating_sub(1))
                    .is_some_and(|byte| !byte.is_ascii_alphanumeric());
            let after_boundary = masked
                .as_bytes()
                .get(end)
                .is_none_or(|byte| !byte.is_ascii_alphanumeric());
            if before_boundary && after_boundary {
                masked.replace_range(start..end, "Item");
                count = count.saturating_add(word_count(term));
                cursor = start.saturating_add(4);
            } else {
                cursor = end;
            }
        }
    }
    (masked, count)
}

/// Splits complete prose into sentence-like units without treating list labels as sentences.
fn sentences(prose: &str) -> Vec<String> {
    prose
        .split(['.', '!', '?', '\n'])
        .map(str::trim)
        .filter(|sentence| word_count(sentence) > 2)
        .map(str::to_owned)
        .collect()
}

/// Reports acronyms not expanded nearby or covered by the small established allowlist.
fn acronyms(prose: &str) -> Vec<String> {
    const ESTABLISHED: &[&str] = &["API", "CI", "CLI", "HTTP", "JSON", "PR", "URL", "UTF-8"];
    let mut findings = Vec::new();
    for item in ACRONYM.find_iter(prose) {
        let acronym = item.as_str();
        if ESTABLISHED.contains(&acronym) || acronym == "Item" {
            continue;
        }
        let expanded = acronym
            .chars()
            .filter(char::is_ascii_alphabetic)
            .map(|character| character.to_ascii_lowercase())
            .collect::<Vec<_>>();
        let nearby = prose.to_ascii_lowercase();
        let letters = nearby
            .split_whitespace()
            .filter_map(|word| word.chars().next())
            .collect::<Vec<_>>();
        if letters
            .windows(expanded.len())
            .any(|window| window == expanded)
        {
            continue;
        }
        if !findings.iter().any(|existing: &String| existing == acronym) {
            findings.push(acronym.to_owned());
        }
    }
    findings
}

/// Reports curated filler phrases while exempting normative modal words by construction.
fn filler_hits(prose: &str) -> Vec<String> {
    const FILLERS: &[&str] = &[
        "in order to",
        "at this point in time",
        "it is important to note",
        "basically",
        "simply",
        "very",
    ];
    let lower = prose.to_ascii_lowercase();
    FILLERS
        .iter()
        .filter(|phrase| lower.contains(**phrase))
        .map(|phrase| (*phrase).to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::Glossary;

    use super::{extract_prose, measure};

    #[test]
    fn extraction_excludes_code_comments_urls_and_normalizes_inline_code() {
        let text = "# Title\n\n```rust\nmust code\n```\n<!-- secret words --> Visible `longIdentifier()` [site](https://example.test) https://example.test.";
        let prose = extract_prose(text);
        assert!(prose.contains("Visible Item site"));
        assert!(!prose.contains("must code"));
        assert!(!prose.contains("secret"));
        assert!(!prose.contains("https"));
    }

    #[test]
    fn glossary_masking_reports_hidden_share() {
        let glossary = Glossary {
            accepted_terms: vec!["Worker Pool".to_owned()],
            ..Glossary::default()
        };
        let metrics = measure("guide.md", "The Worker Pool manages jobs.", &glossary);
        assert_eq!(metrics.masked_token_count, 2);
        assert_eq!(metrics.prose_word_count, 5);
        assert!(metrics.masked_token_share > 0.39);
    }
}

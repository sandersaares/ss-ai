//! Deterministic selection of changes that warrant semantic review.

use crate::model::{Glossary, ProseMetrics, ReadingUnit};
use crate::prose::{extract_change_prose, word_count};

/// Uses the calibrated substantial-rewrite boundary from the semantic design.
const SUBSTANTIAL_CHANGE_WORDS: usize = 150;
/// Selects contract-impact words independently of paragraph size.
const CUES: &[&str] = &[
    "must",
    "must not",
    "may",
    "should",
    "shall",
    "default",
    "error",
    "exception",
    "fail",
    "panic",
    "reject",
    "caller",
    "owner",
    "coordinator",
    "worker",
    "timeout",
    "retry",
    "precondition",
    "postcondition",
    "ownership",
    "order",
];

/// Evaluates explicit cues, outliers, and the conservative prose fallback.
#[must_use]
pub fn evaluate(
    units: &[ReadingUnit],
    metrics: &[ProseMetrics],
    glossary: &Glossary,
    force: bool,
) -> Vec<String> {
    let mut triggers = Vec::new();
    if force {
        triggers.push("explicit semantic review".to_owned());
    }
    for unit in units {
        let old = extract_change_prose(&unit.baseline);
        let new = extract_change_prose(&unit.content);
        if normalized(&old) == normalized(&new) {
            continue;
        }
        let changed_old = changed_text(&unit.baseline, &unit.changed_baseline_lines);
        let changed_new = changed_text(&unit.content, &unit.changed_head_lines);
        let changed_old_prose = extract_change_prose(&changed_old);
        let changed_new_prose = extract_change_prose(&changed_new);
        let changed_words = word_count(&changed_old_prose).max(word_count(&changed_new_prose));
        if changed_words >= SUBSTANTIAL_CHANGE_WORDS {
            triggers.push(format!("{}: substantial prose change", unit.source_path));
        }
        let cue_text = format!("{changed_old_prose}\n{changed_new_prose}").to_ascii_lowercase();
        if CUES
            .iter()
            .any(|cue| cue_text.split_whitespace().any(|word| word == *cue))
        {
            triggers.push(format!(
                "{}: obligation, actor, default, or exception cue",
                unit.source_path
            ));
        }
        if normalized(&old) != normalized(&new)
            && (!changed_old_prose.trim().is_empty() || !changed_new_prose.trim().is_empty())
        {
            triggers.push(format!("{}: substantive-prose fallback", unit.source_path));
        }
        for alias in glossary.rejected_aliases.keys() {
            if contains_phrase(&cue_text, alias) {
                triggers.push(format!(
                    "{}: rejected glossary alias {alias}",
                    unit.source_path
                ));
            }
        }
    }
    for metric in metrics {
        if !metric.long_sentence_spans.is_empty()
            || !metric.acronym_findings.is_empty()
            || !metric.filler_hits.is_empty()
        {
            triggers.push(format!(
                "{}: linguistic or structural outlier",
                metric.source_path
            ));
        }
    }
    triggers.sort();
    triggers.dedup();
    triggers
}

/// Retains only lines known to be changed while preserving their source order.
fn changed_text(source: &str, changed_lines: &[usize]) -> String {
    source
        .lines()
        .enumerate()
        .filter(|(index, _)| changed_lines.contains(&index.saturating_add(1)))
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Removes formatting and whitespace noise so the fallback does not gate typography-only edits.
fn normalized(text: &str) -> String {
    let mut tokens = Vec::new();
    let mut remaining = text;
    loop {
        let Some(open) = remaining.find('`') else {
            tokens.extend(normalized_prose(remaining));
            break;
        };
        let before_open = remaining
            .get(..open)
            .expect("the opening delimiter offset came from this string");
        let from_open = remaining
            .get(open..)
            .expect("the opening delimiter offset came from this string");
        tokens.extend(normalized_prose(before_open));
        let delimiter_length = from_open
            .chars()
            .take_while(|character| *character == '`')
            .count();
        let Some(after_open) = open.checked_add(delimiter_length) else {
            tokens.extend(normalized_prose(from_open));
            break;
        };
        let delimiter = remaining
            .get(open..after_open)
            .expect("the delimiter span contains only bytes found at the opening offset");
        let after_open_text = remaining
            .get(after_open..)
            .expect("the opening delimiter ends on a UTF-8 boundary");
        let Some(relative_close) = after_open_text.find(delimiter) else {
            tokens.extend(normalized_prose(from_open));
            break;
        };
        let close = after_open.saturating_add(relative_close);
        let after_close = close.saturating_add(delimiter_length);
        let literal = remaining
            .get(after_open..close)
            .expect("the matched closing delimiter produces a UTF-8-bounded literal span");
        tokens.push(format!("\0{literal}"));
        remaining = remaining
            .get(after_close..)
            .expect("the matched closing delimiter ends on a UTF-8 boundary");
    }
    tokens.join(" ")
}

/// Normalizes prose outside exact inline-code literals into word tokens.
fn normalized_prose(text: &str) -> impl Iterator<Item = String> {
    text.chars()
        .filter(|character| character.is_alphanumeric() || character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Matches whole accepted phrases case-insensitively without admitting substring false positives.
fn contains_phrase(text: &str, phrase: &str) -> bool {
    let phrase = phrase.to_ascii_lowercase();
    if phrase.is_empty() {
        return false;
    }
    let text = text.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(relative) = text.get(offset..).and_then(|tail| tail.find(&phrase)) {
        let start = offset.saturating_add(relative);
        let end = start.saturating_add(phrase.len());
        let before = start == 0
            || text
                .as_bytes()
                .get(start.saturating_sub(1))
                .is_some_and(|byte| !byte.is_ascii_alphanumeric());
        let after = text
            .as_bytes()
            .get(end)
            .is_none_or(|byte| !byte.is_ascii_alphanumeric());
        if before && after {
            return true;
        }
        offset = end;
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::Glossary;
    use crate::diff::changed_lines;
    use crate::model::{Genre, ReadingUnit};

    use super::evaluate;

    #[test]
    fn actor_and_default_changes_trigger_but_formatting_does_not() {
        for (old, new) in [
            (
                "The coordinator writes the file.",
                "The worker writes the file.",
            ),
            ("The default is `5`.", "The default is `6`."),
        ] {
            let (old_lines, new_lines) = changed_lines(old, new);
            let unit = ReadingUnit {
                source_path: "guide.md".to_owned(),
                genre: Genre::DesignDoc,
                baseline: old.to_owned(),
                content: new.to_owned(),
                content_sha256: String::new(),
                changed_head_lines: new_lines,
                changed_baseline_lines: old_lines,
            };
            assert!(!evaluate(&[unit], &[], &Glossary::default(), false).is_empty());
        }
        let unit = ReadingUnit {
            source_path: "guide.md".to_owned(),
            genre: Genre::DesignDoc,
            baseline: "The value is stable.".to_owned(),
            content: "**The value is stable.**".to_owned(),
            content_sha256: String::new(),
            changed_head_lines: vec![1],
            changed_baseline_lines: vec![1],
        };
        assert!(evaluate(&[unit], &[], &Glossary::default(), false).is_empty());
    }

    #[test]
    fn punctuation_changes_inside_inline_literals_trigger_semantic_review() {
        let old = "The default is `-1`.";
        let new = "The default is `1`.";
        let (old_lines, new_lines) = changed_lines(old, new);
        let unit = ReadingUnit {
            source_path: "guide.md".to_owned(),
            genre: Genre::DesignDoc,
            baseline: old.to_owned(),
            content: new.to_owned(),
            content_sha256: String::new(),
            changed_head_lines: new_lines,
            changed_baseline_lines: old_lines,
        };

        assert!(!evaluate(&[unit], &[], &Glossary::default(), false).is_empty());
    }

    #[test]
    fn url_changes_inside_inline_literals_trigger_semantic_review() {
        let old = "Open `https://old.test`.";
        let new = "Open `https://new.test`.";
        let (old_lines, new_lines) = changed_lines(old, new);
        let unit = ReadingUnit {
            source_path: "guide.md".to_owned(),
            genre: Genre::DesignDoc,
            baseline: old.to_owned(),
            content: new.to_owned(),
            content_sha256: String::new(),
            changed_head_lines: new_lines,
            changed_baseline_lines: old_lines,
        };

        assert!(!evaluate(&[unit], &[], &Glossary::default(), false).is_empty());
    }

    #[test]
    fn deleting_a_precondition_triggers_semantic_review() {
        let old = "A valid request is a precondition.\n\nThe worker acts.";
        let new = "The worker acts.";
        let (old_lines, new_lines) = changed_lines(old, new);
        let unit = ReadingUnit {
            source_path: "guide.md".to_owned(),
            genre: Genre::DesignDoc,
            baseline: old.to_owned(),
            content: new.to_owned(),
            content_sha256: String::new(),
            changed_head_lines: new_lines,
            changed_baseline_lines: old_lines,
        };

        assert!(!evaluate(&[unit], &[], &Glossary::default(), false).is_empty());
    }
}

//! Deterministic selection of changes that warrant semantic review.

use std::collections::BTreeSet;

use crate::prose::{count_word_phrase, extract_change_prose_for_source};
use crate::{Glossary, ProseMetrics, ReadingUnit, word_count};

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
pub(crate) fn evaluate(
    units: &[ReadingUnit],
    metrics: &[ProseMetrics],
    glossary: &Glossary,
    force: bool,
) -> Vec<String> {
    let mut triggers = Vec::new();
    if force {
        triggers.push("explicit semantic review".to_owned());
    }
    let mut substantively_changed_units = BTreeSet::new();
    for unit in units {
        let old = extract_change_prose_for_source(&unit.source_path, &unit.baseline);
        let new = extract_change_prose_for_source(&unit.source_path, &unit.content);
        if normalized(&old) == normalized(&new) {
            continue;
        }
        substantively_changed_units.insert(unit.source_path.as_str());
        let changed_old = changed_text(&unit.baseline, &unit.changed_baseline_lines);
        let changed_new = changed_text(&unit.content, &unit.changed_head_lines);
        let changed_old = extract_change_prose_for_source(&unit.source_path, &changed_old);
        let changed_new = extract_change_prose_for_source(&unit.source_path, &changed_new);
        let changed_words = word_count(&changed_old).max(word_count(&changed_new));
        if changed_words >= SUBSTANTIAL_CHANGE_WORDS {
            triggers.push(format!("{}: substantial prose change", unit.source_path));
        }
        let cue_text = format!("{changed_old}\n{changed_new}").to_ascii_lowercase();
        if CUES
            .iter()
            .any(|cue| cue_text.split_whitespace().any(|word| word == *cue))
        {
            triggers.push(format!(
                "{}: obligation, actor, default, or exception cue",
                unit.source_path
            ));
        }
        triggers.push(format!("{}: substantive-prose-change", unit.source_path));
        for alias in glossary.rejected_aliases.keys() {
            let head_count = count_word_phrase(&new, alias);
            let base_count = count_word_phrase(&old, alias);
            if head_count > base_count {
                triggers.push(format!(
                    "{}: rejected glossary alias {alias}",
                    unit.source_path
                ));
            }
        }
    }
    for metric in metrics {
        if !substantively_changed_units.contains(metric.source_path.as_str()) {
            continue;
        }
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
        if delimiter_length == 0 {
            return format!("\0{from_open}");
        }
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

/// Normalizes prose while retaining punctuation that changes documented contracts.
fn normalized_prose(text: &str) -> impl Iterator<Item = String> {
    let text = text.replace("**", "").replace("__", "").replace("~~", "");
    let source = text.chars().collect::<Vec<_>>();
    let mut removed = vec![false; source.len()];
    for (open, character) in source.iter().copied().enumerate() {
        if !matches!(character, '*' | '_')
            || !is_emphasis_opener(&source, open)
            || removed.get(open).copied().unwrap_or(false)
        {
            continue;
        }
        let close = source
            .iter()
            .copied()
            .enumerate()
            .skip(open.saturating_add(1))
            .take_while(|(_, candidate)| *candidate != '\n')
            .find(|(index, candidate)| {
                *candidate == character
                    && !removed.get(*index).copied().unwrap_or(false)
                    && is_emphasis_closer(&source, *index)
            })
            .map(|(index, _)| index);
        if let Some(close) = close {
            *removed
                .get_mut(open)
                .expect("the opener index came from the source characters") = true;
            *removed
                .get_mut(close)
                .expect("the closer index came from the source characters") = true;
        }
    }
    let mut text = String::with_capacity(text.len());
    for (index, character) in source.iter().copied().enumerate() {
        if removed.get(index).copied().unwrap_or(false) {
            continue;
        }
        text.push(character);
    }
    let characters = text.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut word = String::new();
    for character in characters.iter().copied() {
        if character.is_alphanumeric() {
            word.extend(character.to_lowercase());
            continue;
        }
        if !word.is_empty() {
            tokens.push(std::mem::take(&mut word));
        }
        if matches!(
            character,
            '<' | '>'
                | '='
                | '!'
                | '+'
                | '-'
                | '*'
                | '_'
                | '/'
                | '&'
                | '|'
                | '%'
                | '^'
                | '~'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | ','
        ) {
            tokens.push(character.to_string());
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens.into_iter()
}

/// Recognizes a one-character emphasis opener at a source position.
fn is_emphasis_opener(source: &[char], index: usize) -> bool {
    let before = index
        .checked_sub(1)
        .and_then(|position| source.get(position))
        .copied();
    let after = source.get(index.saturating_add(1)).copied();
    before.is_none_or(emphasis_open_predecessor) && after.is_some_and(emphasis_word_successor)
}

/// Recognizes a one-character emphasis closer at a source position.
fn is_emphasis_closer(source: &[char], index: usize) -> bool {
    let before = index
        .checked_sub(1)
        .and_then(|position| source.get(position))
        .copied();
    let after = source.get(index.saturating_add(1)).copied();
    before.is_some_and(emphasis_word_predecessor) && after.is_none_or(emphasis_close_successor)
}

/// Recognizes the Markdown left-flanking context for a one-character opener.
fn emphasis_open_predecessor(character: char) -> bool {
    character.is_whitespace() || matches!(character, '(' | '[' | '{' | '<' | '"' | '\'')
}

/// Recognizes a prose character after an emphasis opener.
fn emphasis_word_successor(character: char) -> bool {
    !character.is_whitespace() && (character.is_alphanumeric() || character == '_')
}

/// Recognizes a prose character before an emphasis closer.
fn emphasis_word_predecessor(character: char) -> bool {
    !character.is_whitespace() && (character.is_alphanumeric() || character == '_')
}

/// Recognizes the Markdown right-flanking context for a one-character closer.
fn emphasis_close_successor(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            ')' | ']' | '}' | '>' | '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\''
        )
}

#[cfg(test)]
mod tests {
    use crate::Glossary;
    use crate::diff::changed_lines;
    use crate::model::{Genre, ReadingUnit};
    use crate::prose::measure;

    use super::{evaluate, normalized};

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

    #[test]
    fn contract_operators_are_significant_but_emphasis_is_not() {
        for (old, new) in [
            ("The condition is 0 < x.", "The condition is 0 > x."),
            ("The relation is a == b.", "The relation is a != b."),
            ("The result is a + b.", "The result is a - b."),
            ("The value is a*b.", "The value is a/b."),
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

        let old = "The **TLS** value is `x`.";
        let new = "The TLS value is `x`.";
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
        assert!(evaluate(&[unit], &[], &Glossary::default(), false).is_empty());
    }

    #[test]
    fn arithmetic_asterisks_survive_emphasis_normalization() {
        assert_ne!(
            normalized("The result is a * b * c."),
            normalized("The result is a + b + c.")
        );
        assert_ne!(
            normalized("The result is a*b."),
            normalized("The result is a b.")
        );
    }

    #[test]
    fn interval_delimiters_and_comment_visibility_are_contract_changes() {
        for (old, new) in [
            (
                "The allowed interval is (0, 1).",
                "The allowed interval is [0, 1].",
            ),
            (
                "<!--\nThe caller must validate input.\n-->",
                "The caller must validate input.",
            ),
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
            assert!(
                !evaluate(
                    std::slice::from_ref(&unit),
                    &[],
                    &Glossary::default(),
                    false
                )
                .is_empty()
            );
        }
        assert_eq!(normalized("TLS"), normalized("*TLS*"));
        assert_eq!(normalized("TLS"), normalized("**TLS**"));
        assert_ne!(
            normalized("The result is a* b."),
            normalized("The result is a b.")
        );
        assert_ne!(
            normalized("The result is a_ b."),
            normalized("The result is a b.")
        );
    }

    #[test]
    fn outlier_metrics_only_trigger_for_substantively_changed_units() {
        let unit = ReadingUnit {
            source_path: "guide.md".to_owned(),
            genre: Genre::DesignDoc,
            baseline: "This is very stable.".to_owned(),
            content: "**This is very stable.**".to_owned(),
            content_sha256: String::new(),
            changed_head_lines: vec![1],
            changed_baseline_lines: vec![1],
        };
        let metric = measure(&unit.source_path, &unit.content, &Glossary::default());

        assert!(evaluate(&[unit], &[metric], &Glossary::default(), false).is_empty());
    }

    #[test]
    fn rejected_alias_must_increase_in_count() {
        let glossary = Glossary {
            rejected_aliases: std::iter::once(("legacy".to_owned(), "current".to_owned()))
                .collect(),
            ..Glossary::default()
        };
        let unit = ReadingUnit {
            source_path: "guide.md".to_owned(),
            genre: Genre::DesignDoc,
            baseline: "The legacy name remains legacy.".to_owned(),
            content: "The current name remains legacy.".to_owned(),
            content_sha256: String::new(),
            changed_head_lines: vec![1],
            changed_baseline_lines: vec![1],
        };

        let triggers = evaluate(&[unit], &[], &glossary, false);
        assert!(
            triggers
                .iter()
                .all(|trigger| !trigger.contains("rejected glossary alias"))
        );
    }
}

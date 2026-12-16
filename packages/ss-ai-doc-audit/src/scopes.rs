//! Structural attribution of changed documentation to reviewable source ranges.

use std::num::NonZeroUsize;

use crate::LineRange;
use crate::prose::{rust_char_literal_end, rust_doc_comment_lines};

/// Finds the Markdown document bodies affected by changed head-side lines.
#[must_use]
pub fn markdown_touched_scopes(content: &str, changed_head_lines: &[usize]) -> Vec<LineRange> {
    let lines = content.lines().collect::<Vec<_>>();
    if lines.is_empty() {
        return Vec::new();
    }

    let visible = visible_markdown_lines(&lines);
    let headings = lines
        .iter()
        .zip(&visible)
        .enumerate()
        .filter_map(|(index, (_, line))| is_atx_heading(line).then_some(index.saturating_add(1)))
        .collect::<Vec<_>>();
    let mut candidates = Vec::new();
    if let Some(first_heading) = headings.first().copied() {
        if first_heading > 1 {
            candidates.push((1, first_heading.saturating_sub(1)));
        }
    } else {
        candidates.push((1, lines.len()));
    }
    for (index, start) in headings.iter().copied().enumerate() {
        let end = headings
            .get(index.saturating_add(1))
            .copied()
            .unwrap_or_else(|| lines.len().saturating_add(1))
            .saturating_sub(1);
        candidates.push((start, end));
    }

    let mut scopes = candidates
        .into_iter()
        .filter(|(start, end)| {
            changed_head_lines.iter().any(|changed| {
                (start..=end).contains(&changed)
                    && visible
                        .get(changed.saturating_sub(1))
                        .is_some_and(|line| !line.is_empty())
            })
        })
        .filter_map(range)
        .collect::<Vec<_>>();
    scopes.sort_unstable_by_key(|scope| (scope.start_line.get(), scope.end_line.get()));
    scopes
}

/// Finds the visible Markdown line that owns a deletion point.
#[must_use]
pub(crate) fn markdown_deletion_anchor(content: &str, new_start: usize) -> Option<usize> {
    let lines = content.lines().collect::<Vec<_>>();
    let visible = visible_markdown_lines(&lines);
    let last_prior = new_start
        .min(lines.len())
        .saturating_sub(usize::from(new_start == 0));
    (1..=last_prior)
        .rev()
        .find(|line| {
            visible
                .get(line.saturating_sub(1))
                .is_some_and(|text| !text.is_empty())
        })
        .or_else(|| {
            (last_prior.saturating_add(1)..=lines.len()).find(|line| {
                visible
                    .get(line.saturating_sub(1))
                    .is_some_and(|text| !text.is_empty())
            })
        })
}

/// Finds the Rust documentation blocks affected by changed lines or attachments.
#[must_use]
pub fn rust_touched_scopes(content: &str, changed_head_lines: &[usize]) -> Vec<LineRange> {
    let lines = content.lines().collect::<Vec<_>>();
    let documentation = rust_doc_comment_lines(content);
    let mut scopes = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let kind = documentation.get(index).filter(|value| **value).map(|_| {
            let trimmed = lines
                .get(index)
                .expect("the loop bounds the line index")
                .trim_start();
            if trimmed.starts_with("//!") {
                "module"
            } else {
                "outer"
            }
        });
        let Some(kind) = kind else {
            index = index.saturating_add(1);
            continue;
        };

        let start = index;
        index = index.saturating_add(1);
        while index < lines.len()
            && documentation.get(index).copied().unwrap_or(false)
            && documentation_kind(lines.get(index).expect("the loop bounds the line index"))
                == Some(kind)
        {
            index = index.saturating_add(1);
        }
        let end = index.saturating_sub(1);
        let trigger_end = if kind == "outer" {
            rust_attachment_end(&lines, index)
        } else {
            end
        };
        if changed_head_lines.iter().any(|changed| {
            (start.saturating_add(1)..=trigger_end.saturating_add(1)).contains(changed)
        }) && let Some(scope) = range((start.saturating_add(1), end.saturating_add(1)))
        {
            scopes.push(scope);
        }
    }
    scopes.sort_unstable_by_key(|scope| (scope.start_line.get(), scope.end_line.get()));
    scopes
}

/// Selects the complete document as one scope when it contains any lines.
#[must_use]
pub fn full_document_scope(content: &str) -> Vec<LineRange> {
    (!content.is_empty())
        .then(|| range((1, content.lines().count())))
        .flatten()
        .into_iter()
        .collect()
}

/// Converts validated inclusive coordinates into persisted nonzero values.
fn range((start, end): (usize, usize)) -> Option<LineRange> {
    let start_line = NonZeroUsize::new(start)?;
    let end_line = NonZeroUsize::new(end)?;
    (start_line <= end_line).then_some(LineRange {
        start_line,
        end_line,
    })
}

/// Returns each Markdown line's visible portion after excluded constructs are removed.
fn visible_markdown_lines(lines: &[&str]) -> Vec<String> {
    let front_matter_end = lines
        .first()
        .filter(|line| line.trim() == "---")
        .and_then(|_| {
            lines
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, line)| matches!(line.trim(), "---" | "..."))
                .map(|(index, _)| index)
        });
    let mut fence: Option<(char, usize)> = None;
    let mut in_comment = false;
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            if front_matter_end.is_some_and(|end| index <= end) {
                return String::new();
            }
            if let Some((character, length)) = fence {
                if markdown_fence_text(line)
                    .is_some_and(|text| fence_marker(text, character, length))
                {
                    fence = None;
                }
                return String::new();
            }
            let visible = strip_html_comments(line, &mut in_comment);
            if in_comment {
                return visible;
            }
            let Some(trimmed) = markdown_fence_text(&visible) else {
                return visible;
            };
            if let Some(character) = trimmed
                .chars()
                .next()
                .filter(|character| matches!(character, '`' | '~'))
            {
                let length = trimmed
                    .chars()
                    .take_while(|candidate| *candidate == character)
                    .count();
                if length >= 3 {
                    fence = Some((character, length));
                    return String::new();
                }
            }
            visible
        })
        .collect()
}

/// Returns fence syntax with `CommonMark`'s permitted leading-space indentation.
fn markdown_fence_text(line: &str) -> Option<&str> {
    let indentation = line
        .chars()
        .take_while(|character| *character == ' ')
        .count();
    if indentation > 3 {
        return None;
    }
    line.get(indentation..)
        .filter(|text| !text.starts_with('\t'))
}

/// Removes HTML-comment bytes while preserving visible text around inline comments.
fn strip_html_comments(line: &str, in_comment: &mut bool) -> String {
    let mut remaining = line;
    let mut visible = String::new();
    loop {
        if *in_comment {
            let Some(end) = remaining.find("-->") else {
                return visible;
            };
            *in_comment = false;
            remaining = remaining
                .get(end.saturating_add(3)..)
                .expect("the matched comment terminator is a UTF-8 boundary");
        }
        let Some(start) = remaining.find("<!--") else {
            visible.push_str(remaining);
            return visible;
        };
        visible.push_str(
            remaining
                .get(..start)
                .expect("the matched comment opener is a UTF-8 boundary"),
        );
        *in_comment = true;
        remaining = remaining
            .get(start.saturating_add(4)..)
            .expect("the matched comment opener is a UTF-8 boundary");
    }
}

/// Identifies a closing fence with the matching marker and sufficient length.
fn fence_marker(line: &str, character: char, length: usize) -> bool {
    let run = line
        .chars()
        .take_while(|candidate| *candidate == character)
        .count();
    run >= length && line.chars().skip(run).all(char::is_whitespace)
}

/// Recognizes one ATX heading with no more than three leading spaces.
fn is_atx_heading(line: &str) -> bool {
    let indentation = line
        .chars()
        .take_while(|character| *character == ' ')
        .count();
    if indentation > 3 {
        return false;
    }
    let trimmed = line
        .get(indentation..)
        .expect("ASCII indentation is a UTF-8 boundary");
    let hashes = trimmed
        .chars()
        .take_while(|character| *character == '#')
        .count();
    (1..=6).contains(&hashes) && trimmed.chars().nth(hashes).is_none_or(char::is_whitespace)
}

/// Selects the documentation-comment marker that owns a block.
fn documentation_kind(line: &str) -> Option<&'static str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//!") {
        Some("module")
    } else if trimmed.starts_with("///") && !trimmed.starts_with("////") {
        Some("outer")
    } else {
        None
    }
}

/// Finds the final line of attributes and an attached Rust item signature.
fn rust_attachment_end(lines: &[&str], after_doc: usize) -> usize {
    let mut index = after_doc;
    let mut signature: Option<SignatureScan> = None;
    while let Some(line) = lines.get(index) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#[") {
            let (mut opens, mut closes) = attribute_brackets(trimmed);
            if closes < opens {
                index = index.saturating_add(1);
                while index < lines.len() {
                    let (line_opens, line_closes) = attribute_brackets(
                        lines.get(index).expect("the loop bounds the line index"),
                    );
                    opens = opens.saturating_add(line_opens);
                    closes = closes.saturating_add(line_closes);
                    index = index.saturating_add(1);
                    if closes >= opens {
                        break;
                    }
                }
                continue;
            }
            index = index.saturating_add(1);
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        let signature = signature.get_or_insert_with(|| {
            // Item signatures retain commas in generics and where clauses; member
            // declarations use a top-level comma to separate the next documented
            // field or enum variant.
            SignatureScan::new(rust_item_signature_start(
                &lines
                    .get(index..)
                    .expect("the loop bounds the line index")
                    .join("\n"),
            ))
        });
        if signature.terminated(trimmed.as_bytes()) {
            return index;
        }
        index = index.saturating_add(1);
    }
    index.saturating_sub(1)
}

/// Counts opening and closing square brackets on one attribute line.
fn attribute_brackets(line: &str) -> (usize, usize) {
    (
        line.bytes().filter(|byte| *byte == b'[').count(),
        line.bytes().filter(|byte| *byte == b']').count(),
    )
}

/// Recognizes ordinary Rust item prefixes without parsing a complete source file.
fn rust_item_signature_start(line: &str) -> bool {
    let mut remaining = line;
    loop {
        remaining = skip_signature_space(remaining);
        if let Some(after) = signature_keyword(remaining, "pub") {
            remaining = skip_signature_space(after);
            if remaining.starts_with('(') {
                let Some(end) = parenthesized_end(remaining) else {
                    return false;
                };
                remaining = remaining
                    .get(end..)
                    .expect("the closing parenthesis is a UTF-8 boundary");
            }
            continue;
        }
        if ["default", "async", "unsafe"]
            .iter()
            .find_map(|qualifier| signature_keyword(remaining, qualifier))
            .is_some_and(|after| {
                remaining = after;
                true
            })
        {
            continue;
        }
        if let Some(after) = signature_keyword(remaining, "extern") {
            remaining = skip_signature_space(after);
            if remaining.starts_with('"')
                && let Some(end) = string_end(remaining)
            {
                remaining = remaining
                    .get(end..)
                    .expect("the string terminator is a UTF-8 boundary");
            }
            continue;
        }
        if let Some(after) = signature_keyword(remaining, "const") {
            let candidate = skip_signature_space(after);
            if let Some((identifier, after_identifier)) = signature_identifier(candidate)
                && !identifier.is_empty()
                && skip_signature_space(after_identifier).starts_with(':')
            {
                return true;
            }
            remaining = after;
            continue;
        }
        return [
            "fn", "struct", "enum", "union", "trait", "impl", "type", "static", "mod", "use",
        ]
        .iter()
        .any(|keyword| signature_keyword(remaining, keyword).is_some())
            || signature_keyword(remaining, "macro_rules")
                .is_some_and(|after| skip_signature_space(after).starts_with('!'));
    }
}

/// Advances over whitespace and comments before a signature token.
fn skip_signature_space(mut value: &str) -> &str {
    loop {
        value = value.trim_start();
        if let Some(after) = value.strip_prefix("//") {
            let newline = after.find('\n').unwrap_or(after.len());
            value = after
                .get(newline..)
                .expect("a byte offset is a UTF-8 boundary");
            continue;
        }
        if let Some(after) = value.strip_prefix("/*") {
            let Some(end) = after.find("*/") else {
                return "";
            };
            value = after
                .get(end.saturating_add(2)..)
                .expect("the comment terminator is a UTF-8 boundary");
            continue;
        }
        return value;
    }
}

/// Removes one complete Rust keyword from the start of signature text.
fn signature_keyword<'a>(value: &'a str, keyword: &str) -> Option<&'a str> {
    value.strip_prefix(keyword).filter(|after| {
        after
            .chars()
            .next()
            .is_none_or(|character| !character.is_alphanumeric() && character != '_')
    })
}

/// Reads one Rust identifier candidate and the remaining text.
fn signature_identifier(value: &str) -> Option<(&str, &str)> {
    let end = value
        .char_indices()
        .take_while(|(index, character)| {
            if *index == 0 {
                character.is_alphabetic() || *character == '_'
            } else {
                character.is_alphanumeric() || *character == '_'
            }
        })
        .map(|(index, character)| index.saturating_add(character.len_utf8()))
        .last()?;
    Some((
        value.get(..end)?,
        value
            .get(end..)
            .expect("the identifier end is a UTF-8 boundary"),
    ))
}

/// Finds the end of a parenthesized visibility restriction.
fn parenthesized_end(value: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, character) in value.char_indices() {
        match character {
            '(' => depth = depth.saturating_add(1),
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index.saturating_add(character.len_utf8()));
                }
            }
            _ => {}
        }
    }
    None
}

/// Finds the end of a normal Rust string used as an ABI name.
fn string_end(value: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, character) in value.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return Some(index.saturating_add(character.len_utf8()));
        }
    }
    None
}

/// Identifies a top-level opening brace on a surviving Rust line.
#[must_use]
pub(crate) fn rust_line_opens_item_body(line: &str) -> bool {
    SignatureScan::new(true).opens_block(line.as_bytes())
}

/// Tracks the lexical context needed to find a Rust signature boundary.
///
/// The scanner carries nesting and literal state between signature lines so a
/// separator inside an argument type or literal cannot end the attachment zone.
#[derive(Default)]
struct SignatureScan {
    /// Distinguishes item signatures from comma-terminated member declarations.
    terminate_on_comma: bool,
    /// Counts parenthesized argument and tuple nesting across lines.
    parentheses: usize,
    /// Counts bracketed array and attribute nesting across lines.
    brackets: usize,
    /// Counts generic angle brackets so nested separators do not end signatures.
    angle_depth: usize,
    /// Counts nested block comments that span signature lines.
    block_comments: usize,
    /// Records whether a normal string continues onto the next line.
    string: bool,
    /// Records an escape in the active normal string.
    string_escaped: bool,
}

impl SignatureScan {
    /// Creates a scanner using the target kind's top-level separators.
    fn new(is_item: bool) -> Self {
        Self {
            terminate_on_comma: !is_item,
            ..Self::default()
        }
    }

    /// Finds a top-level signature boundary while consuming one source line.
    fn terminated(&mut self, line: &[u8]) -> bool {
        self.boundary(line).is_some()
    }

    /// Reports whether one line opens a top-level Rust block.
    fn opens_block(&mut self, line: &[u8]) -> bool {
        self.boundary(line) == Some(SignatureBoundary::Block)
    }

    /// Finds a configured top-level boundary while consuming one source line.
    fn boundary(&mut self, line: &[u8]) -> Option<SignatureBoundary> {
        let mut index = 0;
        while let Some(byte) = line.get(index).copied() {
            if self.string {
                if self.string_escaped {
                    self.string_escaped = false;
                } else if byte == b'\\' {
                    self.string_escaped = true;
                } else if byte == b'"' {
                    self.string = false;
                }
                index = index.saturating_add(1);
                continue;
            }
            if self.block_comments > 0 {
                if line.get(index..index.saturating_add(2)) == Some(b"/*") {
                    self.block_comments = self.block_comments.saturating_add(1);
                    index = index.saturating_add(2);
                } else if line.get(index..index.saturating_add(2)) == Some(b"*/") {
                    self.block_comments = self.block_comments.saturating_sub(1);
                    index = index.saturating_add(2);
                } else {
                    index = index.saturating_add(1);
                }
                continue;
            }
            if line.get(index..index.saturating_add(2)) == Some(b"//") {
                return None;
            }
            if line.get(index..index.saturating_add(2)) == Some(b"/*") {
                self.block_comments = 1;
                index = index.saturating_add(2);
                continue;
            }
            if byte == b'"' {
                self.string = true;
                self.string_escaped = false;
                index = index.saturating_add(1);
                continue;
            }
            if byte == b'\''
                && let Some(end) = rust_char_literal_end(line, index)
            {
                index = end;
                continue;
            }
            match byte {
                b'(' => self.parentheses = self.parentheses.saturating_add(1),
                b')' => self.parentheses = self.parentheses.saturating_sub(1),
                b'[' => self.brackets = self.brackets.saturating_add(1),
                b']' => self.brackets = self.brackets.saturating_sub(1),
                b'<' if !matches!(line.get(index.saturating_add(1)), Some(b'=' | b'<')) => {
                    self.angle_depth = self.angle_depth.saturating_add(1);
                }
                b'>' if !matches!(line.get(index.saturating_sub(1)), Some(b'-' | b'='))
                    && !matches!(line.get(index.saturating_add(1)), Some(b'=' | b'>')) =>
                {
                    self.angle_depth = self.angle_depth.saturating_sub(1);
                }
                b'{' if self.parentheses == 0
                    && self.brackets == 0
                    && self.angle_depth == 0
                    && self.block_comments == 0 =>
                {
                    return Some(SignatureBoundary::Block);
                }
                b',' if self.terminate_on_comma
                    && self.parentheses == 0
                    && self.brackets == 0
                    && self.angle_depth == 0
                    && self.block_comments == 0 =>
                {
                    return Some(SignatureBoundary::Member);
                }
                b';' if self.parentheses == 0
                    && self.brackets == 0
                    && self.angle_depth == 0
                    && self.block_comments == 0 =>
                {
                    return Some(SignatureBoundary::Statement);
                }
                _ => {}
            }
            index = index.saturating_add(1);
        }
        None
    }
}

/// Names the lexical boundaries that can end an attached declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SignatureBoundary {
    /// Ends a body-bearing item, field, or variant.
    Block,
    /// Ends a comma-separated struct field or enum variant.
    Member,
    /// Ends a semicolon-terminated item or member.
    Statement,
}

#[cfg(test)]
mod tests {
    use super::{full_document_scope, markdown_touched_scopes, rust_touched_scopes};

    #[test]
    fn markdown_scopes_keep_nested_headings_independent() {
        let content = concat!(
            "Preamble\n",
            "# Parent\n",
            "Parent body\n",
            "### Sub\n",
            "Sub body\n",
            "## Sibling\n",
            "Sibling body\n",
        );
        assert_eq!(markdown_touched_scopes(content, &[1]), ranges(&[(1, 1)]));
        assert_eq!(markdown_touched_scopes(content, &[4]), ranges(&[(4, 5)]));
        assert_eq!(markdown_touched_scopes(content, &[3]), ranges(&[(2, 3)]));
    }

    #[test]
    fn markdown_scopes_ignore_front_matter_fences_and_comments() {
        let content = concat!(
            "---\n",
            "title: Hidden\n",
            "---\n",
            "<!-- hidden heading -->\n",
            "# Visible\n",
            "Body\n",
            "```text\n",
            "## hidden\n",
            "```\n",
            "<!--\n",
            "# hidden comment\n",
            "-->\n",
        );
        assert!(markdown_touched_scopes(content, &[1, 2, 4, 8, 11]).is_empty());
        assert_eq!(
            markdown_touched_scopes(content, &[5, 6]),
            ranges(&[(5, 12)])
        );
    }

    #[test]
    fn markdown_without_heading_has_one_preamble_scope() {
        assert_eq!(
            markdown_touched_scopes("First\nSecond\n", &[2]),
            ranges(&[(1, 2)])
        );
    }

    #[test]
    fn markdown_fence_indented_four_spaces_does_not_hide_following_heading() {
        let content = "    ```\nnot a fence\n## Heading\nBody\n";
        assert_eq!(markdown_touched_scopes(content, &[3]), ranges(&[(3, 4)]));
    }

    #[test]
    fn rust_scopes_select_only_touched_documentation_blocks() {
        let content = concat!(
            "//! Module contract.\n",
            "\n",
            "/// Public item.\n",
            "/// More detail.\n",
            "#[cfg(feature = \"x\")]\n",
            "pub fn item(\n",
            "    value: &str,\n",
            ") {\n",
            "    let _ = value;\n",
            "}\n",
        );
        assert_eq!(rust_touched_scopes(content, &[1]), ranges(&[(1, 1)]));
        assert_eq!(
            rust_touched_scopes(content, &[3, 4, 5, 6, 8]),
            ranges(&[(3, 4)])
        );
        assert!(rust_touched_scopes(content, &[9, 10]).is_empty());
    }

    #[test]
    fn rust_scopes_track_multiline_attributes_and_semicolon_signatures() {
        let content = concat!(
            "/// Constant contract.\n",
            "#[\n",
            "    deprecated(\n",
            "        note = \"use another\"\n",
            "    )\n",
            "]\n",
            "pub const VALUE: usize = 1;\n",
            "\n",
            "/// Later block.\n",
        );
        assert_eq!(rust_touched_scopes(content, &[4, 7]), ranges(&[(1, 1)]));
        assert_eq!(rust_touched_scopes(content, &[9]), ranges(&[(9, 9)]));
    }

    #[test]
    fn rust_scopes_stop_at_body_after_lifetime_return_type() {
        let content = concat!(
            "/// Contract.\n",
            "fn name() -> &'static str {\n",
            "    \"body\"\n",
            "}\n",
        );
        assert!(rust_touched_scopes(content, &[3]).is_empty());
        assert_eq!(rust_touched_scopes(content, &[2]), ranges(&[(1, 1)]));
    }

    #[test]
    fn rust_scopes_keep_array_semicolon_inside_multiline_signature() {
        let content = concat!(
            "/// Contract.\n",
            "pub fn name(\n",
            "    bytes: [u8; 32],\n",
            "    edited: usize,\n",
            ") {\n",
            "}\n",
        );
        assert_eq!(rust_touched_scopes(content, &[4]), ranges(&[(1, 1)]));
        assert!(rust_touched_scopes(content, &[6]).is_empty());
    }

    #[test]
    fn rust_scopes_stop_documented_field_before_sibling_field() {
        let content = concat!(
            "/// First contract.\n",
            "pub first: usize,\n",
            "pub second: usize,\n",
        );
        assert_eq!(rust_touched_scopes(content, &[2]), ranges(&[(1, 1)]));
        assert!(rust_touched_scopes(content, &[3]).is_empty());
    }

    #[test]
    fn rust_scopes_stop_bare_private_field_before_sibling_field() {
        let content = concat!(
            "struct Item {\n",
            "    /// First contract.\n",
            "    first: usize,\n",
            "    second: usize,\n",
            "}\n",
        );
        assert_eq!(rust_touched_scopes(content, &[3]), ranges(&[(2, 2)]));
        assert!(rust_touched_scopes(content, &[4]).is_empty());
    }

    #[test]
    fn rust_scopes_keep_comma_inside_multiline_generic_field_nested() {
        let content = concat!(
            "struct Item {\n",
            "    /// Value contract.\n",
            "    value: Result<T,\n",
            "        E>,\n",
            "}\n",
        );
        assert_eq!(rust_touched_scopes(content, &[4]), ranges(&[(2, 2)]));
    }

    #[test]
    fn rust_scopes_stop_enum_variant_before_sibling_variant() {
        let content = concat!(
            "enum Item {\n",
            "    /// First contract.\n",
            "    First,\n",
            "    Second,\n",
            "}\n",
        );
        assert_eq!(rust_touched_scopes(content, &[3]), ranges(&[(2, 2)]));
        assert!(rust_touched_scopes(content, &[4]).is_empty());
    }

    #[test]
    fn rust_scopes_scan_multiline_generic_item_signature_to_body() {
        let content = concat!(
            "/// Contract.\n",
            "fn item<\n",
            "    T,\n",
            "    U,\n",
            ">(\n",
            "    first: T,\n",
            "    second: U,\n",
            ") where\n",
            "    T: Clone,\n",
            "    U: Debug,\n",
            "{\n",
            "    consume(first, second);\n",
            "}\n",
        );
        assert_eq!(rust_touched_scopes(content, &[4, 7, 10]), ranges(&[(1, 1)]));
        assert!(rust_touched_scopes(content, &[12]).is_empty());
    }

    #[test]
    fn full_document_scope_handles_empty_and_nonempty_inputs() {
        assert!(full_document_scope("").is_empty());
        assert_eq!(full_document_scope("One\nTwo"), ranges(&[(1, 2)]));
    }

    /// Builds concise expected scopes while keeping tests independent of constructors.
    fn ranges(values: &[(usize, usize)]) -> Vec<crate::LineRange> {
        values
            .iter()
            .map(|(start, end)| crate::LineRange {
                start_line: std::num::NonZeroUsize::new(*start).unwrap(),
                end_line: std::num::NonZeroUsize::new(*end).unwrap(),
            })
            .collect()
    }
}

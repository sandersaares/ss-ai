//! Deterministic Markdown prose extraction and Rust documentation scanning.

use std::sync::LazyLock;

use regex::{Captures, Regex};
static INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`+[^`\n]+`+").expect("inline-code regex is valid"));
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https?://[^[:space:]]+|www\.[^[:space:]]+").expect("URL regex is valid")
});
static LINK_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").expect("Markdown-link regex is valid"));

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

/// Tracks lexical contexts that can span Rust source lines.
#[derive(Clone, Debug, Eq, PartialEq)]
enum RustLineState {
    /// Normal top-level Rust code.
    Normal,
    /// A nested block comment with the retained nesting depth.
    BlockComment(usize),
    /// A normal or byte string, retaining whether the next character is escaped.
    String { escaped: bool },
    /// A raw or raw-byte string terminated by a quote and the exact hash count.
    RawString { hashes: usize },
}

/// Identifies exactly which physical Rust lines start with documentation comments.
#[must_use]
pub(crate) fn rust_doc_comment_lines(source: &str) -> Vec<bool> {
    let mut state = RustLineState::Normal;
    source
        .lines()
        .map(|line| {
            let documentation = state == RustLineState::Normal && {
                let trimmed = line.trim_start();
                (trimmed.starts_with("///") && !trimmed.starts_with("////"))
                    || trimmed.starts_with("//!")
            };
            scan_rust_line(line.as_bytes(), &mut state);
            // A backslash immediately before a physical newline continues the
            // string; the newline consumes that escape before the next line.
            if matches!(state, RustLineState::String { escaped: true }) {
                state = RustLineState::String { escaped: false };
            }
            documentation
        })
        .collect()
}

/// Advances the lexical state through one physical Rust source line.
fn scan_rust_line(line: &[u8], state: &mut RustLineState) {
    let mut index = 0;
    while index < line.len() {
        let byte = line
            .get(index)
            .copied()
            .expect("the loop index is bounded by the line length");
        match state {
            RustLineState::BlockComment(depth) => {
                if line.get(index..index.saturating_add(2)) == Some(b"/*") {
                    *depth = depth.saturating_add(1);
                    index = index.saturating_add(2);
                } else if line.get(index..index.saturating_add(2)) == Some(b"*/") {
                    *depth = depth.saturating_sub(1);
                    index = index.saturating_add(2);
                    if *depth == 0 {
                        *state = RustLineState::Normal;
                    }
                } else {
                    index = index.saturating_add(1);
                }
            }
            RustLineState::String { escaped } => {
                if *escaped {
                    *escaped = false;
                } else if byte == b'\\' {
                    *escaped = true;
                } else if byte == b'"' {
                    *state = RustLineState::Normal;
                }
                index = index.saturating_add(1);
            }
            RustLineState::RawString { hashes } => {
                if byte == b'"'
                    && line
                        .get(
                            index.saturating_add(1)
                                ..index.saturating_add(1).saturating_add(*hashes),
                        )
                        .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#'))
                {
                    index = index.saturating_add(1).saturating_add(*hashes);
                    *state = RustLineState::Normal;
                } else {
                    index = index.saturating_add(1);
                }
            }
            RustLineState::Normal => {
                if line.get(index..index.saturating_add(2)) == Some(b"//") {
                    break;
                }
                if line.get(index..index.saturating_add(2)) == Some(b"/*") {
                    *state = RustLineState::BlockComment(1);
                    index = index.saturating_add(2);
                    continue;
                }
                if line.get(index) == Some(&b'b')
                    && line.get(index.saturating_add(1)) == Some(&b'"')
                {
                    *state = RustLineState::String { escaped: false };
                    index = index.saturating_add(2);
                    continue;
                }
                if line.get(index..index.saturating_add(2)) == Some(b"b'")
                    && let Some(end) = rust_char_literal_end(line, index.saturating_add(1))
                {
                    index = end;
                    continue;
                }
                let raw_start = if line.get(index) == Some(&b'r') {
                    Some(index.saturating_add(1))
                } else if line.get(index..index.saturating_add(2)) == Some(b"br") {
                    Some(index.saturating_add(2))
                } else {
                    None
                };
                if let Some(hash_start) = raw_start {
                    let quote = (hash_start..line.len())
                        .take_while(|position| line.get(*position).copied() == Some(b'#'))
                        .count()
                        .saturating_add(hash_start);
                    if line.get(quote) == Some(&b'"') {
                        *state = RustLineState::RawString {
                            hashes: quote.saturating_sub(hash_start),
                        };
                        index = quote.saturating_add(1);
                        continue;
                    }
                }
                if byte == b'"' {
                    *state = RustLineState::String { escaped: false };
                } else if byte == b'\''
                    && let Some(end) = rust_char_literal_end(line, index)
                {
                    index = end;
                    continue;
                }
                index = index.saturating_add(1);
            }
        }
    }
}

/// Finds the byte after a complete Rust character or byte literal.
pub(crate) fn rust_char_literal_end(line: &[u8], quote_index: usize) -> Option<usize> {
    let mut escaped = false;
    for close in quote_index.saturating_add(1)..line.len() {
        let byte = *line.get(close)?;
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'\''
            && is_rust_char_literal_body(line.get(quote_index.saturating_add(1)..close)?)
        {
            return close.checked_add(1);
        }
    }
    None
}

/// Validates the forms that Rust permits inside one character or byte literal.
fn is_rust_char_literal_body(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    if body.first() != Some(&b'\\') {
        return std::str::from_utf8(body).is_ok_and(|text| text.chars().count() == 1);
    }
    match body {
        [b'\\', b'n' | b'r' | b't' | b'\\' | b'0' | b'\'' | b'"'] => true,
        [b'\\', b'x', high, low] => high.is_ascii_hexdigit() && low.is_ascii_hexdigit(),
        [b'\\', b'u', b'{', digits @ .., b'}'] if (1..=6).contains(&digits.len()) => {
            digits.iter().all(u8::is_ascii_hexdigit)
        }
        _ => false,
    }
}

/// Implements prose extraction with an explicit inline-code preservation policy.
fn extract_prose_with(source: &str, preserve_inline_code: bool) -> String {
    let mut output = String::new();
    let mut fence: Option<(char, usize, usize)> = None;
    let mut in_html_comment = false;
    let mut previous_container = MarkdownContainer::None;
    let source_lines = source.lines().collect::<Vec<_>>();
    let mut in_front_matter = source_lines
        .first()
        .is_some_and(|line| line.trim() == "---")
        && source_lines.iter().skip(1).any(|line| line.trim() == "---");

    for (index, line) in source_lines.iter().copied().enumerate() {
        if in_front_matter {
            if index > 0 && line.trim() == "---" {
                in_front_matter = false;
            }
            push_paragraph_break(&mut output);
            continue;
        }
        let (block_line, blockquote_depth) = strip_blockquote_prefixes(line);
        let trimmed = block_line.trim_start();
        if let Some((open_character, open_length, open_depth)) = fence {
            if let Some((character, length)) = fence_marker(trimmed, false)
                && character == open_character
                && length >= open_length
                && blockquote_depth == open_depth
                && trimmed.chars().skip(length).all(char::is_whitespace)
            {
                fence = None;
            }
            push_paragraph_break(&mut output);
            continue;
        }

        let line = strip_html_comments(line, &mut in_html_comment);
        if in_html_comment && line.trim().is_empty() {
            push_paragraph_break(&mut output);
            previous_container = MarkdownContainer::None;
            continue;
        }
        let (block_line, blockquote_depth) = strip_blockquote_prefixes(&line);
        let trimmed = block_line.trim_start();
        if let Some((character, length)) = fence_marker(trimmed, true) {
            fence = Some((character, length, blockquote_depth));
            push_paragraph_break(&mut output);
            previous_container = MarkdownContainer::None;
            continue;
        }
        if block_line.trim().is_empty() || line.trim().is_empty() {
            push_paragraph_break(&mut output);
            previous_container = MarkdownContainer::None;
            continue;
        }
        let adjacent_table_delimiter = source_lines
            .get(index.saturating_sub(1))
            .is_some_and(|line| is_table_delimiter_line(strip_blockquote_prefixes(line).0))
            || source_lines
                .get(index.saturating_add(1))
                .is_some_and(|line| is_table_delimiter_line(strip_blockquote_prefixes(line).0));
        let container = markdown_container(&line, adjacent_table_delimiter);
        let structural = container != MarkdownContainer::None;
        let line = strip_markdown(&line, preserve_inline_code);
        if (container == MarkdownContainer::Blockquote
            && previous_container == MarkdownContainer::Blockquote)
            || container == MarkdownContainer::None
                && matches!(
                    previous_container,
                    MarkdownContainer::List | MarkdownContainer::Blockquote
                )
        {
            push_joined_line(&mut output, &line);
        } else if structural {
            push_separate_line(&mut output, &line);
        } else {
            push_paragraph_line(&mut output, &line);
        }
        previous_container = container;
    }
    output
}

/// Classifies Markdown constructs that retain or interrupt soft-wrap boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MarkdownContainer {
    /// Plain paragraph continuation.
    None,
    /// A list item, whose following plain lines remain part of the item.
    List,
    /// A blockquote line, whose following quote or plain lines remain part of it.
    Blockquote,
    /// A non-container Markdown construct that interrupts paragraph continuation.
    Structural,
}

/// Removes repeated Markdown blockquote prefixes and reports their nesting depth.
fn strip_blockquote_prefixes(mut line: &str) -> (&str, usize) {
    let mut depth = 0;
    loop {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('>') else {
            return (trimmed, depth);
        };
        depth = depth.saturating_add(1);
        line = rest.strip_prefix(' ').unwrap_or(rest);
    }
}

/// Returns a fence character and run length when the line starts with a fence.
fn fence_marker(line: &str, opening: bool) -> Option<(char, usize)> {
    let character = line.chars().next()?;
    if !matches!(character, '`' | '~') {
        return None;
    }
    let length = line.chars().take_while(|item| *item == character).count();
    (length >= 3 && (opening || line.chars().skip(length).all(char::is_whitespace)))
        .then_some((character, length))
}

/// Recognizes Markdown constructs whose line boundaries convey structure.
fn markdown_container(line: &str, adjacent_table_delimiter: bool) -> MarkdownContainer {
    let trimmed = line.trim_start();
    let ordered = trimmed.split_once(['.', ')']).is_some_and(|(label, rest)| {
        !label.is_empty()
            && label.chars().all(|character| character.is_ascii_digit())
            && rest.starts_with(' ')
    });
    let list = ["- ", "* ", "+ "]
        .iter()
        .any(|marker| trimmed.starts_with(marker))
        || ordered;
    if trimmed.starts_with('>') {
        MarkdownContainer::Blockquote
    } else if list {
        MarkdownContainer::List
    } else if is_structural_block_line(trimmed, adjacent_table_delimiter) {
        MarkdownContainer::Structural
    } else {
        MarkdownContainer::None
    }
}

/// Recognizes Markdown constructs whose line boundaries convey structure.
fn is_structural_block_line(trimmed: &str, adjacent_table_delimiter: bool) -> bool {
    let thematic = trimmed
        .chars()
        .filter(|character| !character.is_whitespace())
        .all(|character| matches!(character, '*' | '-' | '_'))
        && trimmed
            .chars()
            .filter(|character| !character.is_whitespace())
            .count()
            >= 3;
    thematic || trimmed.starts_with('#') || is_table_row(trimmed, adjacent_table_delimiter)
}

/// Recognizes a pipe table row without treating inline-code operators as delimiters.
fn is_table_row(line: &str, adjacent_table_delimiter: bool) -> bool {
    let without_inline_code = INLINE_CODE.replace_all(line, "");
    without_inline_code.contains('|')
        && (without_inline_code.trim_start().starts_with('|') || adjacent_table_delimiter)
}

/// Recognizes a Markdown table delimiter independently of ordinary prose pipes.
fn is_table_delimiter_line(line: &str) -> bool {
    let without_inline_code = INLINE_CODE.replace_all(line, "");
    let trimmed = without_inline_code.trim();
    if !trimmed.contains('|') {
        return false;
    }
    let cells = trimmed
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect::<Vec<_>>();
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let delimiter = cell
                .strip_prefix(':')
                .unwrap_or(cell)
                .strip_suffix(':')
                .unwrap_or_else(|| cell.strip_prefix(':').unwrap_or(cell));
            delimiter.len() >= 3 && delimiter.chars().all(|character| character == '-')
        })
}

/// Adds a blank separator without growing repeated excluded lines.
fn push_paragraph_break(output: &mut String) {
    if output.is_empty() {
        return;
    }
    while output.ends_with(' ') {
        output.pop();
    }
    if !output.ends_with("\n\n") {
        if output.ends_with('\n') {
            output.push('\n');
        } else {
            output.push_str("\n\n");
        }
    }
}

/// Keeps a structural Markdown line separate from adjacent content.
fn push_separate_line(output: &mut String, line: &str) {
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(line);
    output.push('\n');
}

/// Joins consecutive plain Markdown lines as one soft-wrapped paragraph.
fn push_paragraph_line(output: &mut String, line: &str) {
    if let Some(previous) = output.chars().last()
        && previous != '\n'
    {
        output.push(' ');
    }
    output.push_str(line);
}

/// Joins one soft-wrapped container continuation onto its preceding line.
fn push_joined_line(output: &mut String, line: &str) {
    while output.ends_with('\n') {
        output.pop();
    }
    if !output.is_empty() {
        output.push(' ');
    }
    output.push_str(line);
}

/// Recognizes Rust source paths independently of suffix casing.
pub(crate) fn is_rust_source(source_path: &str) -> bool {
    source_path
        .get(source_path.len().saturating_sub(3)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".rs"))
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
    let line = INLINE_CODE.replace_all(line, |captures: &Captures<'_>| {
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
    let line = line.trim_start();
    let line = line
        .strip_prefix("# ")
        .or_else(|| line.strip_prefix("> "))
        .or_else(|| line.strip_prefix("- "))
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
        .unwrap_or_else(|| line.trim_start_matches('#'));
    line.trim().to_owned()
}

/// Counts prose tokens using one shared token definition across report metrics and rewrites.
#[must_use]
pub(crate) fn word_count(text: &str) -> usize {
    text.split(|character: char| !(character.is_alphanumeric() || matches!(character, '\'' | '-')))
        .filter(|word| !word.is_empty())
        .count()
}

#[cfg(test)]
mod tests {
    use super::{extract_change_prose, extract_prose, rust_doc_comment_lines};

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
    fn soft_wrapped_paragraphs_join_without_merging_structural_lines() {
        let prose = extract_prose(
            "# Heading\n\nFirst paragraph line\nsecond paragraph line.\n\n- Item one\n- Item two\n",
        );
        assert_eq!(
            prose,
            "Heading\n\nFirst paragraph line second paragraph line.\n\nItem one\nItem two\n"
        );
    }

    #[test]
    fn rust_documentation_detection_observes_lexical_context() {
        let source = concat!(
            "/* outer\n",
            "  /* nested */\n",
            "  /// inside block\n",
            "*/\n",
            "const NORMAL: &str = \"quote \\\\\" /// not documentation\";\n",
            "const MULTILINE: &str = \"start\n",
            "/// inside normal string\";\n",
            "const RAW: &str = r#\"raw\n",
            "//! inside raw\n",
            "\"#;\n",
            "const BYTE_RAW: &[u8] = br##\"bytes\n",
            "/// inside byte raw\n",
            "\"##;\n",
            "/// Documentation\n",
            "//! Inner documentation\n",
            "//// Ordinary comment\n",
        );

        assert_eq!(
            rust_doc_comment_lines(source),
            [
                false, false, false, false, false, false, false, false, false, false, false, false,
                false, true, true, false,
            ]
        );
    }

    #[test]
    fn rust_character_literals_do_not_hide_following_documentation() {
        let source = concat!(
            "const QUOTE: char = '\"';\n",
            "/// Documentation after quote\n",
            "const QUOTE_ESCAPE: char = '\\'';\n",
            "/// Documentation after escaped quote\n",
            "const BACKSLASH: char = '\\\\';\n",
            "const HEX: char = '\\x27';\n",
            "const UNICODE: char = '\\u{27}';\n",
            "const BYTE: u8 = b'\"';\n",
            "fn lifetime<'static_like>() {}\n",
            "//! Module documentation\n",
        );

        assert_eq!(
            rust_doc_comment_lines(source),
            [
                false, true, false, true, false, false, false, false, false, true
            ]
        );
    }

    #[test]
    fn container_continuations_and_tables_preserve_markdown_structure() {
        let prose = extract_prose(concat!(
            "- First list item\n",
            "  continues here\n",
            "\n",
            "> First quote\n",
            "> continues here\n",
            "and here\n",
            "\n",
            "col1 | col2\n",
            "--- | ---\n",
            "one | two\n",
            "\n",
            "After table.\n",
        ));

        assert!(prose.contains("First list item continues here"));
        assert!(prose.contains("First quote continues here and here"));
        assert!(prose.contains("col1 | col2\n"));
        assert!(prose.contains("one | two\n"));
        assert!(prose.ends_with("After table."));
    }

    #[test]
    fn fences_in_blockquotes_track_character_and_length() {
        let prose = extract_prose(concat!(
            "> ````rust\n",
            "> visible code\n",
            "> ```\n",
            "> still code\n",
            "> ````\n",
            "Visible prose.\n",
            "\n",
            "> ~~~\n",
            "> hidden\n",
            "> ~~~\n",
        ));

        assert_eq!(prose, "Visible prose.\n\n");
    }

    #[test]
    fn fences_close_only_at_their_opening_blockquote_depth() {
        let prose = extract_prose(concat!(
            "```text\n",
            "hidden code\n",
            "> ```\n",
            "still hidden code\n",
            "```\n",
            "Visible prose.\n",
        ));

        assert_eq!(prose, "Visible prose.");
    }

    #[test]
    fn blank_blockquote_lines_break_paragraphs() {
        assert_eq!(
            extract_prose("> First paragraph.\n>\n> Second paragraph.\n"),
            "First paragraph.\n\nSecond paragraph.\n"
        );
    }

    #[test]
    fn inline_code_pipes_do_not_make_paragraphs_structural() {
        assert_eq!(
            extract_prose("Use `a | b` to\ncontinue the paragraph.\n"),
            "Use Item to continue the paragraph."
        );
        assert_eq!(
            extract_prose("| a | b |\n| --- | --- |\n| c | d |\n"),
            "| a | b |\n| --- | --- |\n| c | d |\n"
        );
    }

    #[test]
    fn trailing_rust_string_continuation_does_not_hide_following_doc_comment() {
        let source = concat!(
            "const VALUE: &str = \"continued\\\n",
            "suffix\";\n",
            "/// Visible contract.\n",
        );
        assert_eq!(rust_doc_comment_lines(source), [false, false, true]);
    }

    #[test]
    fn markdown_extraction_preserves_negative_numbers_and_unmatched_thematic_breaks() {
        let prose = extract_change_prose("---\nThe value may be -1.");
        assert!(prose.contains("-1"));
        assert!(prose.contains("The value may be -1."));
    }

    #[test]
    fn fence_markers_inside_html_comments_do_not_hide_visible_prose() {
        let prose = extract_prose(concat!(
            "<!-- hidden\n",
            "```text\n",
            "still hidden\n",
            "-->\n",
            "The caller must validate input.\n",
        ));
        assert!(prose.contains("The caller must validate input."));
        assert!(!prose.contains("still hidden"));
    }

    #[test]
    fn bounded_markdown_sequences_preserve_visible_markers() {
        let blocks = [
            "",
            "---\ntitle: hidden\n---\n",
            "```text\nhidden code\n```\n",
            "~~~text\nhidden code\n~~~\n",
            "<!-- hidden -->\n",
            "<!--\n```text\nhidden comment\n-->\n",
        ];
        for (index, prefix) in blocks.iter().enumerate() {
            for suffix in blocks {
                let source = format!("{prefix}Visible-{index} `-1` prose.\n{suffix}Tail-{index}.");
                for prose in [extract_prose(&source), extract_change_prose(&source)] {
                    assert!(prose.contains(&format!("Tail-{index}")));
                    assert!(prose.contains(&format!("Visible-{index}")));
                    assert!(!prose.contains("hidden code"));
                }
            }
        }
    }
}

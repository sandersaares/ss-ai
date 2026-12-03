//! Narrow source-pattern fallback for languages without parser ownership.

use std::num::NonZeroUsize;

use crate::model::{AssertionSite, ScanDiagnostic, TestCase};

use super::inventory::{SourceCrossCheck, next_assertion_id, next_test_id};
use super::rust::rust_macro_kind;

/// Tracks bracket delimiters in Python decorators without treating strings as syntax.
#[derive(Default)]
struct PythonDecoratorState {
    depth: isize,
    quote: Option<(char, bool)>,
    escaped: bool,
}

impl PythonDecoratorState {
    /// Consumes one line and reports whether it remains part of a decorator.
    fn consume(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        let active = trimmed.starts_with('@') || self.depth > 0 || self.quote.is_some();
        if !active {
            return false;
        }
        let characters = line.chars().collect::<Vec<_>>();
        let mut index = 0;
        while let Some(character) = characters.get(index).copied() {
            if let Some((delimiter, triple)) = self.quote {
                if self.escaped {
                    self.escaped = false;
                } else if character == '\\' {
                    self.escaped = true;
                } else if triple
                    && characters
                        .get(index..index.saturating_add(3))
                        .is_some_and(|rest| rest == [delimiter, delimiter, delimiter])
                {
                    self.quote = None;
                    index = index.saturating_add(3);
                    continue;
                } else if !triple && character == delimiter {
                    self.quote = None;
                }
                index = index.saturating_add(1);
                continue;
            }
            match character {
                '#' => break,
                '\'' | '"' => {
                    let triple = characters
                        .get(index.saturating_add(1)..index.saturating_add(3))
                        .is_some_and(|rest| rest == [character, character]);
                    self.quote = Some((character, triple));
                    index = index.saturating_add(if triple { 3 } else { 1 });
                    continue;
                }
                '(' | '[' | '{' => self.depth = self.depth.saturating_add(1),
                ')' | ']' | '}' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
            index = index.saturating_add(1);
        }
        if self.quote.is_some_and(|(_, triple)| !triple) {
            self.quote = None;
            self.escaped = false;
        }
        true
    }
}

/// Locates a likely macro name in text when the Rust file cannot be parsed.
fn first_macro_name(line: &str) -> Option<&str> {
    let prefix = line.get(..line.find('!')?)?.trim();
    let name = prefix
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .next_back()?
        .trim();
    (!name.is_empty()).then_some(name)
}

/// Uses narrow text patterns when no parser is available or valid syntax is absent.
pub(super) fn scan_heuristically(
    tests: &mut Vec<TestCase>,
    assertions: &mut Vec<AssertionSite>,
    diagnostics: &mut Vec<ScanDiagnostic>,
    path: &str,
    language: &str,
    file_sha256: &str,
    lines: &[&str],
) {
    let rust_documentation = (language == "rust").then(|| rust_documentation_lines(lines));
    let powershell_here_strings =
        (language == "powershell").then(|| powershell_here_string_lines(lines));
    let file_test_start = tests.len();
    let mut follows_test_attribute = false;
    let mut test_attribute_line = None;
    let mut pending_owner_attributes = false;
    let mut python_decorator = PythonDecoratorState::default();
    for (index, line) in lines.iter().enumerate() {
        if rust_documentation
            .as_ref()
            .and_then(|documented| documented.get(index))
            .is_some_and(|documented| *documented)
            || powershell_here_strings
                .as_ref()
                .and_then(|here_strings| here_strings.get(index))
                .is_some_and(|in_here_string| *in_here_string)
        {
            // Rustdoc examples and PowerShell here-string bodies are data/documentation, not test declarations.
            follows_test_attribute = false;
            continue;
        }
        let trimmed = line.trim();
        if matches!(language, "csharp" | "java" | "kotlin")
            && (trimmed.starts_with('[') || trimmed.starts_with('@'))
            && !trimmed.starts_with("@Test")
        {
            pending_owner_attributes = true;
            test_attribute_line.get_or_insert(index);
        }
        let python_decorator_line = language == "python" && python_decorator.consume(trimmed);
        let inline_marker_declaration = matches!(language, "java" | "kotlin")
            && trimmed.starts_with("@Test ")
            && trimmed.len() > "@Test ".len();
        if (matches!(language, "csharp" | "java" | "kotlin")
            && (trimmed.starts_with("[Fact")
                || trimmed.starts_with("[Theory")
                || trimmed.starts_with("@Test"))
            && !inline_marker_declaration)
            || python_decorator_line
        {
            follows_test_attribute = true;
            if !pending_owner_attributes {
                test_attribute_line.get_or_insert(index);
            }
            pending_owner_attributes = true;
            continue;
        }
        if inline_marker_declaration {
            follows_test_attribute = true;
            test_attribute_line.get_or_insert(index);
        }
        if follows_test_attribute
            && matches!(language, "java" | "kotlin")
            && trimmed.starts_with('@')
            && !inline_marker_declaration
        {
            continue;
        }
        let declaration_source = if inline_marker_declaration {
            trimmed.strip_prefix("@Test ").unwrap_or(trimmed)
        } else {
            line
        };
        if let Some(name) =
            heuristic_test_name(language, declaration_source, follows_test_attribute)
        {
            let declaration_line = test_attribute_line.unwrap_or(index);
            tests.push(TestCase {
                id: next_test_id(tests),
                name,
                kind: "heuristic".to_owned(),
                language: language.to_owned(),
                path: path.to_owned(),
                line: NonZeroUsize::MIN.saturating_add(declaration_line),
                end_line: heuristic_test_end(language, lines, index),
                direct_assertion_ids: Vec::new(),
                shared_assertion_ids: Vec::new(),
            });
            if inline_marker_declaration {
                follows_test_attribute = false;
                test_attribute_line = None;
                pending_owner_attributes = false;
            }
        }
        if inline_marker_declaration
            || (!trimmed.is_empty()
                && !trimmed.starts_with('[')
                && !trimmed.starts_with('@')
                && python_decorator.depth == 0)
        {
            follows_test_attribute = false;
            test_attribute_line = None;
            pending_owner_attributes = false;
        }
    }
    let test_indexes: Vec<usize> = (file_test_start..tests.len()).collect();
    for (index, source_line) in lines.iter().enumerate() {
        if rust_documentation
            .as_ref()
            .and_then(|documented| documented.get(index))
            .is_some_and(|documented| *documented)
            || powershell_here_strings
                .as_ref()
                .and_then(|here_strings| here_strings.get(index))
                .is_some_and(|in_here_string| *in_here_string)
        {
            continue;
        }
        let line = index.saturating_add(1);
        let test = test_indexes
            .iter()
            .rev()
            .filter_map(|candidate| tests.get(*candidate))
            .find(|test| line >= test.line.get() && line <= test.end_line);
        if let Some(kind) = heuristic_assertion_kind(language, source_line) {
            let Some(test) = test else {
                diagnostics.push(ScanDiagnostic {
                    kind: "unownedHeuristicAssertion".to_owned(),
                    path: path.to_owned(),
                    line: Some(line),
                    detail:
                        "The heuristic assertion marker is outside a recognized test body and was not inventoried"
                            .to_owned(),
                });
                continue;
            };
            assertions.push(AssertionSite {
                id: next_assertion_id(assertions),
                kind: kind.to_owned(),
                language: language.to_owned(),
                path: path.to_owned(),
                line: NonZeroUsize::MIN.saturating_add(index),
                end_line: line,
                column: NonZeroUsize::MIN.saturating_add(
                    source_line
                        .len()
                        .saturating_sub(source_line.trim_start().len()),
                ),
                expression: source_line.trim().to_owned(),
                file_sha256: file_sha256.to_owned(),
                owner_line: test.line,
                owner_end_line: test.end_line,
                test_code: true,
                fixture_exclusion_reason: None,
                containing_test_id: Some(test.id.clone()),
                helper_name: None,
                test_trait_callback: false,
                calling_test_ids: vec![test.id.clone()],
                caller_evidence: Vec::new(),
                unresolved_caller_candidates: Vec::new(),
            });
        }
    }
    if language != "rust" {
        diagnostics.push(ScanDiagnostic {
            kind: "heuristicLanguage".to_owned(),
            path: path.to_owned(),
            line: None,
            detail: format!(
                "{language} tests use language-specific text patterns; custom macros and unusual layouts require manual evidence"
            ),
        });
    }
}

/// Finds the conservative end of one text-recognized test body.
fn heuristic_test_end(language: &str, lines: &[&str], declaration: usize) -> usize {
    if language == "python" {
        let indentation = lines
            .get(declaration)
            .map_or(0, |line| line.len().saturating_sub(line.trim_start().len()));
        let signature_end = python_signature_end(lines, declaration);
        for (index, line) in lines
            .iter()
            .enumerate()
            .skip(signature_end.saturating_add(1))
        {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let current = line.len().saturating_sub(line.trim_start().len());
            if current <= indentation {
                return index;
            }
        }
        return lines.len();
    }

    if matches!(language, "javascript" | "typescript") {
        return javascript_test_end(lines, declaration);
    }

    if language == "powershell" {
        return powershell_test_end(lines, declaration);
    }

    let mut depth = 0_isize;
    let mut opened = false;
    let mut lexical = CLikeLexState::default();
    for (index, line) in lines.iter().enumerate().skip(declaration) {
        let (opens, closes) = structural_braces(line, language, &mut lexical);
        for _ in 0..opens {
            opened = true;
            depth = depth.saturating_add(1);
        }
        if opened {
            for _ in 0..closes {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index.saturating_add(1);
                }
            }
        }
    }
    declaration.saturating_add(1)
}

/// Retains one conservative structural owner span for deletion identity.
pub(super) fn heuristic_owner_end(language: &str, lines: &[&str], declaration: usize) -> usize {
    heuristic_test_end(language, lines, declaration)
}

/// Locates the end of a JavaScript test callback instead of an options object.
fn javascript_test_end(lines: &[&str], declaration: usize) -> usize {
    let mut lexical = CLikeLexState::default();
    let mut callback_pending = false;
    let mut callback_depth = 0_usize;
    let mut callback_opened = false;
    let mut function_pending = false;
    let mut parameter_depth: Option<usize> = None;
    let mut identifier = String::new();

    for (index, line) in lines.iter().enumerate().skip(declaration) {
        let mut characters = line.chars().peekable();
        while let Some(character) = characters.next() {
            if lexical.block_comment {
                if character == '*' && characters.peek().is_some_and(|next| *next == '/') {
                    _ = characters.next();
                    lexical.block_comment = false;
                }
                continue;
            }
            if let Some(delimiter) = lexical.quote {
                if delimiter == '`' {
                    if character == delimiter {
                        lexical.quote = None;
                    }
                } else if lexical.escaped {
                    lexical.escaped = false;
                } else if character == '\\' {
                    lexical.escaped = true;
                } else if character == delimiter {
                    lexical.quote = None;
                }
                continue;
            }
            if let Some(parameters_closed) =
                track_function_parameters(character, &mut function_pending, &mut parameter_depth)
            {
                callback_pending |= parameters_closed;
                identifier.clear();
                continue;
            }
            match character {
                '/' if characters.peek().is_some_and(|next| *next == '/') => break,
                '/' if characters.peek().is_some_and(|next| *next == '*') => {
                    _ = characters.next();
                    lexical.block_comment = true;
                }
                '\'' | '"' | '`' => lexical.quote = Some(character),
                '=' if characters.peek().is_some_and(|next| *next == '>') => {
                    _ = characters.next();
                    callback_pending = true;
                    identifier.clear();
                }
                '{' if callback_pending && parameter_depth.is_none() && !callback_opened => {
                    callback_pending = false;
                    callback_opened = true;
                    callback_depth = 1;
                    identifier.clear();
                }
                '{' if callback_opened => {
                    callback_depth = callback_depth.saturating_add(1);
                }
                '}' if callback_opened => {
                    callback_depth = callback_depth.saturating_sub(1);
                    if callback_depth == 0 {
                        return index.saturating_add(1);
                    }
                }
                _ if character.is_ascii_alphanumeric() || matches!(character, '_' | '$') => {
                    identifier.push(character);
                }
                _ => {
                    if identifier == "function" {
                        function_pending = true;
                    }
                    identifier.clear();
                }
            }
        }
        if identifier == "function" {
            function_pending = true;
        }
        identifier.clear();
    }
    declaration.saturating_add(1)
}

/// Tracks a function-expression parameter list and reports when its body can start.
fn track_function_parameters(
    character: char,
    function_pending: &mut bool,
    parameter_depth: &mut Option<usize>,
) -> Option<bool> {
    match character {
        '(' if *function_pending => {
            *function_pending = false;
            *parameter_depth = Some(1);
            Some(false)
        }
        '(' if parameter_depth.is_some() => {
            *parameter_depth = parameter_depth.map(|depth| depth.saturating_add(1));
            Some(false)
        }
        ')' if parameter_depth.is_some() => {
            let depth = parameter_depth.unwrap_or_default().saturating_sub(1);
            if depth == 0 {
                *parameter_depth = None;
                Some(true)
            } else {
                *parameter_depth = Some(depth);
                Some(false)
            }
        }
        _ => None,
    }
}

/// Locates the line where a Python function signature reaches its terminating colon.
fn python_signature_end(lines: &[&str], declaration: usize) -> usize {
    let mut nesting = 0_usize;
    let mut quote = None;
    let mut escaped = false;
    for (index, line) in lines.iter().enumerate().skip(declaration) {
        for character in line.chars() {
            if let Some(delimiter) = quote {
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == delimiter {
                    quote = None;
                }
                continue;
            }
            match character {
                '\'' | '"' => quote = Some(character),
                '#' => break,
                '(' | '[' | '{' => nesting = nesting.saturating_add(1),
                ')' | ']' | '}' => nesting = nesting.saturating_sub(1),
                ':' if nesting == 0 => return index,
                _ => {}
            }
        }
    }
    declaration
}

/// Retains lexical state needed to ignore nonstructural braces across lines.
#[derive(Default)]
struct CLikeLexState {
    quote: Option<char>,
    /// Active PowerShell here-string delimiter (`'\''` for `@'` or `'"'` for `@"`).
    here_string: Option<char>,
    block_comment: bool,
    escaped: bool,
}

/// Locates the end of a PowerShell Pester `It` scriptblock rather than preceding `-ForEach`/`-TestCases` data.
fn powershell_test_end(lines: &[&str], declaration: usize) -> usize {
    let mut lexical = CLikeLexState::default();
    let mut body_opened = false;
    let mut body_depth = 0_usize;
    let mut paren_depth = 0_usize;
    let mut non_body_brace_depth = 0_usize;

    for (index, line) in lines.iter().enumerate().skip(declaration) {
        let line = if let Some(delimiter) = lexical.here_string {
            // PowerShell here-strings end only when the closing delimiter starts at column 0.
            let Some(rest) = strip_powershell_here_string_end(line, delimiter) else {
                continue;
            };
            lexical.here_string = None;
            rest
        } else {
            line
        };
        let mut characters = line.chars().peekable();
        while let Some(character) = characters.next() {
            if lexical.block_comment {
                if character == '#' && characters.peek().is_some_and(|next| *next == '>') {
                    _ = characters.next();
                    lexical.block_comment = false;
                }
                continue;
            }
            if let Some(delimiter) = lexical.quote {
                consume_quoted_char(
                    character,
                    &mut characters,
                    "powershell",
                    delimiter,
                    &mut lexical,
                );
                continue;
            }
            match character {
                '<' if characters.peek().is_some_and(|next| *next == '#') => {
                    _ = characters.next();
                    lexical.block_comment = true;
                }
                '#' => break,
                '`' => {
                    _ = characters.next();
                }
                '@' if characters
                    .peek()
                    .is_some_and(|next| matches!(*next, '\'' | '"')) =>
                {
                    let delimiter = characters.next().unwrap_or('\'');
                    // A PowerShell here-string opens only when `@'` or `@"` ends the line.
                    if characters.clone().all(char::is_whitespace) {
                        lexical.here_string = Some(delimiter);
                        break;
                    }
                    lexical.quote = Some(delimiter);
                }
                '\'' | '"' => lexical.quote = Some(character),
                '(' if !body_opened => paren_depth = paren_depth.saturating_add(1),
                ')' if !body_opened => paren_depth = paren_depth.saturating_sub(1),
                '@' | '$'
                    if !body_opened
                        && paren_depth == 0
                        && characters.peek().is_some_and(|next| *next == '{') =>
                {
                    // Skip hashtable literals `@{ ... }` and braced variables `${ ... }` before the `It` scriptblock.
                    _ = characters.next();
                    non_body_brace_depth = non_body_brace_depth.saturating_add(1);
                }
                '{' => {
                    if body_opened {
                        body_depth = body_depth.saturating_add(1);
                    } else if paren_depth > 0 {
                        // Braces inside parenthesized arguments (such as `-ForEach @(...)`) are not the test body.
                    } else if non_body_brace_depth > 0 {
                        non_body_brace_depth = non_body_brace_depth.saturating_add(1);
                    } else {
                        body_opened = true;
                        body_depth = 1;
                    }
                }
                '}' => {
                    if body_opened {
                        body_depth = body_depth.saturating_sub(1);
                        if body_depth == 0 {
                            return index.saturating_add(1);
                        }
                    } else if paren_depth > 0 {
                        // Closing brace inside parenthesized argument list.
                    } else if non_body_brace_depth > 0 {
                        non_body_brace_depth = non_body_brace_depth.saturating_sub(1);
                    }
                }
                _ => {}
            }
        }
    }
    declaration.saturating_add(1)
}

/// Advances lexical state for one character inside an active quoted literal.
fn consume_quoted_char(
    character: char,
    characters: &mut std::iter::Peekable<std::str::Chars<'_>>,
    language: &str,
    delimiter: char,
    state: &mut CLikeLexState,
) {
    if language == "powershell" {
        if delimiter == '"' && character == '`' {
            state.escaped = true;
        } else if state.escaped {
            state.escaped = false;
        } else if character == delimiter {
            if characters.peek().is_some_and(|next| *next == delimiter) {
                _ = characters.next();
            } else {
                state.quote = None;
            }
        }
    } else if delimiter == '`' {
        if character == delimiter {
            state.quote = None;
        }
    } else if state.escaped {
        state.escaped = false;
    } else if character == '\\' {
        state.escaped = true;
    } else if character == delimiter {
        state.quote = None;
    }
}

/// Counts C-like structural braces while ignoring strings and comments.
fn structural_braces(line: &str, language: &str, state: &mut CLikeLexState) -> (usize, usize) {
    let line = if language == "powershell"
        && let Some(delimiter) = state.here_string
    {
        // PowerShell here-strings end only when the closing delimiter starts at column 0.
        let Some(rest) = strip_powershell_here_string_end(line, delimiter) else {
            return (0, 0);
        };
        state.here_string = None;
        rest
    } else {
        line
    };
    let mut characters = line.chars().peekable();
    let mut opens = 0_usize;
    let mut closes = 0_usize;
    while let Some(character) = characters.next() {
        if state.block_comment {
            let closes_comment = if language == "powershell" {
                character == '#' && characters.peek().is_some_and(|next| *next == '>')
            } else {
                character == '*' && characters.peek().is_some_and(|next| *next == '/')
            };
            if closes_comment {
                _ = characters.next();
                state.block_comment = false;
            }
            continue;
        }
        if let Some(delimiter) = state.quote {
            consume_quoted_char(character, &mut characters, language, delimiter, state);
            continue;
        }
        match character {
            '<' if language == "powershell"
                && characters.peek().is_some_and(|next| *next == '#') =>
            {
                _ = characters.next();
                state.block_comment = true;
            }
            '/' if language != "powershell"
                && characters.peek().is_some_and(|next| *next == '/') =>
            {
                break;
            }
            '/' if language != "powershell"
                && characters.peek().is_some_and(|next| *next == '*') =>
            {
                _ = characters.next();
                state.block_comment = true;
            }
            '#' if language == "powershell" => break,
            '`' if language == "powershell" => {
                _ = characters.next();
            }
            '@' if language == "powershell"
                && characters
                    .peek()
                    .is_some_and(|next| matches!(*next, '\'' | '"')) =>
            {
                let delimiter = characters.next().unwrap_or('\'');
                // A PowerShell here-string opens only when `@'` or `@"` ends the line.
                if characters.clone().all(char::is_whitespace) {
                    state.here_string = Some(delimiter);
                    break;
                }
                state.quote = Some(delimiter);
            }
            '\'' | '"' => state.quote = Some(character),
            '`' if matches!(language, "go" | "javascript" | "typescript") => {
                state.quote = Some(character);
            }
            '{' => opens = opens.saturating_add(1),
            '}' => closes = closes.saturating_add(1),
            _ => {}
        }
    }
    (opens, closes)
}

/// Strips a column-0 PowerShell here-string terminator (`'@` or `"@`) and returns trailing code.
fn strip_powershell_here_string_end(line: &str, delimiter: char) -> Option<&str> {
    match delimiter {
        '\'' => line.strip_prefix("'@"),
        '"' => line.strip_prefix("\"@"),
        _ => None,
    }
}

/// Marks lines strictly inside PowerShell here-string bodies so embedded fixtures are not scanned.
fn powershell_here_string_lines(lines: &[&str]) -> Vec<bool> {
    let mut state = CLikeLexState::default();
    lines
        .iter()
        .map(|line| {
            let inside = if let Some(delimiter) = state.here_string {
                strip_powershell_here_string_end(line, delimiter).is_none()
            } else {
                false
            };
            _ = structural_braces(line, "powershell", &mut state);
            inside
        })
        .collect()
}

/// Maps text-recognized test declarations to their conservative source ranges.
fn heuristic_test_ranges(language: &str, lines: &[&str]) -> Vec<(usize, usize)> {
    let rust_documentation = (language == "rust").then(|| rust_documentation_lines(lines));
    let powershell_here_strings =
        (language == "powershell").then(|| powershell_here_string_lines(lines));
    let mut follows_test_attribute = false;
    let mut attribute_line = None;
    let mut python_decorator = PythonDecoratorState::default();
    let mut ranges = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if rust_documentation
            .as_ref()
            .and_then(|documented| documented.get(index))
            .is_some_and(|documented| *documented)
            || powershell_here_strings
                .as_ref()
                .and_then(|here_strings| here_strings.get(index))
                .is_some_and(|in_here_string| *in_here_string)
        {
            follows_test_attribute = false;
            continue;
        }
        let trimmed = line.trim();
        if matches!(language, "csharp" | "java" | "kotlin")
            && (trimmed.starts_with('[') || trimmed.starts_with('@'))
            && !trimmed.starts_with("@Test")
        {
            attribute_line.get_or_insert(index);
        }
        let python_decorator_line = language == "python" && python_decorator.consume(trimmed);
        let inline_marker_declaration = matches!(language, "java" | "kotlin")
            && trimmed.starts_with("@Test ")
            && trimmed.len() > "@Test ".len();
        if matches!(language, "csharp" | "java" | "kotlin")
            && (trimmed.starts_with("[Fact")
                || trimmed.starts_with("[Theory")
                || trimmed.starts_with("@Test"))
            && !inline_marker_declaration
            || python_decorator_line
        {
            follows_test_attribute = true;
            attribute_line.get_or_insert(index);
            continue;
        }
        if inline_marker_declaration {
            follows_test_attribute = true;
            attribute_line.get_or_insert(index);
        }
        if follows_test_attribute
            && matches!(language, "java" | "kotlin")
            && trimmed.starts_with('@')
            && !inline_marker_declaration
        {
            continue;
        }
        let declaration_source = if inline_marker_declaration {
            trimmed.strip_prefix("@Test ").unwrap_or(trimmed)
        } else {
            line
        };
        if heuristic_test_name(language, declaration_source, follows_test_attribute).is_some() {
            ranges.push((
                attribute_line
                    .map_or_else(|| index.saturating_add(1), |line| line.saturating_add(1)),
                heuristic_test_end(language, lines, index),
            ));
            attribute_line = None;
            if inline_marker_declaration {
                follows_test_attribute = false;
            }
        }
        if inline_marker_declaration
            || (!trimmed.is_empty()
                && !trimmed.starts_with('[')
                && !trimmed.starts_with('@')
                && python_decorator.depth == 0)
        {
            follows_test_attribute = false;
            attribute_line = None;
        }
    }
    ranges
}

/// Checks whether a zero-based source line belongs to a recognized test range.
fn owned_heuristic_line(ranges: &[(usize, usize)], line: usize) -> bool {
    let line = line.saturating_add(1);
    ranges
        .iter()
        .any(|(start, end)| *start <= line && line <= *end)
}

/// Recognizes common test declaration shapes without claiming complete language coverage.
fn heuristic_test_name(language: &str, line: &str, follows_test_attribute: bool) -> Option<String> {
    let trimmed = line.trim();
    match language {
        "rust" => trimmed
            .strip_prefix("#[test]")
            .map(|_| "attribute test".to_owned()),
        "python" => {
            let rest = trimmed
                .strip_prefix("async def ")
                .or_else(|| trimmed.strip_prefix("def "))?;
            let name = rest.split(['(', ':']).next()?;
            name.starts_with("test_").then(|| name.to_owned())
        }
        "go" => {
            let rest = trimmed.strip_prefix("func ")?;
            let name = rest.split('(').next()?;
            (name.starts_with("Test") && !(name == "TestMain" && rest.contains("*testing.M")))
                .then(|| name.to_owned())
        }
        "csharp" => {
            if follows_test_attribute
                && (trimmed.starts_with("public ")
                    || trimmed.starts_with("internal ")
                    || trimmed.starts_with("private "))
            {
                let name = trimmed
                    .split_once('(')?
                    .0
                    .split_whitespace()
                    .last()?
                    .to_owned();
                (!name.is_empty()).then(|| name.clone())
            } else {
                None
            }
        }
        "java" | "kotlin" => {
            if follows_test_attribute {
                let name = trimmed.split('(').next()?.split_whitespace().last()?;
                (!name.is_empty()).then(|| name.to_owned())
            } else {
                None
            }
        }
        "javascript" | "typescript" => ["test(", "it(", "test.only(", "it.only("]
            .iter()
            .find(|prefix| trimmed.starts_with(*prefix))
            .map(|_| trimmed.to_owned()),
        "powershell" => trimmed.strip_prefix("It ").map(str::to_owned),
        _ => None,
    }
}

/// Recognizes only predicates that visibly assert, fail, or expect an exception.
pub(super) fn heuristic_assertion_kind(language: &str, line: &str) -> Option<&'static str> {
    let trimmed = line.trim();
    match language {
        "python" => {
            if trimmed.starts_with("assert ") || trimmed.starts_with("self.assert") {
                Some("assertion")
            } else if trimmed.contains("pytest.raises(") || trimmed.contains("assertRaises") {
                Some("panicExpectation")
            } else {
                None
            }
        }
        "go" => (trimmed.contains(".Fatal(")
            || trimmed.contains(".Fatalf(")
            || trimmed.contains(".Error(")
            || trimmed.contains(".Errorf(")
            || trimmed.contains("assert.")
            || trimmed.contains("require."))
        .then_some("assertion"),
        "csharp" => {
            if trimmed.contains("Assert.Throws")
                || trimmed.contains("Assert.ThrowsAsync")
                || trimmed.contains("Throws.")
            {
                Some("panicExpectation")
            } else if trimmed.contains("Assert.") || trimmed.contains("Should()") {
                Some("assertion")
            } else {
                None
            }
        }
        "java" | "kotlin" => {
            if trimmed.contains("assertThrows")
                || trimmed.contains("expected =")
                || trimmed.contains("shouldThrow")
            {
                Some("panicExpectation")
            } else if trimmed.starts_with("assert ")
                || trimmed.contains("assertTrue(")
                || trimmed.contains("assertFalse(")
                || trimmed.contains("Assertions.")
                || trimmed.contains("Assert.")
            {
                Some("assertion")
            } else {
                None
            }
        }
        "javascript" | "typescript" => {
            if trimmed.contains(".toThrow")
                || trimmed.contains("assert.throws")
                || trimmed.contains("assert.rejects")
            {
                Some("panicExpectation")
            } else if trimmed.contains("expect(")
                || trimmed.starts_with("assert.")
                || trimmed.contains(" assert.")
            {
                Some("assertion")
            } else {
                None
            }
        }
        "powershell" => (trimmed.contains("Should ")
            || trimmed.contains("Should -")
            || trimmed.contains("ShouldThrow"))
        .then_some("assertion"),
        "rust" => {
            if let Some(name) = first_macro_name(trimmed) {
                rust_macro_kind(name)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Marks Rust documentation lines so fallback scanning cannot reinterpret examples as tests.
fn rust_documentation_lines(lines: &[&str]) -> Vec<bool> {
    let mut in_block_doc = false;
    lines
        .iter()
        .map(|line| {
            let trimmed = line.trim_start();
            if in_block_doc {
                if trimmed.contains("*/") {
                    in_block_doc = false;
                }
                return true;
            }
            if trimmed.starts_with("///") || trimmed.starts_with("//!") {
                return true;
            }
            if trimmed.starts_with("/**") || trimmed.starts_with("/*!") {
                in_block_doc = !trimmed
                    .get(3..)
                    .is_some_and(|remainder| remainder.contains("*/"));
                true
            } else {
                false
            }
        })
        .collect()
}

/// Collects raw predicate markers independently from structured source inventory.
pub(super) fn collect_cross_check(path: &str, language: &str, text: &str) -> SourceCrossCheck {
    let source_lines = text.lines().collect::<Vec<_>>();
    let rust_documentation = (language == "rust").then(|| rust_documentation_lines(&source_lines));
    let powershell_here_strings =
        (language == "powershell").then(|| powershell_here_string_lines(&source_lines));
    let owned_ranges = (language != "rust").then(|| heuristic_test_ranges(language, &source_lines));
    let markers = source_lines
        .iter()
        .enumerate()
        .filter(|(index, line)| {
            if rust_documentation
                .as_ref()
                .and_then(|documented| documented.get(*index))
                .is_some_and(|documented| *documented)
                || powershell_here_strings
                    .as_ref()
                    .and_then(|here_strings| here_strings.get(*index))
                    .is_some_and(|in_here_string| *in_here_string)
            {
                return false;
            }
            if let Some(ranges) = &owned_ranges {
                return owned_heuristic_line(ranges, *index)
                    && heuristic_assertion_kind(language, line).is_some();
            }
            let lower = line.to_ascii_lowercase();
            lower.contains("assert")
                || lower.contains("should_panic")
                || lower.contains(".expect(")
                || lower.contains(".unwrap_err(")
                || lower.contains(".expect_err(")
                || lower.contains("pytest.raises")
                || lower.contains("assertthrows")
                || lower.contains("t.throw")
        })
        .count();
    let (source_matchers, source_call_counts) = if language == "rust" {
        // Strip comments and string/char literals so fixture text and scanner patterns
        // are not counted as executable mock predicates.
        let code = strip_rust_strings_and_comments(text);
        (
            code.matches(".withf(").count(),
            code.matches(".times(").count(),
        )
    } else {
        (0, 0)
    };
    SourceCrossCheck {
        path: path.to_owned(),
        marker_lines: markers,
        source_matchers,
        source_call_counts,
    }
}

/// Replaces Rust comments and string or char literals with spaces while preserving code tokens.
fn strip_rust_strings_and_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0_usize;

    while let Some(&byte) = bytes.get(index) {
        if byte == b'/' && bytes.get(index.saturating_add(1)) == Some(&b'/') {
            index = index.saturating_add(2);
            while let Some(&next) = bytes.get(index) {
                if next == b'\n' {
                    break;
                }
                index = index.saturating_add(1);
            }
            output.push(' ');
            continue;
        }
        if byte == b'/' && bytes.get(index.saturating_add(1)) == Some(&b'*') {
            let mut depth = 1_usize;
            index = index.saturating_add(2);
            while depth > 0 && index < bytes.len() {
                if bytes.get(index) == Some(&b'/')
                    && bytes.get(index.saturating_add(1)) == Some(&b'*')
                {
                    depth = depth.saturating_add(1);
                    index = index.saturating_add(2);
                } else if bytes.get(index) == Some(&b'*')
                    && bytes.get(index.saturating_add(1)) == Some(&b'/')
                {
                    depth = depth.saturating_sub(1);
                    index = index.saturating_add(2);
                } else {
                    index = index.saturating_add(1);
                }
            }
            output.push(' ');
            continue;
        }
        if let Some(end) = rust_raw_string_end(bytes, index) {
            index = end;
            output.push(' ');
            continue;
        }
        if byte == b'"' {
            index = rust_quoted_string_end(bytes, index);
            output.push(' ');
            continue;
        }
        if byte == b'\''
            && let Some(end) = rust_char_literal_end(text, bytes, index)
        {
            index = end;
            output.push(' ');
            continue;
        }
        if byte.is_ascii() {
            output.push(char::from(byte));
        } else {
            output.push(' ');
        }
        index = index.saturating_add(1);
    }

    output
}

/// Returns the byte offset immediately after a Rust raw string literal at `start`, if present.
fn rust_raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let preceded_by_ident = start
        .checked_sub(1)
        .and_then(|previous| bytes.get(previous))
        .is_some_and(|previous| previous.is_ascii_alphanumeric() || *previous == b'_');
    if preceded_by_ident {
        return None;
    }

    let prefix_len = match (bytes.get(start), bytes.get(start.saturating_add(1))) {
        (Some(b'r'), _) => 1_usize,
        (Some(b'b' | b'c'), Some(b'r')) => 2_usize,
        _ => return None,
    };

    let mut cursor = start.saturating_add(prefix_len);
    let mut hashes = 0_usize;
    while bytes.get(cursor) == Some(&b'#') {
        hashes = hashes.saturating_add(1);
        cursor = cursor.saturating_add(1);
    }
    if bytes.get(cursor) != Some(&b'"') {
        return None;
    }
    cursor = cursor.saturating_add(1);

    while cursor < bytes.len() {
        if bytes.get(cursor) == Some(&b'"') {
            let mut matched = 0_usize;
            while matched < hashes
                && bytes.get(cursor.saturating_add(1).saturating_add(matched)) == Some(&b'#')
            {
                matched = matched.saturating_add(1);
            }
            if matched == hashes {
                return Some(cursor.saturating_add(1).saturating_add(hashes));
            }
        }
        cursor = cursor.saturating_add(1);
    }
    Some(bytes.len())
}

/// Returns the byte offset immediately after a double-quoted Rust string literal at `start`.
fn rust_quoted_string_end(bytes: &[u8], start: usize) -> usize {
    let mut cursor = start.saturating_add(1);
    while let Some(&byte) = bytes.get(cursor) {
        if byte == b'\\' {
            cursor = cursor.saturating_add(2);
            continue;
        }
        cursor = cursor.saturating_add(1);
        if byte == b'"' {
            break;
        }
    }
    cursor.min(bytes.len())
}

/// Returns the byte offset after a Rust character literal at `start`, leaving lifetimes untouched.
fn rust_char_literal_end(text: &str, bytes: &[u8], start: usize) -> Option<usize> {
    let next = start.saturating_add(1);
    if bytes.get(next) == Some(&b'\\') {
        // Escaped character literal such as `'\''`, `'\\'`, `'\x7f'`, or `'\u{...}'`.
        let mut cursor = next.saturating_add(2);
        while let Some(&byte) = bytes.get(cursor) {
            if byte == b'\'' {
                return Some(cursor.saturating_add(1));
            }
            if byte == b'\n' {
                return None;
            }
            cursor = cursor.saturating_add(1);
        }
        return None;
    }

    let ch = text.get(next..)?.chars().next()?;
    if ch == '\'' || ch == '\n' {
        return None;
    }
    let closing = next.saturating_add(ch.len_utf8());
    (bytes.get(closing) == Some(&b'\'')).then(|| closing.saturating_add(1))
}

//! Narrow source-pattern fallback for languages without parser ownership.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

use crate::model::{AssertionSite, CallerEvidence, ScanDiagnostic, TestCase};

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
    let powershell_lex = (language == "powershell").then(|| powershell_code_lines(lines));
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
            || powershell_lex.as_ref().is_some_and(|lex| {
                lex.here_string_lines
                    .get(index)
                    .is_some_and(|in_here_string| *in_here_string)
                    || lex
                        .code_lines
                        .get(index)
                        .is_some_and(|code| code.trim().is_empty())
            })
        {
            // Rustdoc examples, PowerShell here-string bodies, and comment-only lines are not test declarations.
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
    let powershell_shared = powershell_lex
        .as_ref()
        .filter(|_| !test_indexes.is_empty())
        .map(|lex| collect_powershell_shared_owners(lines, &lex.code_lines));
    for (index, source_line) in lines.iter().enumerate() {
        if rust_documentation
            .as_ref()
            .and_then(|documented| documented.get(index))
            .is_some_and(|documented| *documented)
            || powershell_lex
                .as_ref()
                .and_then(|lex| lex.here_string_lines.get(index))
                .is_some_and(|in_here_string| *in_here_string)
        {
            continue;
        }
        let line = index.saturating_add(1);
        let assertion_kind = if let Some(lex) = &powershell_lex {
            lex.code_lines
                .get(index)
                .and_then(|code| powershell_assertion_kind(code))
        } else {
            heuristic_assertion_kind(language, source_line)
        };
        let Some(kind) = assertion_kind else {
            continue;
        };
        let test = test_indexes
            .iter()
            .rev()
            .filter_map(|candidate| tests.get(*candidate))
            .find(|test| line >= test.line.get() && line <= test.end_line);
        if let Some(test) = test {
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
            continue;
        }
        if let Some((shared, lex)) = powershell_shared.as_ref().zip(powershell_lex.as_ref())
            && let Some(owner) = shared.owner_for_line(line)
        {
            let (calling_test_ids, caller_evidence) =
                shared.resolve_callers(owner, path, lines, &lex.code_lines, tests, &test_indexes);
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
                owner_line: owner.line,
                owner_end_line: owner.end_line,
                test_code: true,
                fixture_exclusion_reason: None,
                containing_test_id: None,
                helper_name: Some(owner.name.clone()),
                test_trait_callback: false,
                calling_test_ids,
                caller_evidence,
                unresolved_caller_candidates: Vec::new(),
            });
            continue;
        }
        diagnostics.push(ScanDiagnostic {
            kind: "unownedHeuristicAssertion".to_owned(),
            path: path.to_owned(),
            line: Some(line),
            detail:
                "The heuristic assertion marker is outside a recognized test body and was not inventoried"
                    .to_owned(),
        });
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
    /// Parenthesis nesting depths for active PowerShell `$( ... )` subexpressions inside `"..."` strings.
    powershell_subexpr_depths: Vec<usize>,
    block_comment: bool,
    escaped: bool,
}

impl CLikeLexState {
    /// Tracks parenthesis nesting inside a PowerShell `$( ... )` string subexpression.
    fn consume_powershell_subexpr_paren(&mut self, character: char) -> bool {
        let Some(depth) = self.powershell_subexpr_depths.last_mut() else {
            return false;
        };
        match character {
            '(' => {
                *depth = depth.saturating_add(1);
                true
            }
            ')' => {
                *depth = depth.saturating_sub(1);
                if *depth == 0 {
                    _ = self.powershell_subexpr_depths.pop();
                    self.quote = Some('"');
                }
                true
            }
            _ => false,
        }
    }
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
                '(' | ')' if lexical.consume_powershell_subexpr_paren(character) => {}
                '(' if !body_opened => paren_depth = paren_depth.saturating_add(1),
                ')' if !body_opened => paren_depth = paren_depth.saturating_sub(1),
                '@' | '$'
                    if lexical.powershell_subexpr_depths.is_empty()
                        && !body_opened
                        && paren_depth == 0
                        && characters.peek().is_some_and(|next| *next == '{') =>
                {
                    // Skip hashtable literals `@{ ... }` and braced variables `${ ... }` before the `It` scriptblock.
                    _ = characters.next();
                    non_body_brace_depth = non_body_brace_depth.saturating_add(1);
                }
                '{' if lexical.powershell_subexpr_depths.is_empty() => {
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
                '}' if lexical.powershell_subexpr_depths.is_empty() => {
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
        if state.escaped {
            // Check escape consumption before starting a new escape so `` resolves as one literal backtick.
            state.escaped = false;
        } else if delimiter == '"' && character == '`' {
            state.escaped = true;
        } else if delimiter == '"'
            && character == '$'
            && characters.peek().is_some_and(|next| *next == '(')
        {
            // PowerShell `$( ... )` subexpressions inside double-quoted strings nest their own quotes.
            _ = characters.next();
            state.powershell_subexpr_depths.push(1);
            state.quote = None;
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
            '(' | ')'
                if language == "powershell"
                    && state.consume_powershell_subexpr_paren(character) => {}
            '`' if matches!(language, "go" | "javascript" | "typescript") => {
                state.quote = Some(character);
            }
            '{' if state.powershell_subexpr_depths.is_empty() => opens = opens.saturating_add(1),
            '}' if state.powershell_subexpr_depths.is_empty() => closes = closes.saturating_add(1),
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

/// Holds per-line PowerShell lexical output with comments and string literals masked.
struct PowerShellLex {
    /// Source lines with comments, quoted strings, and here-string bodies replaced by spaces.
    code_lines: Vec<String>,
    /// True for lines strictly inside a PowerShell here-string body.
    here_string_lines: Vec<bool>,
}

/// Distinguishes named PowerShell helper functions from Pester lifecycle hooks.
#[derive(Clone, Copy, Eq, PartialEq)]
enum PowerShellSharedOwnerKind {
    /// A `function` or `filter` definition callable by tests or other helpers.
    Function,
    /// A Pester `BeforeAll`, `BeforeEach`, `AfterEach`, or `AfterAll` block.
    LifecycleHook,
}

/// Describes one shared PowerShell helper function or Pester lifecycle hook.
struct PowerShellSharedOwner {
    /// Distinguishes function helpers from scoped Pester lifecycle hooks.
    kind: PowerShellSharedOwnerKind,
    /// Function name or Pester lifecycle keyword recorded on shared assertions.
    name: String,
    /// One-based declaration start line.
    line: NonZeroUsize,
    /// Inclusive one-based closing line of the owner block.
    end_line: usize,
    /// One-based starting column of the owner declaration.
    column: NonZeroUsize,
    /// Trimmed source line of the owner declaration for caller evidence.
    expression: String,
}

/// Collects PowerShell containers, helper functions, and Pester lifecycle hooks in one file.
struct PowerShellSharedOwners {
    /// `Describe` and `Context` block spans used to scope lifecycle hooks to enclosed tests.
    containers: Vec<(usize, usize)>,
    /// Shared helper functions and Pester lifecycle hooks that may own assertions outside `It`.
    owners: Vec<PowerShellSharedOwner>,
}

impl PowerShellSharedOwners {
    /// Returns the innermost shared owner enclosing `line`, preferring helper functions over hooks.
    fn owner_for_line(&self, line: usize) -> Option<&PowerShellSharedOwner> {
        let function = self
            .owners
            .iter()
            .filter(|owner| {
                owner.kind == PowerShellSharedOwnerKind::Function
                    && line >= owner.line.get()
                    && line <= owner.end_line
            })
            .min_by_key(|owner| owner.end_line.saturating_sub(owner.line.get()));
        if function.is_some() {
            return function;
        }
        self.owners
            .iter()
            .filter(|owner| {
                owner.kind == PowerShellSharedOwnerKind::LifecycleHook
                    && line >= owner.line.get()
                    && line <= owner.end_line
            })
            .min_by_key(|owner| owner.end_line.saturating_sub(owner.line.get()))
    }

    /// Returns all shared owner spans for independent cross-check alignment.
    fn ranges(&self) -> Vec<(usize, usize)> {
        self.owners
            .iter()
            .map(|owner| (owner.line.get(), owner.end_line))
            .collect()
    }

    /// Resolves calling `It` tests and caller evidence for a shared PowerShell owner.
    fn resolve_callers(
        &self,
        owner: &PowerShellSharedOwner,
        path: &str,
        lines: &[&str],
        code_lines: &[String],
        tests: &[TestCase],
        test_indexes: &[usize],
    ) -> (Vec<String>, Vec<CallerEvidence>) {
        match owner.kind {
            PowerShellSharedOwnerKind::LifecycleHook => {
                self.resolve_lifecycle_hook_callers(owner, path, tests, test_indexes)
            }
            PowerShellSharedOwnerKind::Function => {
                self.resolve_function_callers(owner, path, lines, code_lines, tests, test_indexes)
            }
        }
    }

    /// Links a Pester lifecycle hook to every `It` test within its enclosing `Describe`/`Context` scope.
    fn resolve_lifecycle_hook_callers(
        &self,
        hook: &PowerShellSharedOwner,
        path: &str,
        tests: &[TestCase],
        test_indexes: &[usize],
    ) -> (Vec<String>, Vec<CallerEvidence>) {
        let scope = self
            .containers
            .iter()
            .copied()
            .filter(|&(start, end)| hook.line.get() >= start && hook.end_line <= end)
            .min_by_key(|&(start, end)| end.saturating_sub(start));
        let mut calling_test_ids = Vec::new();
        let mut caller_evidence = Vec::new();
        for &test_index in test_indexes {
            let Some(test) = tests.get(test_index) else {
                continue;
            };
            let in_scope =
                scope.is_none_or(|(start, end)| test.line.get() >= start && test.end_line <= end);
            if !in_scope {
                continue;
            }
            calling_test_ids.push(test.id.clone());
            caller_evidence.push(CallerEvidence {
                kind: "heuristicLifecycleHook".to_owned(),
                test_id: test.id.clone(),
                path: path.to_owned(),
                line: hook.line,
                end_line: hook.end_line,
                column: hook.column,
                expression: hook.expression.clone(),
            });
        }
        (calling_test_ids, caller_evidence)
    }

    /// Links a PowerShell helper function to `It` tests that call it directly or via helpers/hooks.
    fn resolve_function_callers(
        &self,
        target: &PowerShellSharedOwner,
        path: &str,
        lines: &[&str],
        code_lines: &[String],
        tests: &[TestCase],
        test_indexes: &[usize],
    ) -> (Vec<String>, Vec<CallerEvidence>) {
        let mut reachable_functions = BTreeSet::new();
        let mut queue = vec![target.name.to_ascii_lowercase()];
        while let Some(callee_lower) = queue.pop() {
            if !reachable_functions.insert(callee_lower.clone()) {
                continue;
            }
            for candidate in &self.owners {
                if candidate.kind != PowerShellSharedOwnerKind::Function {
                    continue;
                }
                let candidate_lower = candidate.name.to_ascii_lowercase();
                if reachable_functions.contains(&candidate_lower) {
                    continue;
                }
                if body_calls_powershell_command(
                    code_lines,
                    candidate.line.get(),
                    candidate.end_line,
                    &callee_lower,
                )
                .is_some()
                {
                    queue.push(candidate_lower);
                }
            }
        }

        let mut callers: BTreeMap<String, CallerEvidence> = BTreeMap::new();
        for &test_index in test_indexes {
            let Some(test) = tests.get(test_index) else {
                continue;
            };
            for callee_lower in &reachable_functions {
                if let Some((call_line, call_column)) = body_calls_powershell_command(
                    code_lines,
                    test.line.get(),
                    test.end_line,
                    callee_lower,
                ) {
                    let expression = lines
                        .get(call_line.saturating_sub(1))
                        .map_or_else(String::new, |text| text.trim().to_owned());
                    callers
                        .entry(test.id.clone())
                        .or_insert_with(|| CallerEvidence {
                            kind: "heuristicDirectCall".to_owned(),
                            test_id: test.id.clone(),
                            path: path.to_owned(),
                            line: NonZeroUsize::new(call_line).unwrap_or(NonZeroUsize::MIN),
                            end_line: call_line,
                            column: NonZeroUsize::new(call_column).unwrap_or(NonZeroUsize::MIN),
                            expression,
                        });
                    break;
                }
            }
        }

        for hook in &self.owners {
            if hook.kind != PowerShellSharedOwnerKind::LifecycleHook {
                continue;
            }
            // Exclude calls inside nested function definitions within the hook body.
            let called_from_hook = reachable_functions
                .iter()
                .any(|callee_lower| self.hook_body_calls_command(hook, code_lines, callee_lower));
            if !called_from_hook {
                continue;
            }
            let (hook_test_ids, hook_evidence) =
                self.resolve_lifecycle_hook_callers(hook, path, tests, test_indexes);
            for (test_id, evidence) in hook_test_ids.into_iter().zip(hook_evidence) {
                callers.entry(test_id).or_insert(evidence);
            }
        }

        let calling_test_ids = callers.keys().cloned().collect();
        let caller_evidence = callers.into_values().collect();
        (calling_test_ids, caller_evidence)
    }

    /// Checks whether a lifecycle hook directly calls `callee_lower` outside nested helper definitions.
    fn hook_body_calls_command(
        &self,
        hook: &PowerShellSharedOwner,
        code_lines: &[String],
        callee_lower: &str,
    ) -> bool {
        for line_number in hook.line.get()..=hook.end_line {
            let inside_nested_function = self.owners.iter().any(|owner| {
                owner.kind == PowerShellSharedOwnerKind::Function
                    && line_number >= owner.line.get()
                    && line_number <= owner.end_line
            });
            if inside_nested_function {
                continue;
            }
            if let Some(code_line) = code_lines.get(line_number.saturating_sub(1))
                && powershell_command_token_column(code_line, callee_lower).is_some()
            {
                return true;
            }
        }
        false
    }
}

/// Strips PowerShell comments, quoted strings, and here-strings while preserving line alignment.
fn powershell_code_lines(lines: &[&str]) -> PowerShellLex {
    let mut state = CLikeLexState::default();
    let mut code_lines = Vec::with_capacity(lines.len());
    let mut here_string_lines = Vec::with_capacity(lines.len());
    for line in lines {
        let mut stripped = String::with_capacity(line.len());
        let active_slice = if let Some(delimiter) = state.here_string {
            let Some(rest) = strip_powershell_here_string_end(line, delimiter) else {
                here_string_lines.push(true);
                code_lines.push(String::new());
                continue;
            };
            state.here_string = None;
            // Preserve column alignment for code following a column-0 here-string terminator.
            stripped.push_str("  ");
            rest
        } else {
            line
        };
        here_string_lines.push(false);
        let mut characters = active_slice.chars().peekable();
        while let Some(character) = characters.next() {
            if state.block_comment {
                stripped.push(' ');
                if character == '#' && characters.peek().is_some_and(|next| *next == '>') {
                    _ = characters.next();
                    stripped.push(' ');
                    state.block_comment = false;
                }
                continue;
            }
            if let Some(delimiter) = state.quote {
                stripped.push(' ');
                consume_quoted_char(
                    character,
                    &mut characters,
                    "powershell",
                    delimiter,
                    &mut state,
                );
                continue;
            }
            match character {
                '<' if characters.peek().is_some_and(|next| *next == '#') => {
                    _ = characters.next();
                    stripped.push_str("  ");
                    state.block_comment = true;
                }
                '#' => break,
                '`' => {
                    stripped.push(' ');
                    if characters.next().is_some() {
                        stripped.push(' ');
                    }
                }
                '@' if characters
                    .peek()
                    .is_some_and(|next| matches!(*next, '\'' | '"')) =>
                {
                    let delimiter = characters.next().unwrap_or('\'');
                    stripped.push_str("  ");
                    // A PowerShell here-string opens only when `@'` or `@"` ends the line.
                    if characters.clone().all(char::is_whitespace) {
                        state.here_string = Some(delimiter);
                        break;
                    }
                    state.quote = Some(delimiter);
                }
                '\'' | '"' => {
                    stripped.push(' ');
                    state.quote = Some(character);
                }
                '(' | ')' if state.consume_powershell_subexpr_paren(character) => {
                    stripped.push(' ');
                }
                _ => stripped.push(if state.powershell_subexpr_depths.is_empty() {
                    character
                } else {
                    ' '
                }),
            }
        }
        code_lines.push(stripped);
    }
    PowerShellLex {
        code_lines,
        here_string_lines,
    }
}

/// Collects PowerShell `Describe`/`Context` scopes, helper functions, and Pester lifecycle hooks.
fn collect_powershell_shared_owners(
    lines: &[&str],
    code_lines: &[String],
) -> PowerShellSharedOwners {
    let mut containers = Vec::new();
    let mut owners = Vec::new();
    for (index, code_line) in code_lines.iter().enumerate() {
        let trimmed = code_line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let source_line = lines.get(index).copied().unwrap_or_default();
        let line = NonZeroUsize::MIN.saturating_add(index);
        let column = NonZeroUsize::MIN.saturating_add(
            source_line
                .len()
                .saturating_sub(source_line.trim_start().len()),
        );
        if let Some(name) = powershell_function_name(trimmed) {
            owners.push(PowerShellSharedOwner {
                kind: PowerShellSharedOwnerKind::Function,
                name,
                line,
                end_line: powershell_test_end(lines, index),
                column,
                expression: source_line.trim().to_owned(),
            });
            continue;
        }
        if let Some(keyword) = powershell_block_keyword(
            trimmed,
            &["BeforeAll", "BeforeEach", "AfterEach", "AfterAll"],
        ) {
            owners.push(PowerShellSharedOwner {
                kind: PowerShellSharedOwnerKind::LifecycleHook,
                name: keyword.to_owned(),
                line,
                end_line: powershell_test_end(lines, index),
                column,
                expression: source_line.trim().to_owned(),
            });
            continue;
        }
        if powershell_block_keyword(trimmed, &["Describe", "Context"]).is_some() {
            containers.push((line.get(), powershell_test_end(lines, index)));
        }
    }
    PowerShellSharedOwners { containers, owners }
}

/// Extracts a PowerShell `function` or `filter` name from a stripped code line.
fn powershell_function_name(trimmed_code: &str) -> Option<String> {
    let rest = strip_ascii_keyword_prefix(trimmed_code, "function")
        .or_else(|| strip_ascii_keyword_prefix(trimmed_code, "filter"))?;
    let candidate = rest.trim_start();
    // Strip optional PowerShell scope prefix such as `script:` or `global:`.
    let unqualified = candidate
        .split_once(':')
        .and_then(|(scope, after)| {
            matches!(
                scope.to_ascii_lowercase().as_str(),
                "script" | "global" | "local" | "private"
            )
            .then_some(after)
        })
        .unwrap_or(candidate);
    let end = unqualified
        .find(|character: char| !is_powershell_command_char(character))
        .unwrap_or(unqualified.len());
    let name = unqualified.get(..end)?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Recognizes a leading PowerShell block command keyword such as `BeforeEach` or `Describe`.
fn powershell_block_keyword<'a>(trimmed_code: &str, keywords: &[&'a str]) -> Option<&'a str> {
    keywords.iter().copied().find(|keyword| {
        let Some(rest) = trimmed_code
            .get(..keyword.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(keyword))
            .and_then(|_| trimmed_code.get(keyword.len()..))
        else {
            return false;
        };
        rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('{')
    })
}

/// Strips a leading ASCII keyword followed by whitespace.
fn strip_ascii_keyword_prefix<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let prefix = text.get(..keyword.len())?;
    if !prefix.eq_ignore_ascii_case(keyword) {
        return None;
    }
    let rest = text.get(keyword.len()..)?;
    rest.starts_with(char::is_whitespace).then_some(rest)
}

/// Reports whether a character can belong to a PowerShell command or function identifier.
fn is_powershell_command_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
}

/// Reports whether a character immediately preceding a command token prevents a standalone call.
fn is_powershell_prefix_char(character: char) -> bool {
    is_powershell_command_char(character) || matches!(character, '$' | ':' | '.')
}

/// Finds the first one-based column of a standalone PowerShell command invocation in stripped code.
fn powershell_command_token_column(code_line: &str, command_lower: &str) -> Option<usize> {
    let lower = code_line.to_ascii_lowercase();
    let mut offset = 0_usize;
    while let Some(relative) = lower.get(offset..)?.find(command_lower) {
        let start = offset.saturating_add(relative);
        let end = start.saturating_add(command_lower.len());
        let before = code_line
            .get(..start)
            .and_then(|prefix| prefix.chars().next_back());
        let after = code_line
            .get(end..)
            .and_then(|suffix| suffix.chars().next());
        let valid_before = before.is_none_or(|character| !is_powershell_prefix_char(character));
        let valid_after = after.is_none_or(|character| !is_powershell_command_char(character));
        if valid_before && valid_after {
            // Do not treat `function Foo` itself as a call to `Foo`.
            let prefix_trimmed = code_line.get(..start).map_or("", str::trim_end);
            let is_declaration =
                prefix_trimmed
                    .split_whitespace()
                    .next_back()
                    .is_some_and(|word| {
                        word.eq_ignore_ascii_case("function") || word.eq_ignore_ascii_case("filter")
                    });
            if !is_declaration {
                return Some(start.saturating_add(1));
            }
        }
        offset = start.saturating_add(1);
    }
    None
}

/// Finds the first call to `command_lower` inside a 1-based inclusive line range.
fn body_calls_powershell_command(
    code_lines: &[String],
    start_line: usize,
    end_line: usize,
    command_lower: &str,
) -> Option<(usize, usize)> {
    for line_number in start_line..=end_line {
        let code_line = code_lines.get(line_number.saturating_sub(1))?;
        if let Some(column) = powershell_command_token_column(code_line, command_lower) {
            return Some((line_number, column));
        }
    }
    None
}

/// Recognizes Pester `Should` and `ShouldThrow` assertions in comment- and string-stripped PowerShell code.
fn powershell_assertion_kind(code_line: &str) -> Option<&'static str> {
    for (token, require_following_whitespace) in [("Should", true), ("ShouldThrow", false)] {
        let mut offset = 0_usize;
        while let Some(relative) = code_line.get(offset..).and_then(|slice| slice.find(token)) {
            let start = offset.saturating_add(relative);
            let end = start.saturating_add(token.len());
            let before = code_line
                .get(..start)
                .and_then(|prefix| prefix.chars().next_back());
            let after = code_line
                .get(end..)
                .and_then(|suffix| suffix.chars().next());
            let valid_before = before.is_none_or(|character| !is_powershell_prefix_char(character));
            let valid_after = if require_following_whitespace {
                after.is_some_and(char::is_whitespace)
            } else {
                after.is_none_or(|character| !is_powershell_command_char(character))
            };
            if valid_before && valid_after {
                return Some("assertion");
            }
            offset = start.saturating_add(1);
        }
    }
    None
}

/// Maps text-recognized test declarations to their conservative source ranges.
fn heuristic_test_ranges(language: &str, lines: &[&str]) -> Vec<(usize, usize)> {
    let rust_documentation = (language == "rust").then(|| rust_documentation_lines(lines));
    let powershell_lex = (language == "powershell").then(|| powershell_code_lines(lines));
    let mut follows_test_attribute = false;
    let mut attribute_line = None;
    let mut python_decorator = PythonDecoratorState::default();
    let mut ranges = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if rust_documentation
            .as_ref()
            .and_then(|documented| documented.get(index))
            .is_some_and(|documented| *documented)
            || powershell_lex.as_ref().is_some_and(|lex| {
                lex.here_string_lines
                    .get(index)
                    .is_some_and(|in_here_string| *in_here_string)
                    || lex
                        .code_lines
                        .get(index)
                        .is_some_and(|code| code.trim().is_empty())
            })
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
        "powershell" => {
            let lex = powershell_code_lines(&[line]);
            let code = lex.code_lines.first()?;
            powershell_assertion_kind(code)
        }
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
    let powershell_lex = (language == "powershell").then(|| powershell_code_lines(&source_lines));
    let mut owned_ranges =
        (language != "rust").then(|| heuristic_test_ranges(language, &source_lines));
    if let (Some(ranges), Some(lex)) = (owned_ranges.as_mut(), powershell_lex.as_ref())
        && !ranges.is_empty()
    {
        // Include PowerShell shared helper functions and Pester lifecycle hooks in owned ranges.
        ranges.extend(collect_powershell_shared_owners(&source_lines, &lex.code_lines).ranges());
    }
    let markers = source_lines
        .iter()
        .enumerate()
        .filter(|(index, line)| {
            if rust_documentation
                .as_ref()
                .and_then(|documented| documented.get(*index))
                .is_some_and(|documented| *documented)
                || powershell_lex
                    .as_ref()
                    .and_then(|lex| lex.here_string_lines.get(*index))
                    .is_some_and(|in_here_string| *in_here_string)
            {
                return false;
            }
            if let Some(ranges) = &owned_ranges {
                let is_assertion = if let Some(lex) = &powershell_lex {
                    lex.code_lines
                        .get(*index)
                        .and_then(|code| powershell_assertion_kind(code))
                        .is_some()
                } else {
                    heuristic_assertion_kind(language, line).is_some()
                };
                return owned_heuristic_line(ranges, *index) && is_assertion;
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

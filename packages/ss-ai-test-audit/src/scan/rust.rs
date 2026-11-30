//! Parser-backed Rust assertion discovery and local caller attribution.

use std::collections::{BTreeMap, BTreeSet};
use std::iter::once;
use std::mem::{replace, take};
use std::num::NonZeroUsize;
use std::ops::ControlFlow::{self, Break, Continue};
use std::slice::from_ref;

use proc_macro2::{Ident, LineColumn, Span};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Arm, Attribute, Block, Expr, ExprCall, ExprClosure, ExprConst, ExprMethodCall, ExprPath,
    ExprStruct, Field, FnArg, ImplItem, ImplItemConst, ImplItemFn, Item, ItemConst, ItemFn,
    ItemImpl, ItemMod, ItemStatic, Local, Macro, Member, Meta, Pat, PatIdent, Signature, Stmt,
    StmtMacro, TraitItem, TraitItemConst, Type, UseTree, Variant, WherePredicate, parse_file,
    parse2, punctuated::Punctuated, token::Comma,
};

use crate::model::{AssertionSite, CallerEvidence, ScanDiagnostic, TestCase};

use super::heuristic::{collect_cross_check, scan_heuristically};
use super::inventory::{SourceCrossCheck, next_assertion_id, next_test_id};

/// Bundles one parsed file so scanner state stays separate from source identity.
#[derive(Clone, Copy)]
pub(super) struct ScanInput<'a> {
    pub(super) path: &'a str,
    pub(super) language: &'a str,
    pub(super) file_sha256: &'a str,
    pub(super) text: &'a str,
    pub(super) lines: &'a [&'a str],
}

/// Selects parser-backed Rust scanning or explicit heuristic profiles.
pub(super) fn scan_file(
    tests: &mut Vec<TestCase>,
    assertions: &mut Vec<AssertionSite>,
    diagnostics: &mut Vec<ScanDiagnostic>,
    cross_checks: &mut Vec<SourceCrossCheck>,
    ScanInput {
        path,
        language,
        file_sha256,
        text,
        lines,
    }: ScanInput<'_>,
) {
    if language == "rust" {
        match parse_file(text) {
            Ok(file) => {
                let fixture_struct_fields = fixture_struct_fields(&file.items);
                let mut collector = RustCollector {
                    tests,
                    assertions,
                    diagnostics,
                    path,
                    language,
                    file_sha256,
                    lines,
                    functions: FunctionContext::default(),
                    modules: vec![&file.items],
                    blocks: Vec::new(),
                    cfg: Vec::new(),
                    in_const: false,
                    test_context: is_test_path(path),
                    test_drop_impl: false,
                    test_trait_impl: false,
                    calls: BTreeMap::new(),
                    candidate_calls: BTreeMap::new(),
                    helper_assertions: Vec::new(),
                    visiting_direct_call_target: false,
                    fixture_struct_fields,
                    current_fixture_fields: BTreeMap::new(),
                };
                collector.visit_file(&file);
                collector.link_helper_assertions();
            }
            Err(error) => {
                diagnostics.push(ScanDiagnostic {
                    kind: "rustParseFallback".to_owned(),
                    path: path.to_owned(),
                    line: Some(error.span().start().line),
                    detail: error.to_string(),
                });
                scan_heuristically(
                    tests,
                    assertions,
                    diagnostics,
                    path,
                    language,
                    file_sha256,
                    lines,
                );
            }
        }
        cross_checks.push(collect_cross_check(path, language, text));
    } else if matches!(
        language,
        "csharp" | "javascript" | "typescript" | "python" | "go" | "java" | "kotlin" | "powershell"
    ) {
        scan_heuristically(
            tests,
            assertions,
            diagnostics,
            path,
            language,
            file_sha256,
            lines,
        );
        cross_checks.push(collect_cross_check(path, language, text));
    } else if matches!(language, "text" | "fsharp" | "shell" | "c" | "cpp") {
        diagnostics.push(ScanDiagnostic {
            kind: "unsupportedTestLanguage".to_owned(),
            path: path.to_owned(),
            line: None,
            detail: format!(
                "The audit indexes {language} text but does not inventory its tests or assertions"
            ),
        });
    }
}

/// Visits Rust syntax and keeps resolution local to one parsed file.
struct RustCollector<'a, 'ast> {
    tests: &'a mut Vec<TestCase>,
    assertions: &'a mut Vec<AssertionSite>,
    diagnostics: &'a mut Vec<ScanDiagnostic>,
    path: &'a str,
    language: &'a str,
    file_sha256: &'a str,
    lines: &'a [&'a str],
    functions: FunctionContext,
    modules: Vec<&'ast [Item]>,
    blocks: Vec<BlockScope<'ast>>,
    cfg: Vec<String>,
    in_const: bool,
    test_context: bool,
    test_drop_impl: bool,
    test_trait_impl: bool,
    calls: BTreeMap<FunctionId, BTreeMap<String, NativeCall>>,
    candidate_calls: BTreeMap<FunctionId, BTreeMap<String, CallerEvidence>>,
    helper_assertions: Vec<(usize, FunctionId)>,
    visiting_direct_call_target: bool,
    fixture_struct_fields: BTreeMap<String, BTreeMap<String, FixtureKind>>,
    current_fixture_fields: BTreeMap<String, FixtureKind>,
}

impl<'ast> RustCollector<'_, 'ast> {
    /// Adds a test and visits its body with direct-predicate ownership established.
    fn visit_function(
        &mut self,
        attributes: &'ast [Attribute],
        signature: &'ast Signature,
        block: &'ast Block,
        helper: Option<FunctionId>,
        test_destructor: bool,
    ) {
        for attribute in attributes {
            self.visit_attribute(attribute);
        }
        let test = test_attributes(attributes);
        let callback_test_id = self
            .test_trait_impl
            .then(|| self.functions.role.test_id().cloned())
            .flatten();
        let function_is_test = self.test_context
            || test.is_some()
            || attributes.iter().any(attribute_enables_test_code);
        let panic_attribute = attributes
            .iter()
            .find(|attribute| attribute.path().is_ident("should_panic"));
        let name = signature.ident.to_string();
        let role = if let Some(kind) = test {
            let id = next_test_id(self.tests);
            let line = attributes
                .iter()
                .filter(|attribute| {
                    attribute.path().is_ident("should_panic")
                        || test_attributes(from_ref(attribute)).is_some()
                })
                .map(|attribute| attribute.span().start().line)
                .min()
                .unwrap_or_else(|| signature.ident.span().start().line);
            self.tests.push(TestCase {
                id: id.clone(),
                name: name.clone(),
                kind: kind.to_owned(),
                language: self.language.to_owned(),
                path: self.path.to_owned(),
                line: parser_line(line),
                end_line: block.span().end().line,
                direct_assertion_ids: Vec::new(),
                shared_assertion_ids: Vec::new(),
            });
            FunctionRole::RegisteredTest(id)
        } else if function_is_test {
            FunctionRole::TestContext
        } else {
            FunctionRole::Ordinary
        };
        let previous = replace(
            &mut self.functions,
            FunctionContext {
                role,
                name: Some(name),
                helper,
                expects_panic: panic_attribute.is_some(),
                test_destructor: test_destructor && function_is_test,
                callback_test_id,
                owner_span: Some(OwnerSpan {
                    start: parser_line(
                        attributes
                            .iter()
                            .map(|attribute| attribute.span().start().line)
                            .chain(once(signature.ident.span().start().line))
                            .min()
                            .unwrap_or_else(|| signature.ident.span().start().line),
                    ),
                    end: parser_line(block.span().end().line),
                }),
                first_binding_scope: self.blocks.len(),
            },
        );
        let previous_const = replace(&mut self.in_const, false);
        if self.functions.role.test_id().is_some()
            && let Some(attribute) = panic_attribute
        {
            self.push_span("panicExpectation", attribute.span());
        }

        let mut parameters = BlockScope::default();
        for input in &signature.inputs {
            if let FnArg::Typed(argument) = input {
                record_bindings(&mut parameters.bindings, &argument.pat);
                if let Some((name, kind)) = self.typed_fixture(&argument.pat, &argument.ty) {
                    parameters.bindings.insert(name, Some(kind));
                }
            }
        }
        self.blocks.push(parameters);
        self.visit_signature(signature);
        self.visit_block(block);
        self.blocks.pop();
        self.functions = previous;
        self.in_const = previous_const;
    }

    /// Records a parser-confirmed source predicate with deterministic ownership.
    fn push_span(&mut self, kind: &str, span: Span) {
        self.push_range(kind, span.start(), span.end());
    }

    /// Uses explicit endpoints when a node's span also includes outer attributes.
    fn push_range(&mut self, kind: &str, start: LineColumn, end: LineColumn) {
        let line = start.line;
        let end_line = end.line;
        let mut containing_test_id = self
            .functions
            .role
            .test_id()
            .cloned()
            .or_else(|| self.functions.callback_test_id.clone());
        let id = next_assertion_id(self.assertions);
        if !self.cfg.is_empty() {
            self.diagnostics.push(ScanDiagnostic {
                kind: "conditionalAssertion".to_owned(),
                path: self.path.to_owned(),
                line: Some(line),
                detail: format!("Assertion '{id}' is conditional on {}", self.cfg.join(" ")),
            });
        }
        if containing_test_id.is_none() && kind == "compileTimeAssertion" {
            let id = next_test_id(self.tests);
            self.tests.push(TestCase {
                id: id.clone(),
                name: format!("compile-time check at {line}"),
                kind: "compileTime".to_owned(),
                language: self.language.to_owned(),
                path: self.path.to_owned(),
                line: parser_line(line),
                end_line,
                direct_assertion_ids: Vec::new(),
                shared_assertion_ids: Vec::new(),
            });
            containing_test_id = Some(id);
        }
        if containing_test_id.is_none()
            && let Some(helper) = self.functions.helper
        {
            self.helper_assertions.push((self.assertions.len(), helper));
        }
        let owner_span = self.functions.owner_span.unwrap_or_else(|| OwnerSpan {
            start: parser_line(line),
            end: parser_line(end_line),
        });
        self.assertions.push(AssertionSite {
            id,
            kind: kind.to_owned(),
            language: self.language.to_owned(),
            path: self.path.to_owned(),
            line: parser_line(line),
            end_line,
            column: NonZeroUsize::MIN.saturating_add(
                source_line(self.lines, line).map_or(0, |text| byte_column(text, start)),
            ),
            expression: source_slice(self.lines, start, end),
            file_sha256: self.file_sha256.to_owned(),
            owner_line: owner_span.start,
            owner_end_line: owner_span.end.get(),
            test_code: self.functions.role.is_test(),
            fixture_exclusion_reason: None,
            containing_test_id,
            helper_name: if self.functions.role.test_id().is_none() {
                self.functions.name.clone()
            } else {
                None
            },
            test_trait_callback: self.test_trait_impl,
            calling_test_ids: Vec::new(),
            caller_evidence: Vec::new(),
            unresolved_caller_candidates: Vec::new(),
        });
    }

    /// Applies calls after visiting the whole file, regardless of declaration order.
    fn link_helper_assertions(&mut self) {
        for &(index, helper) in &self.helper_assertions {
            let Some(assertion) = self.assertions.get_mut(index) else {
                continue;
            };
            if let Some(callers) = self.calls.get(&helper) {
                assertion.calling_test_ids.extend(
                    callers
                        .iter()
                        .filter(|(_, call)| call.normal || assertion.kind != "unexpectedBranch")
                        .map(|(test_id, _)| test_id.clone()),
                );
                assertion.caller_evidence.extend(
                    callers
                        .iter()
                        .filter(|(_, call)| call.normal || assertion.kind != "unexpectedBranch")
                        .map(|(_, call)| call.evidence.clone()),
                );
                assertion.caller_evidence.sort_by(|left, right| {
                    (left.test_id.as_str(), &left.path, left.line, left.column).cmp(&(
                        right.test_id.as_str(),
                        &right.path,
                        right.line,
                        right.column,
                    ))
                });
                assertion.caller_evidence.dedup_by(|left, right| {
                    left.test_id == right.test_id
                        && left.path == right.path
                        && left.line == right.line
                        && left.column == right.column
                });
            }
            assertion.unresolved_caller_candidates.extend(
                self.candidate_calls
                    .get(&helper)
                    .into_iter()
                    .flat_map(|candidates| candidates.values().cloned()),
            );
            assertion
                .unresolved_caller_candidates
                .sort_by(|left, right| {
                    (
                        left.test_id.as_str(),
                        left.path.as_str(),
                        left.line,
                        left.column,
                    )
                        .cmp(&(
                            right.test_id.as_str(),
                            right.path.as_str(),
                            right.line,
                            right.column,
                        ))
                });
            assertion
                .unresolved_caller_candidates
                .dedup_by(|left, right| {
                    left.test_id == right.test_id
                        && left.path == right.path
                        && left.line == right.line
                        && left.column == right.column
                });
        }
    }

    /// Bounds attributes to their AST owner rather than its following source line.
    fn with_attributes(&mut self, visit: impl FnOnce(&mut Self)) {
        let depth = self.cfg.len();
        visit(self);
        self.cfg.truncate(depth);
    }

    /// Distinguishes evaluated constant blocks from ordinary runtime assertions.
    fn in_constant(&mut self, visit: impl FnOnce(&mut Self)) {
        let previous = replace(&mut self.in_const, true);
        visit(self);
        self.in_const = previous;
    }

    /// Visits call arguments while suppressing deliberately triggered expected panics.
    fn visit_call_children(&mut self, i: &'ast ExprCall) {
        let previous = self.functions.expects_panic;
        if self.functions.role.is_test() && is_panic_expectation_call(&i.func) {
            self.push_range("panicExpectation", i.func.span().start(), i.span().end());
            self.functions.expects_panic = true;
        }
        let previous_target = replace(&mut self.visiting_direct_call_target, true);
        self.visit_expr(&i.func);
        self.visiting_direct_call_target = previous_target;
        for argument in &i.args {
            self.visit_expr(argument);
        }
        self.functions.expects_panic = previous;
    }

    /// Resolves only paths whose declaration is visible in the parsed file.
    fn resolve_function(&self, expression: &Expr) -> Option<&'ast ItemFn> {
        let Expr::Path(path) = unparenthesized(expression) else {
            return None;
        };
        self.resolve_function_path(path)
    }

    /// Resolves one already-unwrapped function path.
    fn resolve_function_path(&self, path: &ExprPath) -> Option<&'ast ItemFn> {
        if path.qself.is_some() || path.path.leading_colon.is_some() {
            return None;
        }
        let names = path
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        let (first, remaining) = names.split_first()?;
        let current = self.modules.last()?;
        let target = match first.as_str() {
            "crate" if is_crate_root(self.path) => walk_items(self.modules.first()?, remaining),
            "crate" | "Self" => None,
            "self" => walk_items(current, remaining),
            "super" => {
                let parents = remaining.iter().take_while(|name| *name == "super").count();
                let depth = self.modules.len().checked_sub(parents.saturating_add(2))?;
                walk_items(self.modules.get(depth)?, remaining.get(parents..)?)
            }
            _ => self.resolve_relative(current, first, remaining),
        };
        match target {
            Some(Item::Fn(function)) => Some(function),
            _ => None,
        }
    }

    /// Checks lexical items before the module and never guesses import aliases.
    fn resolve_relative(
        &self,
        module: &'ast [Item],
        first: &str,
        remaining: &[String],
    ) -> Option<&'ast Item> {
        for (index, block) in self.blocks.iter().enumerate().rev() {
            if index >= self.functions.first_binding_scope && block.bindings.contains_key(first) {
                return None;
            }
            if let Some(item) = unique_named_item(block.items.iter().copied(), first).ok()? {
                return walk_child(item, remaining);
            }
            if block
                .items
                .iter()
                .any(|item| import_could_supply(item, first))
            {
                return None;
            }
        }
        if let Some(item) = unique_named_item(module.iter(), first).ok()? {
            return walk_child(item, remaining);
        }
        // `use super::*` is a common test-module layout. Accept it only
        // when no other import could supply the same name.
        let mut imports = module
            .iter()
            .filter(|item| import_could_supply(item, first));
        if let Some(Item::Use(import)) = imports.next()
            && imports.next().is_none()
            && import.leading_colon.is_none()
            && matches!(&import.tree, UseTree::Path(path)
                if path.ident == "super" && matches!(*path.tree, UseTree::Glob(_)))
        {
            let parent = self.modules.get(self.modules.len().checked_sub(2)?)?;
            return walk_child(unique_named_item(parent.iter(), first).ok()??, remaining);
        }
        None
    }

    /// Records a fixture type only for an explicitly typed or constructed local.
    fn local_fixture(&self, local: &Local) -> Option<(String, FixtureKind)> {
        let (pattern, kind) = match &local.pat {
            Pat::Type(typed) => {
                let kind = match typed.ty.as_ref() {
                    Type::Path(path) if path.qself.is_none() => {
                        let names = path
                            .path
                            .segments
                            .iter()
                            .map(|segment| &segment.ident)
                            .collect::<Vec<_>>();
                        self.fixture_type(&names, path.path.leading_colon.is_some())
                    }
                    _ => None,
                }
                .or_else(|| self.fixture_constructor(&local.init.as_ref()?.expr))?;
                (typed.pat.as_ref(), kind)
            }
            pattern => (
                pattern,
                self.fixture_constructor(&local.init.as_ref()?.expr)?,
            ),
        };
        let Pat::Ident(ident) = pattern else {
            return None;
        };
        (ident.by_ref.is_none() && ident.subpat.is_none()).then(|| (ident.ident.to_string(), kind))
    }

    /// Recognizes standard constructors without trusting a receiver's variable name.
    fn fixture_constructor(&self, expression: &Expr) -> Option<FixtureKind> {
        if let Some(kind) = self.fixture_holder_constructor(expression) {
            return Some(kind);
        }
        match unparenthesized(expression) {
            Expr::Reference(reference) => self.fixture_constructor(&reference.expr),
            Expr::Call(call) => {
                let Expr::Path(function) = call.func.as_ref() else {
                    return None;
                };
                if function.qself.is_some() {
                    return None;
                }
                let names = function
                    .path
                    .segments
                    .iter()
                    .map(|segment| &segment.ident)
                    .collect::<Vec<_>>();
                let (&constructor, qualifiers) = names.split_last()?;
                if constructor == "new" {
                    return self.fixture_type(qualifiers, function.path.leading_colon.is_some());
                }
                (constructor == "spawn"
                    && matches!(qualifiers, [root, namespace] if *root == "std" && *namespace == "thread"))
                .then_some(FixtureKind::JoinHandle)
            }
            Expr::MethodCall(call) => {
                let method = call.method.to_string();
                let holder_access = call.args.is_empty()
                    && matches!(
                        method.as_str(),
                        "borrow" | "borrow_mut" | "lock" | "try_lock"
                    )
                    && self.fixture_kind(&call.receiver) == Some(FixtureKind::OptionHolder);
                let extracted_holder = call.args.len() == 1
                    && method == "expect"
                    && self.is_fixture_access(&call.receiver);
                (holder_access || extracted_holder).then_some(FixtureKind::OptionHolder)
            }
            _ => None,
        }
    }

    /// Recognizes test-owned option holders and their ordinary Rc/Arc clones.
    fn fixture_holder_constructor(&self, expression: &Expr) -> Option<FixtureKind> {
        let Expr::Call(call) = unparenthesized(expression) else {
            return None;
        };
        let Expr::Path(function) = call.func.as_ref() else {
            return None;
        };
        let names = function
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        if names.last().is_some_and(|name| name == "clone")
            && call.args.len() == 1
            && names.len() == 2
            && names
                .first()
                .is_some_and(|owner| matches!(owner.as_str(), "Rc" | "Arc"))
        {
            return matches!(
                call.args.first(),
                Some(Expr::Reference(reference))
                    if self.fixture_kind(&reference.expr) == Some(FixtureKind::OptionHolder)
            )
            .then_some(FixtureKind::OptionHolder);
        }
        let argument = call.args.first()?;
        if names.last().is_some_and(|name| name == "new")
            && call.args.len() == 1
            && names.len() == 2
            && names
                .first()
                .is_some_and(|owner| matches!(owner.as_str(), "Rc" | "Arc" | "RefCell" | "Mutex"))
        {
            let is_holder = |inner: &Expr| {
                let Expr::Call(inner) = unparenthesized(inner) else {
                    return false;
                };
                let Expr::Path(function) = inner.func.as_ref() else {
                    return false;
                };
                function.path.is_ident("Some")
            };
            let inner = if names
                .first()
                .is_some_and(|name| matches!(name.as_str(), "Rc" | "Arc"))
            {
                let Expr::Call(inner) = unparenthesized(argument) else {
                    return None;
                };
                let Expr::Path(function) = inner.func.as_ref() else {
                    return None;
                };
                if !function
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "new")
                {
                    return None;
                }
                let Expr::Path(container) = inner.func.as_ref() else {
                    return None;
                };
                if !container.path.segments.iter().any(|segment| {
                    matches!(segment.ident.to_string().as_str(), "RefCell" | "Mutex")
                }) {
                    return None;
                }
                inner.args.first()?
            } else {
                argument
            };
            return is_holder(inner).then_some(FixtureKind::OptionHolder);
        }
        None
    }

    /// Resolves only locally proven fixture bindings, never variable naming.
    fn fixture_kind(&self, expression: &Expr) -> Option<FixtureKind> {
        if let Some(kind) = self.fixture_field_kind(expression) {
            return Some(kind);
        }
        if let Expr::Path(path) = unparenthesized(expression)
            && let Some(name) = path.path.get_ident()
        {
            return self
                .blocks
                .iter()
                .skip(self.functions.first_binding_scope)
                .rev()
                .find_map(|block| block.bindings.get(&name.to_string()).copied())
                .flatten();
        }
        self.fixture_constructor(expression)
    }

    /// Names unqualified concrete types used by test-only impls.
    fn simple_type_name(ty: &Type) -> Option<String> {
        match ty {
            Type::Reference(reference) => Self::simple_type_name(&reference.elem),
            Type::Path(path) if path.qself.is_none() => path
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string()),
            _ => None,
        }
    }

    /// Resolves an explicit standard-library path or directly imported type.
    fn fixture_type(&self, names: &[&Ident], absolute: bool) -> Option<FixtureKind> {
        resolve_fixture_type(names, absolute, |namespace, terminal| {
            let module = self.modules.last()?;
            for block in self.blocks.iter().rev() {
                if let Break(imported) =
                    fixture_import(block.items.iter().copied(), namespace, terminal)
                {
                    return Some(Break(imported));
                }
            }
            Some(fixture_import(module.iter(), namespace, terminal))
        })
    }

    /// Resolves a fixture marker from a typed parameter or local binding.
    fn typed_fixture(&self, pattern: &Pat, ty: &Type) -> Option<(String, FixtureKind)> {
        let Pat::Ident(ident) = pattern else {
            return None;
        };
        if ident.by_ref.is_some() || ident.subpat.is_some() {
            return None;
        }
        let kind = self.fixture_type_from_type(ty)?;
        Some((ident.ident.to_string(), kind))
    }

    /// Looks through references to identify standard fixture-bearing parameters.
    fn fixture_type_from_type(&self, ty: &Type) -> Option<FixtureKind> {
        let selected = match ty {
            Type::Reference(reference) => reference.elem.as_ref(),
            Type::Path(_) => ty,
            _ => return None,
        };
        let Type::Path(path) = selected else {
            return None;
        };
        if path.qself.is_some() {
            return None;
        }
        let names = path
            .path
            .segments
            .iter()
            .map(|segment| &segment.ident)
            .collect::<Vec<_>>();
        self.fixture_type(&names, path.path.leading_colon.is_some())
    }

    /// Excludes calls only when their syntax identifies a fixture operation.
    fn is_fixture_access(&self, expression: &Expr) -> bool {
        let expression = unparenthesized(expression);
        if let Expr::Unsafe(unsafe_block) = expression {
            return unsafe_block.block.stmts.last().is_some_and(|statement| {
                matches!(statement, Stmt::Expr(tail, None) if is_pointer_fixture_access(tail))
            });
        }
        let Expr::MethodCall(call) = expression else {
            return false;
        };
        if !call.args.is_empty() {
            return false;
        }
        let fixture = self.fixture_kind(&call.receiver);
        if matches!(call.method.to_string().as_str(), "as_mut" | "take")
            && self.fixture_field_kind(&call.receiver) == Some(FixtureKind::OptionHolder)
        {
            return true;
        }
        if matches!(call.method.to_string().as_str(), "pop")
            && let Expr::Path(path) = unparenthesized(&call.receiver)
            && let Some(name) = path.path.get_ident()
            && self.has_nonempty_witness(&name.to_string(), call.span().start().line)
        {
            return true;
        }
        matches!(
            (fixture, call.method.to_string().as_str()),
            (Some(FixtureKind::Mutex), "lock" | "try_lock")
                | (
                    Some(FixtureKind::RwLock),
                    "read" | "try_read" | "write" | "try_write"
                )
                | (Some(FixtureKind::JoinHandle), "join")
                | (
                    Some(FixtureKind::OptionHolder),
                    "as_ref" | "as_mut" | "take" | "borrow" | "borrow_mut" | "lock" | "try_lock"
                )
        )
    }

    /// Proves that a pop receiver was checked nonempty before this extraction.
    fn has_nonempty_witness(&self, receiver: &str, call_line: usize) -> bool {
        let start = self
            .functions
            .owner_span
            .map_or(1, |span| span.start.get())
            .min(call_line);
        for line in (start..call_line).rev() {
            let Some(source) = source_line(self.lines, line) else {
                continue;
            };
            if source.contains(&format!("{receiver}.pop(")) {
                return false;
            }
            if source.contains("assert") && length_asserts_nonempty(source, receiver) {
                return true;
            }
        }
        false
    }

    /// Explains why one syntactically proven fixture extraction is excluded.
    fn fixture_exclusion_reason(expression: &Expr) -> String {
        let expression = unparenthesized(expression);
        if matches!(expression, Expr::Unsafe(_)) {
            "The unsafe expression extracts fixture storage through a pointer or UnsafeCell-like accessor"
                .to_owned()
        } else if matches!(
            expression,
            Expr::MethodCall(call) if call.method == "pop"
        ) {
            "The collection was proven nonempty immediately before this pop extraction".to_owned()
        } else {
            "The receiver acquires or extracts test-owned synchronization or holder state"
                .to_owned()
        }
    }

    /// Resolves fields of the current impl only when syntax proves fixture access.
    fn fixture_field_kind(&self, expression: &Expr) -> Option<FixtureKind> {
        let Expr::Field(field) = unparenthesized(expression) else {
            return None;
        };
        if !matches!(
            unparenthesized(&field.base),
            Expr::Path(path) if path.path.is_ident("self")
        ) {
            return None;
        }
        match &field.member {
            Member::Named(name) => self.current_fixture_fields.get(&name.to_string()).copied(),
            Member::Unnamed(_) => None,
        }
    }
}

impl<'ast> Visit<'ast> for RustCollector<'_, 'ast> {
    fn visit_file(&mut self, i: &'ast syn::File) {
        self.test_context |= i.attrs.iter().any(attribute_enables_test_code);
        visit::visit_file(self, i);
    }

    fn visit_item(&mut self, i: &'ast Item) {
        self.with_attributes(|this| visit::visit_item(this, i));
    }

    fn visit_impl_item(&mut self, i: &'ast ImplItem) {
        self.with_attributes(|this| visit::visit_impl_item(this, i));
    }

    fn visit_trait_item(&mut self, i: &'ast TraitItem) {
        self.with_attributes(|this| visit::visit_trait_item(this, i));
    }

    fn visit_expr(&mut self, i: &'ast Expr) {
        self.with_attributes(|this| visit::visit_expr(this, i));
    }

    fn visit_stmt_macro(&mut self, i: &'ast StmtMacro) {
        self.with_attributes(|this| visit::visit_stmt_macro(this, i));
    }

    fn visit_stmt(&mut self, i: &'ast Stmt) {
        if self.functions.role.is_test()
            && let Some(call) = discarded_error_assertion(i)
        {
            let depth = self.cfg.len();
            for attribute in &call.attrs {
                self.visit_attribute(attribute);
            }
            self.push_span("fallibleErrorCheck", call.span());
            self.cfg.truncate(depth);
        }
        visit::visit_stmt(self, i);
    }

    fn visit_arm(&mut self, i: &'ast Arm) {
        let mut bindings = BlockScope::default();
        record_bindings(&mut bindings.bindings, &i.pat);
        self.blocks.push(bindings);
        self.with_attributes(|this| visit::visit_arm(this, i));
        self.blocks.pop();
    }

    fn visit_variant(&mut self, i: &'ast Variant) {
        self.with_attributes(|this| visit::visit_variant(this, i));
    }

    fn visit_field(&mut self, i: &'ast Field) {
        self.with_attributes(|this| visit::visit_field(this, i));
    }

    fn visit_attribute(&mut self, i: &'ast Attribute) {
        // The audit already selects `cfg(test)` code; other configurations
        // restrict which builds exercise the check within that selection.
        // cfg_attr only gates inclusion when one of its nested attributes is cfg.
        if attribute_is_inclusion_gate(i) && !attribute_enables_test_code(i) {
            self.cfg
                .push(source_slice(self.lines, i.span().start(), i.span().end()));
        }
    }

    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        self.visit_function(&i.attrs, &i.sig, &i.block, Some(function_id(i)), false);
    }

    fn visit_impl_item_fn(&mut self, i: &'ast ImplItemFn) {
        // An associated function needs type resolution; a terminal method name
        // cannot establish this identity.
        self.visit_function(
            &i.attrs,
            &i.sig,
            &i.block,
            None,
            self.test_drop_impl && i.sig.ident == "drop",
        );
    }

    fn visit_item_mod(&mut self, i: &'ast ItemMod) {
        let previous = self.test_context;
        self.test_context |= i.attrs.iter().any(attribute_enables_test_code);
        if let Some((_, items)) = &i.content {
            self.modules.push(items);
            let blocks = take(&mut self.blocks);
            let functions = take(&mut self.functions);
            let in_const = replace(&mut self.in_const, false);
            visit::visit_item_mod(self, i);
            self.in_const = in_const;
            self.functions = functions;
            self.blocks = blocks;
            self.modules.pop();
        }
        self.test_context = previous;
    }

    fn visit_item_impl(&mut self, i: &'ast ItemImpl) {
        let previous = self.test_context;
        let previous_trait_impl = replace(
            &mut self.test_trait_impl,
            i.trait_.is_some() && (self.test_context || self.functions.role.is_test()),
        );
        self.test_context |= i.attrs.iter().any(attribute_enables_test_code);
        let drop_impl = i.trait_.as_ref().is_some_and(|(_, path, _)| {
            path.segments
                .last()
                .is_some_and(|segment| segment.ident == "Drop")
        });
        let previous_drop_impl = replace(&mut self.test_drop_impl, drop_impl);
        let previous_fixture_fields = replace(
            &mut self.current_fixture_fields,
            self.fixture_struct_fields
                .get(&RustCollector::simple_type_name(&i.self_ty).unwrap_or_default())
                .cloned()
                .unwrap_or_default(),
        );
        visit::visit_item_impl(self, i);
        self.current_fixture_fields = previous_fixture_fields;
        self.test_drop_impl = previous_drop_impl;
        self.test_trait_impl = previous_trait_impl;
        self.test_context = previous;
    }

    fn visit_block(&mut self, i: &'ast Block) {
        self.blocks.push(BlockScope {
            items: i
                .stmts
                .iter()
                .filter_map(|statement| match statement {
                    Stmt::Item(item) => Some(item),
                    _ => None,
                })
                .collect(),
            ..BlockScope::default()
        });
        if self.functions.role.is_test() {
            for local_assertion in bound_discarded_error_assertions(i) {
                let depth = self.cfg.len();
                for attribute in local_assertion
                    .local
                    .attrs
                    .iter()
                    .chain(local_assertion.call.attrs.iter())
                {
                    self.visit_attribute(attribute);
                }
                self.push_span("fallibleErrorCheck", local_assertion.call.span());
                self.cfg.truncate(depth);
            }
        }
        visit::visit_block(self, i);
        self.blocks.pop();
    }

    fn visit_local(&mut self, i: &'ast Local) {
        self.with_attributes(|this| visit::visit_local(this, i));
        let fixture = self
            .functions
            .role
            .is_test()
            .then(|| self.local_fixture(i))
            .flatten();
        if let Some(block) = self.blocks.last_mut() {
            record_bindings(&mut block.bindings, &i.pat);
            if let Some((name, kind)) = fixture {
                block.bindings.insert(name, Some(kind));
            }
        }
    }

    fn visit_expr_closure(&mut self, i: &'ast ExprClosure) {
        let mut parameters = BlockScope::default();
        for input in &i.inputs {
            record_bindings(&mut parameters.bindings, input);
        }
        self.blocks.push(parameters);
        // A closure body is deferred even if the closure is constructed in a const.
        let previous = replace(&mut self.in_const, false);
        visit::visit_expr_closure(self, i);
        self.in_const = previous;
        self.blocks.pop();
    }

    fn visit_item_const(&mut self, i: &'ast ItemConst) {
        self.in_constant(|this| visit::visit_item_const(this, i));
    }

    fn visit_item_static(&mut self, i: &'ast ItemStatic) {
        self.in_constant(|this| visit::visit_item_static(this, i));
    }

    fn visit_impl_item_const(&mut self, i: &'ast ImplItemConst) {
        self.in_constant(|this| visit::visit_impl_item_const(this, i));
    }

    fn visit_trait_item_const(&mut self, i: &'ast TraitItemConst) {
        self.in_constant(|this| visit::visit_trait_item_const(this, i));
    }

    fn visit_expr_const(&mut self, i: &'ast ExprConst) {
        self.in_constant(|this| visit::visit_expr_const(this, i));
    }

    fn visit_macro(&mut self, i: &'ast Macro) {
        let Some(name) = i
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
        else {
            return;
        };
        let Some(mut kind) = rust_macro_kind(&name) else {
            return;
        };
        // A test-owned destructor can deliberately trigger an unwind. An
        // ordinary function named `drop` carries no such meaning.
        if kind == "unexpectedBranch"
            && (self.functions.expects_panic || self.functions.test_destructor)
        {
            return;
        }
        if kind == "assertion" && self.in_const {
            kind = "compileTimeAssertion";
        }
        let test_owned = self.test_context || self.functions.role.is_test();
        if kind == "compileTimeAssertion" && !test_owned {
            return;
        }
        if kind == "compileTimeAssertion" || self.functions.name.is_some() {
            self.push_span(kind, i.span());
        }
    }

    fn visit_expr_call(&mut self, i: &'ast ExprCall) {
        for attribute in &i.attrs {
            self.visit_attribute(attribute);
        }
        if self.functions.role.is_test()
            && let Some(function) = self.resolve_function(&i.func)
        {
            if let Some(test_id) = self.functions.role.test_id() {
                // A regular call is enough to link even if this caller also
                // invokes the helper inside a panic expectation.
                let call = self
                    .calls
                    .entry(function_id(function))
                    .or_default()
                    .entry(test_id.clone())
                    .or_insert_with(|| NativeCall {
                        normal: false,
                        evidence: caller_evidence(
                            self.path,
                            self.lines,
                            test_id,
                            i.span(),
                            if matches!(i.func.as_ref(), Expr::Path(path) if path.path.segments.len() > 1)
                            {
                                "nativeQualified"
                            } else {
                                "nativeDirect"
                            },
                            i,
                        ),
                    });
                call.normal |= !self.functions.expects_panic;
            }
            if function.block.stmts.is_empty() && function_has_bounded_type_parameter(&function.sig)
            {
                self.push_range(
                    "compileTimeAssertion",
                    i.func.span().start(),
                    i.span().end(),
                );
            }
        }
        self.visit_call_children(i);
    }

    /// Records only test observations supported by recognized receiver syntax.
    ///
    /// Mock constraints and proven fixture exclusions rely on their receiver
    /// shapes; `.expect(...)` collection is a separate test-context heuristic.
    fn visit_expr_method_call(&mut self, i: &'ast ExprMethodCall) {
        for attribute in &i.attrs {
            self.visit_attribute(attribute);
        }
        if self.functions.role.is_test()
            && i.method == "withf"
            && i.args.len() == 1
            && let Some(argument) = i.args.first()
            && is_mock_expectation_chain(&i.receiver)
        {
            self.push_range(
                "mockArgumentCheck",
                argument.span().start(),
                argument.span().end(),
            );
        }
        if self.functions.role.is_test()
            && i.method == "times"
            && !i.args.is_empty()
            && is_mock_expectation_chain(&i.receiver)
        {
            self.push_range("mockCallCount", i.method.span().start(), i.span().end());
        }
        if i.method == "expect" && self.functions.role.is_test() {
            self.push_range(
                "fallibleValueCheck",
                i.receiver.span().start(),
                i.span().end(),
            );
            if self.is_fixture_access(&i.receiver) {
                let reason = Self::fixture_exclusion_reason(&i.receiver);
                // Keep this candidate's ID stable for subsequent source sites,
                // while removing the false predicate after scanning the file.
                if let Some(assertion) = self.assertions.last_mut() {
                    assertion.fixture_exclusion_reason = Some(reason);
                }
            }
        }
        self.visit_expr(&i.receiver);
        if let Some(arguments) = &i.turbofish {
            self.visit_angle_bracketed_generic_arguments(arguments);
        }
        for argument in &i.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_path(&mut self, i: &'ast ExprPath) {
        if self.visiting_direct_call_target || !self.functions.role.is_test() {
            visit::visit_expr_path(self, i);
            return;
        }
        if let (Some(function), Some(test_id)) =
            (self.resolve_function_path(i), self.functions.role.test_id())
        {
            self.candidate_calls
                .entry(function_id(function))
                .or_default()
                .entry(test_id.clone())
                .or_insert_with(|| CallerEvidence {
                    kind: "unresolvedCandidate".to_owned(),
                    test_id: test_id.clone(),
                    path: self.path.to_owned(),
                    line: parser_line(i.span().start().line),
                    end_line: i.span().end().line,
                    column: NonZeroUsize::MIN.saturating_add(
                        source_line(self.lines, i.span().start().line)
                            .map_or(0, |text| byte_column(text, i.span().start())),
                    ),
                    expression: source_slice(self.lines, i.span().start(), i.span().end()),
                });
        }
        visit::visit_expr_path(self, i);
    }
}

/// Keeps an owner's complete line range present or absent as one invariant.
#[derive(Clone, Copy)]
struct OwnerSpan {
    start: NonZeroUsize,
    end: NonZeroUsize,
}

/// Separates diagnostic display names from the identities used for linking.
#[derive(Default)]
struct FunctionContext {
    role: FunctionRole,
    name: Option<String>,
    helper: Option<FunctionId>,
    expects_panic: bool,
    test_destructor: bool,
    /// Retains the enclosing registered test for a local trait callback implementation.
    callback_test_id: Option<String>,
    owner_span: Option<OwnerSpan>,
    // Function items cannot capture variables from an enclosing function.
    first_binding_scope: usize,
}

/// Distinguishes named test ownership from unregistered test-context code.
#[derive(Default)]
enum FunctionRole {
    #[default]
    Ordinary,
    TestContext,
    RegisteredTest(String),
}

impl FunctionRole {
    /// Gets the inventory owner for assertions directly in a registered test.
    fn test_id(&self) -> Option<&String> {
        match self {
            Self::RegisteredTest(id) => Some(id),
            Self::Ordinary | Self::TestContext => None,
        }
    }

    /// Determines whether test-specific predicate checks apply.
    fn is_test(&self) -> bool {
        !matches!(self, Self::Ordinary)
    }
}

/// Identifies a declaration by its position within the current parsed file.
type FunctionId = (usize, usize);

/// Retains the syntax edge needed to prove one native test-to-helper call.
struct NativeCall {
    /// Records that this helper/test pair has a resolved call outside an
    /// expected panic; `unexpectedBranch` attribution requires that witness.
    normal: bool,
    evidence: CallerEvidence,
}

/// Holds the distinct item and local name scopes of one visited Rust block.
#[derive(Default)]
struct BlockScope<'ast> {
    /// Precollects all item declarations because item scope starts with the block.
    items: Vec<&'ast Item>,
    /// Records locals introduced in visit order after their initializers.
    ///
    /// A present `None` marks a non-fixture or unproven local and shadows any
    /// same-name fixture from an outer scope.
    bindings: BTreeMap<String, Option<FixtureKind>>,
}

/// Identifies receivers tied to standard synchronization or thread fixtures.
#[derive(Clone, Copy, Eq, PartialEq)]
enum FixtureKind {
    Mutex,
    RwLock,
    JoinHandle,
    OptionHolder,
}

/// Follows a fluent mock expectation chain to its `expect_*` root.
fn is_mock_expectation_chain(mut expression: &Expr) -> bool {
    loop {
        let Expr::MethodCall(call) = unparenthesized(expression) else {
            return false;
        };
        if call.method.to_string().starts_with("expect_") {
            return true;
        }
        expression = &call.receiver;
    }
}

/// Identifies a discarded, standalone error observation rather than setup for another predicate.
fn discarded_error_assertion(statement: &Stmt) -> Option<&ExprMethodCall> {
    let Stmt::Expr(expression, Some(_)) = statement else {
        return None;
    };
    let Expr::MethodCall(call) = unparenthesized(expression) else {
        return None;
    };
    match call.method.to_string().as_str() {
        "unwrap_err" if call.args.is_empty() => Some(call),
        "expect_err" if call.args.len() == 1 => Some(call),
        _ => None,
    }
}

/// Binds one source predicate to a simple local that is discarded immediately.
struct BoundDiscardedErrorAssertion<'a> {
    local: &'a Local,
    call: &'a ExprMethodCall,
}

/// Finds named rejection observations used only by an adjacent `drop`.
fn bound_discarded_error_assertions(block: &Block) -> Vec<BoundDiscardedErrorAssertion<'_>> {
    block
        .stmts
        .windows(2)
        .filter_map(|statements| {
            let [Stmt::Local(local), discard] = statements else {
                return None;
            };
            let name = single_binding_name(&local.pat)?;
            let call = local
                .init
                .as_ref()
                .and_then(|initial| error_result_assertion(&initial.expr))?;
            explicit_drop(discard, &name.to_string())
                .then_some(BoundDiscardedErrorAssertion { local, call })
        })
        .collect()
}

/// Resolves a simple named local, including an explicit type annotation.
fn single_binding_name(pattern: &Pat) -> Option<&Ident> {
    match pattern {
        Pat::Ident(identifier) => Some(&identifier.ident),
        Pat::Paren(parenthesized) => single_binding_name(&parenthesized.pat),
        Pat::Type(typed) => single_binding_name(&typed.pat),
        _ => None,
    }
}

/// Returns the recognized rejection extraction from one local initializer.
fn error_result_assertion(expression: &Expr) -> Option<&ExprMethodCall> {
    let Expr::MethodCall(call) = unparenthesized(expression) else {
        return None;
    };
    match call.method.to_string().as_str() {
        "unwrap_err" if call.args.is_empty() => Some(call),
        "expect_err" if call.args.len() == 1 => Some(call),
        _ => None,
    }
}

/// Recognizes the exact adjacent discard form without claiming general liveness.
fn explicit_drop(statement: &Stmt, binding: &str) -> bool {
    let Stmt::Expr(expression, _) = statement else {
        return false;
    };
    let Expr::Call(call) = unparenthesized(expression) else {
        return false;
    };
    let Expr::Path(function) = unparenthesized(&call.func) else {
        return false;
    };
    if !function
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "drop")
        || call.args.len() != 1
    {
        return false;
    }
    let Some(argument) = call.args.first() else {
        return false;
    };
    matches!(
        unparenthesized(argument),
        Expr::Path(path) if path.path.is_ident(binding)
    )
}

/// Restricts shared assertion ownership to files that contain test-only modules.
fn is_test_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.ends_with("_test.rs")
        || lower.ends_with(".tests.rs")
}

/// Recognizes an exact test-only cfg without treating production feature gates as tests.
fn attribute_enables_test_code(attribute: &Attribute) -> bool {
    if !attribute.path().is_ident("cfg") {
        return false;
    }
    let Meta::List(list) = &attribute.meta else {
        return false;
    };
    list.tokens.to_string() == "test"
}

/// Identifies attributes that can change whether their owner is compiled.
fn attribute_is_inclusion_gate(attribute: &Attribute) -> bool {
    if attribute.path().is_ident("cfg") {
        return true;
    }
    if !attribute.path().is_ident("cfg_attr") {
        return false;
    }
    let Meta::List(list) = &attribute.meta else {
        return false;
    };
    let Ok(arguments) = parse2::<CfgAttrArguments>(list.tokens.clone()) else {
        return false;
    };
    arguments
        .attributes
        .iter()
        .any(|meta| meta.path().is_ident("cfg"))
}

/// Parses the condition and applied metadata of one `cfg_attr`.
struct CfgAttrArguments {
    attributes: Vec<Meta>,
}

impl Parse for CfgAttrArguments {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let condition: Meta = input.parse()?;
        let _condition = condition;
        _ = input.parse::<Comma>()?;
        let attributes = Punctuated::<Meta, Comma>::parse_terminated(input)?
            .into_iter()
            .collect();
        Ok(Self { attributes })
    }
}

/// Determines whether a file can anchor an explicit `crate::` path.
fn is_crate_root(path: &str) -> bool {
    let segments = path.split('/').collect::<Vec<_>>();
    // Files declared via custom Cargo targets or module paths need build
    // metadata to resolve `crate::`; only conventional roots are inferred.
    matches!(
        segments.as_slice(),
        ["lib.rs" | "main.rs"]
            | [.., "src", "lib.rs" | "main.rs"]
            | [.., "src", "bin", _]
            | [.., "src", "bin", _, "main.rs"]
            | [.., "tests", _]
    )
}

/// Identifies established test helpers that assert a closure unwinds.
fn is_panic_expectation_call(expression: &Expr) -> bool {
    matches!(unparenthesized(expression), Expr::Path(path)
        if path.qself.is_none() && path.path.segments.last()
            .is_some_and(|segment| segment.ident == "assert_panics" || segment.ident == "assert_panics_with"))
}

/// Uses declaration coordinates independent of how the caller spelled its path.
fn function_id(function: &ItemFn) -> FunctionId {
    let start = function.sig.ident.span().start();
    (start.line, start.column)
}

/// Selects an exact name only when alternative declarations do not compete.
fn unique_named_item<'ast>(
    items: impl Iterator<Item = &'ast Item>,
    name: &str,
) -> Result<Option<&'ast Item>, ()> {
    let mut candidates = items.filter(|item| {
        let ident = match item {
            Item::Fn(item) => &item.sig.ident,
            Item::Mod(item) => &item.ident,
            Item::Const(item) => &item.ident,
            Item::Static(item) => &item.ident,
            Item::Struct(item) => &item.ident,
            Item::Enum(item) => &item.ident,
            Item::Type(item) => &item.ident,
            _ => return false,
        };
        ident == name
    });
    let candidate = candidates.next();
    if candidates.next().is_some() {
        Err(())
    } else {
        Ok(candidate)
    }
}

/// Follows module qualifiers, stopping at an external module or unknown binding.
fn walk_items<'ast>(items: &'ast [Item], names: &[String]) -> Option<&'ast Item> {
    let (first, remaining) = names.split_first()?;
    walk_child(unique_named_item(items.iter(), first).ok()??, remaining)
}

/// Requires every nonterminal component to be an inline module declaration.
fn walk_child<'ast>(item: &'ast Item, remaining: &[String]) -> Option<&'ast Item> {
    if remaining.is_empty() {
        return Some(item);
    }
    let Item::Mod(module) = item else {
        return None;
    };
    walk_items(&module.content.as_ref()?.1, remaining)
}

/// Treats unresolvable imports as possible competing names instead of guessing.
fn import_could_supply(item: &Item, name: &str) -> bool {
    /// Reports whether a use tree could introduce the name into its scope.
    fn introduces(tree: &UseTree, name: &str) -> bool {
        match tree {
            UseTree::Path(path) => {
                matches!(path.tree.as_ref(), UseTree::Name(leaf) if leaf.ident == "self" && path.ident == name)
                    || introduces(&path.tree, name)
            }
            UseTree::Name(leaf) => leaf.ident == name,
            UseTree::Rename(rename) => rename.rename == name,
            UseTree::Glob(_) => true,
            UseTree::Group(group) => group.items.iter().any(|item| introduces(item, name)),
        }
    }
    matches!(item, Item::Use(import) if introduces(&import.tree, name))
}

/// Identifies a standard fixture imported in this scope, if the name is present.
/// Shares standard type and qualification rules between every scope resolver.
fn resolve_fixture_type(
    names: &[&Ident],
    absolute: bool,
    mut imported: impl FnMut(&str, &str) -> Option<ControlFlow<bool>>,
) -> Option<FixtureKind> {
    let terminal = names.last()?.to_string();
    let (namespace, kind) = match terminal.as_str() {
        "Mutex" => ("sync", FixtureKind::Mutex),
        "RwLock" => ("sync", FixtureKind::RwLock),
        "JoinHandle" => ("thread", FixtureKind::JoinHandle),
        _ => return None,
    };
    if matches!(names, [root, module, _] if *root == "std" && *module == namespace) {
        return Some(kind);
    }
    if absolute || names.len() != 1 {
        return None;
    }
    matches!(imported(namespace, &terminal)?, Break(true)).then_some(kind)
}

/// Resolves one standard fixture import without guessing through ambiguous names.
fn fixture_import<'ast>(
    items: impl Iterator<Item = &'ast Item> + Clone,
    namespace: &str,
    name: &str,
) -> ControlFlow<bool> {
    /// Searches groups without erasing any of the import's path qualifiers.
    fn imports_path(tree: &UseTree, path: &[&str]) -> bool {
        match (tree, path) {
            (UseTree::Path(tree), [first, rest @ ..]) => {
                tree.ident == *first && imports_path(&tree.tree, rest)
            }
            (UseTree::Name(tree), [last]) => tree.ident == *last,
            (UseTree::Group(group), _) => group.items.iter().any(|tree| imports_path(tree, path)),
            _ => false,
        }
    }
    /// Distinguishes explicit imports from glob imports that compete only by possibility.
    fn explicitly_introduces(tree: &UseTree, name: &str) -> bool {
        match tree {
            UseTree::Path(path) => explicitly_introduces(&path.tree, name),
            UseTree::Name(leaf) => leaf.ident == name,
            UseTree::Rename(rename) => rename.rename == name,
            UseTree::Group(group) => group
                .items
                .iter()
                .any(|item| explicitly_introduces(item, name)),
            UseTree::Glob(_) => false,
        }
    }
    if !matches!(unique_named_item(items.clone(), name), Ok(None)) {
        return Break(false);
    }
    let mut standard = false;
    let mut possible = false;
    let mut explicit_conflict = false;
    for import in items.filter_map(|item| match item {
        Item::Use(import) if import_could_supply(item, name) => Some(import),
        _ => None,
    }) {
        possible = true;
        if imports_path(&import.tree, &["std", namespace, name]) {
            standard |= true;
        } else if explicitly_introduces(&import.tree, name) {
            explicit_conflict = true;
        }
    }
    // An explicit Rust import takes precedence over competing glob imports.
    (standard && !explicit_conflict)
        .then_some(Break(true))
        .or_else(|| possible.then_some(Break(false)))
        .unwrap_or(Continue(()))
}

/// Marks pattern bindings as shadows until a fixture constructor proves their type.
fn record_bindings(bindings: &mut BTreeMap<String, Option<FixtureKind>>, pattern: &Pat) {
    struct Bindings<'a>(&'a mut BTreeMap<String, Option<FixtureKind>>);

    impl<'ast> Visit<'ast> for Bindings<'_> {
        fn visit_pat_ident(&mut self, i: &'ast PatIdent) {
            self.0.insert(i.ident.to_string(), None);
            visit::visit_pat_ident(self, i);
        }
    }
    Bindings(bindings).visit_pat(pattern);
}

/// Captures the exact syntax that links a registered test to a native helper.
pub(super) fn caller_evidence(
    path: &str,
    lines: &[&str],
    test_id: &str,
    span: Span,
    kind: &str,
    call: &ExprCall,
) -> CallerEvidence {
    let start = span.start();
    CallerEvidence {
        kind: kind.to_owned(),
        test_id: test_id.to_owned(),
        path: path.to_owned(),
        line: parser_line(start.line),
        end_line: span.end().line,
        column: NonZeroUsize::MIN.saturating_add(
            source_line(lines, start.line).map_or(0, |text| byte_column(text, start)),
        ),
        expression: source_slice(lines, call.span().start(), call.span().end()),
    }
}

/// Resolves synchronization fields and `Option` holders in test-owned structs.
fn fixture_struct_fields(items: &[Item]) -> BTreeMap<String, BTreeMap<String, FixtureKind>> {
    fn field_fixture_type(items: &[Item], ty: &Type) -> Option<FixtureKind> {
        let Type::Path(path) = ty else {
            return None;
        };
        if path.qself.is_some() {
            return None;
        }
        let names = path
            .path
            .segments
            .iter()
            .map(|segment| &segment.ident)
            .collect::<Vec<_>>();
        resolve_fixture_type(
            &names,
            path.path.leading_colon.is_some(),
            |namespace, terminal| Some(fixture_import(items.iter(), namespace, terminal)),
        )
    }

    fn collect(items: &[Item], result: &mut BTreeMap<String, BTreeMap<String, FixtureKind>>) {
        let option_fields = items
            .iter()
            .filter_map(|item| match item {
                Item::Struct(struct_) => {
                    let fields = struct_
                        .fields
                        .iter()
                        .filter_map(|field| {
                            let Type::Path(path) = &field.ty else {
                                return None;
                            };
                            let is_option = path
                                .path
                                .segments
                                .last()
                                .is_some_and(|segment| segment.ident == "Option");
                            let name = field.ident.as_ref()?.to_string();
                            is_option.then_some(name)
                        })
                        .collect::<BTreeSet<_>>();
                    (!fields.is_empty()).then(|| (struct_.ident.to_string(), fields))
                }
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        for item in items {
            let Item::Struct(struct_) = item else {
                continue;
            };
            let fields = struct_
                .fields
                .iter()
                .filter_map(|field| {
                    Some((
                        field.ident.as_ref()?.to_string(),
                        field_fixture_type(items, &field.ty)?,
                    ))
                })
                .collect::<BTreeMap<_, _>>();
            if !fields.is_empty() {
                result
                    .entry(struct_.ident.to_string())
                    .or_default()
                    .extend(fields);
            }
        }
        for item in items {
            if let Item::Impl(impl_) = item
                && let Some(name) = RustCollector::simple_type_name(&impl_.self_ty)
                && let Some(fields) = option_fields.get(&name)
            {
                let mut initialized = BTreeSet::new();
                for impl_item in &impl_.items {
                    let ImplItem::Fn(function) = impl_item else {
                        continue;
                    };
                    if function.sig.ident != "new" {
                        continue;
                    }
                    let mut visitor = SomeFieldVisitor {
                        fields,
                        initialized: BTreeSet::new(),
                    };
                    visitor.visit_block(&function.block);
                    initialized.extend(visitor.initialized);
                }
                result.entry(name).or_default().extend(
                    initialized
                        .into_iter()
                        .map(|field| (field, FixtureKind::OptionHolder)),
                );
            }
            if let Item::Mod(module) = item
                && let Some((_, nested)) = &module.content
            {
                collect(nested, result);
            }
        }
    }

    struct SomeFieldVisitor<'a> {
        fields: &'a BTreeSet<String>,
        initialized: BTreeSet<String>,
    }

    impl<'ast> Visit<'ast> for SomeFieldVisitor<'_> {
        fn visit_expr_struct(&mut self, i: &'ast ExprStruct) {
            for field in &i.fields {
                let Member::Named(member) = &field.member else {
                    continue;
                };
                let name = member.to_string();
                if !self.fields.contains(&name) {
                    continue;
                }
                let Expr::Call(call) = unparenthesized(&field.expr) else {
                    continue;
                };
                let Expr::Path(path) = call.func.as_ref() else {
                    continue;
                };
                if path.path.is_ident("Some") {
                    self.initialized.insert(name);
                }
            }
            visit::visit_expr_struct(self, i);
        }
    }

    let mut result = BTreeMap::new();
    collect(items, &mut result);
    result
}

/// Recognizes pointer conversions and explicitly constructed literal fixtures.
fn is_pointer_fixture_access(expression: &Expr) -> bool {
    let Expr::MethodCall(call) = unparenthesized(expression) else {
        return false;
    };
    if !call.args.is_empty() || (call.method != "as_ref" && call.method != "as_mut") {
        return false;
    }

    match unparenthesized(&call.receiver) {
        Expr::RawAddr(_) => true,
        Expr::Cast(cast) => matches!(cast.ty.as_ref(), Type::Ptr(_)),
        Expr::MethodCall(get) if get.args.is_empty() && get.method == "get" => true,
        // A literal wrapped directly in `Some` cannot probe an API result.
        Expr::Call(constructor) => {
            matches!(constructor.func.as_ref(), Expr::Path(path) if path.path.is_ident("Some"))
                && matches!(constructor.args.first(), Some(Expr::Lit(_)))
        }
        _ => false,
    }
}

/// Recognizes common direct nonempty assertions without treating variable names as contracts.
fn length_asserts_nonempty(source: &str, receiver: &str) -> bool {
    let not_empty = format!("!{receiver}.is_empty()");
    if source.contains(&not_empty) {
        return true;
    }
    let len_marker = format!("{receiver}.len()");
    let Some(after_len) = source.split_once(&len_marker).map(|(_, tail)| tail) else {
        return false;
    };
    if !source.contains("assert_eq!(") {
        return after_len.contains("> 0")
            || after_len.contains(">= 1")
            || after_len.contains("!= 0");
    }
    let Some((_, arguments)) = after_len.split_once(',') else {
        return false;
    };
    arguments
        .chars()
        .find(char::is_ascii_digit)
        .is_some_and(|digit| digit != '0')
}

/// Recognizes a generic type parameter whose trait bound can reject a call.
fn function_has_bounded_type_parameter(signature: &Signature) -> bool {
    signature
        .generics
        .type_params()
        .any(|parameter| !parameter.bounds.is_empty())
        || signature
            .generics
            .where_clause
            .as_ref()
            .is_some_and(|clause| {
                clause.predicates.iter().any(|predicate| {
                    matches!(
                        predicate,
                        WherePredicate::Type(predicate)
                            if !predicate.bounds.is_empty()
                    )
                })
            })
}

/// Removes grouping without interpreting any runtime expression.
fn unparenthesized(mut expression: &Expr) -> &Expr {
    loop {
        match expression {
            Expr::Group(group) => expression = &group.expr,
            Expr::Paren(paren) => expression = &paren.expr,
            _ => return expression,
        }
    }
}

/// Classifies supported attributes without interpreting their test framework semantics.
fn test_attributes(attributes: &[Attribute]) -> Option<&'static str> {
    attributes.iter().find_map(|attribute| {
        let name = attribute
            .path()
            .segments
            .last()
            .map(|segment| segment.ident.to_string())?;
        match name.as_str() {
            "test" => Some("attributeTest"),
            "test_case" | "rstest" => Some("parameterizedTest"),
            "quickcheck" => Some("propertyTest"),
            _ => None,
        }
    })
}

/// Identifies assertion and failure macros while leaving custom names explicit diagnostics.
pub(super) fn rust_macro_kind(name: &str) -> Option<&'static str> {
    if matches!(
        name,
        "assert_impl_all"
            | "assert_not_impl_any"
            | "assert_eq_size"
            | "assert_eq_size_val"
            | "const_assert"
            | "const_assert_eq"
            | "const_assert_ne"
            | "assert_type_eq_all"
            | "static_assert"
            | "static_assertions_const"
    ) {
        Some("compileTimeAssertion")
    } else if name.starts_with("assert")
        || name.starts_with("debug_assert")
        || name.starts_with("prop_assert")
        || name == "ensure"
    {
        Some("assertion")
    } else if matches!(name, "panic" | "unreachable") {
        Some("unexpectedBranch")
    } else {
        None
    }
}

/// Extracts one macro or attribute from the original source rather than reformatting syntax.
pub(super) fn source_slice(lines: &[&str], start: LineColumn, end: LineColumn) -> String {
    let (Some(first), Some(last)) = (source_line(lines, start.line), source_line(lines, end.line))
    else {
        return String::new();
    };
    let start_byte = byte_column(first, start);
    let end_byte = byte_column(last, end);
    if start.line == end.line {
        return first.get(start_byte..end_byte).unwrap_or("").to_owned();
    }
    let middle = lines
        .get(start.line..end.line.saturating_sub(1))
        .unwrap_or_default();
    let first = first.get(start_byte..).unwrap_or("");
    let last = last.get(..end_byte).unwrap_or("");
    once(first)
        .chain(middle.iter().copied())
        .chain(once(last))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// Looks up a line using the parser's one-based line numbering.
pub(super) fn source_line<'a>(lines: &[&'a str], line: usize) -> Option<&'a str> {
    lines.get(line.checked_sub(1)?).copied()
}

/// Converts line numbers from real Syn spans, which are always one-based.
pub(super) fn parser_line(line: usize) -> NonZeroUsize {
    NonZeroUsize::new(line).expect("parsed source spans have positive line numbers")
}

/// Converts proc-macro character offsets to UTF-8 byte offsets.
pub(super) fn byte_column(line: &str, location: LineColumn) -> usize {
    // `syn::parse_file` strips a leading BOM, but the inventory retains its bytes.
    let parsed = if location.line == 1 {
        line.strip_prefix('\u{feff}').unwrap_or(line)
    } else {
        line
    };
    let offset = parsed
        .char_indices()
        .nth(location.column)
        .map_or(parsed.len(), |(offset, _)| offset);
    line.len()
        .saturating_sub(parsed.len())
        .saturating_add(offset)
}

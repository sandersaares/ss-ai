//! Imported and qualified Rust helper-call attribution.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use ss_ai_runtime::fail;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Arm, Block, Expr, ExprCall, ExprClosure, ExprForLoop, ExprIf, ExprPath, ExprWhile, Item,
    ItemFn, ItemMod, ItemUse, Local, Pat, Stmt, UseTree, Visibility, parse_file,
};

use crate::model::{AssertionSite, CallerEvidence, IndexedFile, TestCase};

use super::inventory::read_source;
use super::rust::{byte_column, caller_evidence, parser_line, source_line, source_slice};

/// Resolves explicit crate imports and qualified calls across Rust source files.
pub(super) fn resolve_imported_callers(
    repository_root: &Path,
    tests: &[TestCase],
    assertions: &mut [AssertionSite],
) -> Result<(), AppError> {
    resolve_imported_callers_with_reader(
        repository_root,
        tests,
        assertions,
        &read_source,
        &Path::is_file,
    )
}

/// Resolves cross-file callers from complete immutable head content.
pub(super) fn resolve_imported_callers_from_files(
    repository_root: &Path,
    tests: &[TestCase],
    assertions: &mut [AssertionSite],
    files: &[IndexedFile],
) -> Result<(), AppError> {
    let sources = files
        .iter()
        .filter_map(|file| {
            file.source
                .as_deref()
                .map(|source| (file.path.as_str(), source))
        })
        .collect::<BTreeMap<_, _>>();
    resolve_imported_callers_with_reader(
        repository_root,
        tests,
        assertions,
        &|path| {
            let Some(relative) = path.strip_prefix(repository_root).ok() else {
                return Ok(None);
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            Ok(sources
                .get(relative.as_str())
                .map(|source| source.as_bytes().to_vec()))
        },
        &|path| {
            path.strip_prefix(repository_root)
                .ok()
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .is_some_and(|relative| sources.contains_key(relative.as_str()))
        },
    )
}

/// Resolves callers through one working-tree or immutable source boundary.
fn resolve_imported_callers_with_reader(
    repository_root: &Path,
    tests: &[TestCase],
    assertions: &mut [AssertionSite],
    read: &dyn Fn(&Path) -> io::Result<Option<Vec<u8>>>,
    has_file: &dyn Fn(&Path) -> bool,
) -> Result<(), AppError> {
    let mut crates: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for path in tests.iter().map(|test| &test.path).chain(
        assertions
            .iter()
            .filter(|assertion| assertion.helper_name.is_some())
            .map(|assertion| &assertion.path),
    ) {
        if let Some(root) = rust_crate_root(repository_root, path, has_file) {
            crates.entry(root).or_default().push(path.clone());
        }
    }
    for (crate_root, mut paths) in crates {
        paths.sort();
        paths.dedup();
        resolve_crate_callers(
            repository_root,
            &crate_root,
            &paths,
            tests,
            assertions,
            read,
            has_file,
        )?;
    }
    Ok(())
}

/// Locates the nearest Cargo package owning one repository-relative Rust path.
fn rust_crate_root(
    repository_root: &Path,
    path: &str,
    has_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let absolute = repository_root.join(path);
    for ancestor in absolute.ancestors().skip(1) {
        if has_file(&ancestor.join("Cargo.toml")) {
            return Some(ancestor.to_owned());
        }
        if ancestor == repository_root {
            break;
        }
    }
    if absolute.starts_with(repository_root.join("src")) {
        return Some(repository_root.to_owned());
    }
    None
}

/// Maps one helper's module and exported name to all of its source assertions.
#[derive(Clone)]
struct HelperTarget {
    target: RustTarget,
    module: Vec<String>,
    name: String,
    assertion_indexes: Vec<usize>,
}

/// Separates crate targets whose `crate::` namespace is not shared.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum RustTarget {
    Library,
    MainBinary,
    NamedBinary(String),
    Integration(String),
    Example(String),
    Isolated(String),
}

/// Retains the exact lexical module and span of one helper definition.
struct HelperDefinition {
    module: Vec<String>,
    name: String,
    start_line: usize,
    end_line: usize,
}

/// Adds unambiguous imported or qualified callers within one Cargo package.
fn resolve_crate_callers(
    repository_root: &Path,
    crate_root: &Path,
    paths: &[String],
    tests: &[TestCase],
    assertions: &mut [AssertionSite],
    read: &dyn Fn(&Path) -> io::Result<Option<Vec<u8>>>,
    has_file: &dyn Fn(&Path) -> bool,
) -> Result<(), AppError> {
    let mut helper_paths = assertions
        .iter()
        .filter(|assertion| assertion.helper_name.is_some())
        .map(|assertion| assertion.path.clone())
        .collect::<Vec<_>>();
    helper_paths.sort();
    helper_paths.dedup();
    let mut helper_definitions: BTreeMap<String, Vec<HelperDefinition>> = BTreeMap::new();
    for path in helper_paths {
        let Some(base_module) = rust_module(crate_root, repository_root, &path) else {
            continue;
        };
        let Some(bytes) = read(&repository_root.join(&path))? else {
            continue;
        };
        let Ok(source) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(file) = parse_file(&source) else {
            continue;
        };
        let mut definitions = Vec::new();
        collect_helper_definitions(&file.items, &base_module, &mut definitions);
        helper_definitions.insert(path, definitions);
    }
    let mut targets: BTreeMap<(RustTarget, Vec<String>, String), Vec<usize>> = BTreeMap::new();
    for (index, assertion) in assertions.iter().enumerate() {
        let Some(target) = rust_target(crate_root, repository_root, &assertion.path, has_file)
        else {
            continue;
        };
        let Some(name) = assertion.helper_name.as_deref() else {
            continue;
        };
        let Some(module) = helper_definitions
            .get(&assertion.path)
            .and_then(|definitions| {
                definitions
                    .iter()
                    .find(|definition| {
                        definition.name == name
                            && definition.start_line == assertion.owner_line.get()
                            && definition.end_line == assertion.owner_end_line
                    })
                    .map(|definition| definition.module.clone())
            })
        else {
            continue;
        };
        targets
            .entry((target, module, name.to_owned()))
            .or_default()
            .push(index);
    }
    if targets.is_empty() {
        return Ok(());
    }
    let helper_targets = targets
        .iter()
        .map(|((target, module, name), assertion_indexes)| HelperTarget {
            target: target.clone(),
            module: module.clone(),
            name: name.clone(),
            assertion_indexes: assertion_indexes.clone(),
        })
        .collect::<Vec<_>>();

    let mut exports: BTreeMap<(RustTarget, String), Vec<usize>> = BTreeMap::new();
    let crate_source = crate_root.join("src/lib.rs");
    if has_file(&crate_source)
        && let Some(bytes) = read(&crate_source)?
        && let Ok(source) = String::from_utf8(bytes)
        && let Ok(file) = parse_file(&source)
    {
        collect_crate_exports(&file, &RustTarget::Library, &helper_targets, &mut exports);
    }

    for relative in paths {
        if !relative.ends_with(".rs") {
            continue;
        }
        let path = repository_root.join(relative);
        let Some(bytes) = read(&path)? else {
            continue;
        };
        let Ok(source) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(file) = parse_file(&source) else {
            continue;
        };
        let lines = source.lines().collect::<Vec<_>>();
        let Some(target) = rust_target(crate_root, repository_root, relative, has_file) else {
            continue;
        };
        let mut collector = ImportedCallerCollector {
            path: relative,
            lines: &lines,
            tests,
            scopes: Vec::new(),
            target: &target,
            targets: &helper_targets,
            exports: &exports,
            current_test_id: None,
            additions: Vec::new(),
            candidate_additions: Vec::new(),
        };
        collector.visit_file(&file);
        for (index, evidence) in collector.additions {
            let Some(assertion) = assertions.get_mut(index) else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Caller resolver references unknown assertion index {index}"),
                ));
            };
            if !assertion.calling_test_ids.contains(&evidence.test_id) {
                assertion.calling_test_ids.push(evidence.test_id.clone());
            }
            assertion.caller_evidence.push(evidence);
        }
        for (index, evidence) in collector.candidate_additions {
            let Some(assertion) = assertions.get_mut(index) else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Caller resolver references unknown assertion index {index}"),
                ));
            };
            assertion.unresolved_caller_candidates.push(evidence);
        }
    }
    for assertion in assertions {
        assertion.calling_test_ids.sort();
        assertion.calling_test_ids.dedup();
        assertion.caller_evidence.sort_by(|left, right| {
            (
                left.test_id.as_str(),
                left.kind.as_str(),
                left.path.as_str(),
                left.line,
                left.column,
            )
                .cmp(&(
                    right.test_id.as_str(),
                    right.kind.as_str(),
                    right.path.as_str(),
                    right.line,
                    right.column,
                ))
        });
        assertion.caller_evidence.dedup_by(|left, right| {
            left.test_id == right.test_id
                && left.kind == right.kind
                && left.path == right.path
                && left.line == right.line
                && left.column == right.column
        });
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
    Ok(())
}

/// Identifies one Rust target namespace from a repository-relative path.
fn rust_target(
    crate_root: &Path,
    repository_root: &Path,
    relative: &str,
    has_file: &dyn Fn(&Path) -> bool,
) -> Option<RustTarget> {
    let relative = repository_root
        .join(relative)
        .strip_prefix(crate_root)
        .ok()?
        .to_path_buf();
    let components = relative
        .iter()
        .map(|component| component.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    match components.as_slice() {
        [root, name, first, ..] if root == "src" && name == "bin" => {
            Some(RustTarget::NamedBinary(target_stem(first)))
        }
        [root, first, ..] if root == "tests" => Some(RustTarget::Integration(target_stem(first))),
        [root, first, ..] if root == "examples" => Some(RustTarget::Example(target_stem(first))),
        [root, ..] if root == "src" && relative.ends_with("src/main.rs") => {
            Some(RustTarget::MainBinary)
        }
        [root, ..] if root == "src" => {
            let has_library = has_file(&crate_root.join("src/lib.rs"));
            let has_main = has_file(&crate_root.join("src/main.rs"));
            match (has_library, has_main) {
                (true, false) => Some(RustTarget::Library),
                (false, true) => Some(RustTarget::MainBinary),
                _ => Some(RustTarget::Isolated(
                    relative.to_string_lossy().replace('\\', "/"),
                )),
            }
        }
        _ => None,
    }
}

/// Normalizes one top-level target component without assuming a file suffix.
fn target_stem(component: &str) -> String {
    Path::new(component).file_stem().map_or_else(
        || component.to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// Collects function identities while retaining every inline module boundary.
fn collect_helper_definitions(
    items: &[Item],
    module: &[String],
    definitions: &mut Vec<HelperDefinition>,
) {
    for item in items {
        match item {
            Item::Fn(function) => definitions.push(HelperDefinition {
                module: module.to_vec(),
                name: function.sig.ident.to_string(),
                start_line: function
                    .attrs
                    .iter()
                    .map(|attribute| attribute.span().start().line)
                    .chain(std::iter::once(function.sig.ident.span().start().line))
                    .min()
                    .unwrap_or_else(|| function.sig.ident.span().start().line),
                end_line: function.block.span().end().line,
            }),
            Item::Mod(item_module) => {
                if let Some((_, nested)) = &item_module.content {
                    let mut nested_module = module.to_vec();
                    nested_module.push(item_module.ident.to_string());
                    collect_helper_definitions(nested, &nested_module, definitions);
                }
            }
            _ => {}
        }
    }
}

/// Converts a `src`-rooted Rust filename into its declared module path.
fn rust_module(crate_root: &Path, repository_root: &Path, relative: &str) -> Option<Vec<String>> {
    let absolute = repository_root.join(relative);
    let relative = absolute.strip_prefix(crate_root.join("src")).ok()?;
    let mut components = relative
        .with_extension("")
        .iter()
        .map(|component| component.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if components.last().is_some_and(|name| name == "mod") {
        _ = components.pop();
    }
    if components.first().is_some_and(|name| name == "lib")
        || components.first().is_some_and(|name| name == "main")
    {
        return Some(Vec::new());
    }
    Some(components)
}

/// Represents one exact import target from a crate-qualified use declaration.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ImportedSymbol {
    Root(String),
    Module(Vec<String>, String),
}

/// Retains imports and value bindings that participate in lexical name resolution.
#[derive(Default)]
struct ResolutionScope {
    imports: BTreeMap<String, Option<ImportedSymbol>>,
    bindings: BTreeSet<String>,
}

/// Retains only unambiguous crate imports and item bindings visible in one item scope.
fn resolution_scope(items: &[Item]) -> ResolutionScope {
    let mut scope = ResolutionScope::default();
    for item in items {
        if let Item::Use(import) = item {
            record_import(import, &mut scope.imports);
        }
        if let Some(name) = item_binding_name(item) {
            scope.bindings.insert(name);
        }
    }
    scope
}

/// Retains imports and item bindings from one block without leaking them outward.
fn block_scope(block: &Block) -> ResolutionScope {
    let mut scope = ResolutionScope::default();
    for statement in &block.stmts {
        let Stmt::Item(item) = statement else {
            continue;
        };
        if let Item::Use(import) = item {
            record_import(import, &mut scope.imports);
        }
        if let Some(name) = item_binding_name(item) {
            scope.bindings.insert(name);
        }
    }
    scope
}

/// Names every item that can bind the value namespace used by a bare call.
fn item_binding_name(item: &Item) -> Option<String> {
    match item {
        Item::Const(item) => Some(item.ident.to_string()),
        Item::Fn(item) => Some(item.sig.ident.to_string()),
        Item::Static(item) => Some(item.ident.to_string()),
        Item::Struct(item) if matches!(item.fields, syn::Fields::Unnamed(_)) => {
            Some(item.ident.to_string())
        }
        _ => None,
    }
}

/// Collects lexical pattern names without assigning them a semantic type.
fn pattern_bindings(pattern: &Pat, bindings: &mut BTreeSet<String>) {
    struct PatternCollector<'a>(&'a mut BTreeSet<String>);

    impl<'ast> Visit<'ast> for PatternCollector<'_> {
        fn visit_pat_ident(&mut self, i: &'ast syn::PatIdent) {
            self.0.insert(i.ident.to_string());
            visit::visit_pat_ident(self, i);
        }
    }

    PatternCollector(bindings).visit_pat(pattern);
}

/// Collects conditional `let` bindings that are visible inside a guarded body.
fn collect_let_pattern_bindings(expression: &Expr, bindings: &mut BTreeSet<String>) {
    match expression {
        Expr::Let(expression) => pattern_bindings(&expression.pat, bindings),
        Expr::Binary(expression) if matches!(expression.op, syn::BinOp::And(_)) => {
            collect_let_pattern_bindings(&expression.left, bindings);
            collect_let_pattern_bindings(&expression.right, bindings);
        }
        Expr::Group(expression) => collect_let_pattern_bindings(&expression.expr, bindings),
        Expr::Paren(expression) => collect_let_pattern_bindings(&expression.expr, bindings),
        _ => {}
    }
}

/// Records one explicit crate import and marks conflicting aliases ambiguous.
fn record_import(import: &ItemUse, imports: &mut BTreeMap<String, Option<ImportedSymbol>>) {
    for (segments, local) in use_routes(&import.tree, &[]) {
        if !segments.first().is_some_and(|segment| segment == "crate") {
            continue;
        }
        let Some(route) = segments.get(1..) else {
            continue;
        };
        let target = match route {
            [name] => ImportedSymbol::Root(name.clone()),
            [module @ .., name] if !module.is_empty() => {
                ImportedSymbol::Module(module.to_vec(), name.clone())
            }
            _ => continue,
        };
        match imports.entry(local) {
            Entry::Vacant(entry) => {
                entry.insert(Some(target));
            }
            Entry::Occupied(mut entry) => {
                if entry
                    .get()
                    .as_ref()
                    .is_some_and(|existing| existing != &target)
                {
                    entry.insert(None);
                }
            }
        }
    }
}

/// Flattens use declarations while retaining alias and crate path information.
fn use_routes(tree: &UseTree, parent: &[String]) -> Vec<(Vec<String>, String)> {
    match tree {
        UseTree::Path(path) => {
            let mut segments = parent.to_vec();
            segments.push(path.ident.to_string());
            use_routes(&path.tree, &segments)
        }
        UseTree::Name(name) => {
            let ident = name.ident.to_string();
            let mut segments = parent.to_vec();
            segments.push(ident.clone());
            vec![(segments, ident)]
        }
        UseTree::Rename(rename) => {
            let mut segments = parent.to_vec();
            segments.push(rename.ident.to_string());
            vec![(segments, rename.rename.to_string())]
        }
        UseTree::Group(group) => group
            .items
            .iter()
            .flat_map(|item| use_routes(item, parent))
            .collect(),
        UseTree::Glob(_) => {
            let mut segments = parent.to_vec();
            segments.push("*".to_owned());
            vec![(segments, "*".to_owned())]
        }
    }
}

/// Records helper names exported from one package root.
fn collect_crate_exports(
    file: &syn::File,
    target: &RustTarget,
    helpers: &[HelperTarget],
    exports: &mut BTreeMap<(RustTarget, String), Vec<usize>>,
) {
    for item in &file.items {
        let Item::Use(import) = item else {
            continue;
        };
        if matches!(import.vis, Visibility::Inherited) {
            continue;
        }
        for (segments, local) in use_routes(&import.tree, &[]) {
            let segments = if segments.first().is_some_and(|first| first == "crate") {
                segments.get(1..).unwrap_or_default().to_vec()
            } else {
                segments
            };
            match segments.as_slice() {
                [module @ .., wildcard] if wildcard == "*" && !module.is_empty() => {
                    for (helper_index, helper) in helpers
                        .iter()
                        .enumerate()
                        .filter(|(_, helper)| helper.target == *target && helper.module == module)
                    {
                        exports
                            .entry((target.clone(), helper.name.clone()))
                            .or_default()
                            .push(helper_index);
                    }
                }
                [module @ .., name] if !module.is_empty() => {
                    for (helper_index, _helper) in
                        helpers.iter().enumerate().filter(|(_, helper)| {
                            helper.target == *target
                                && helper.module == module
                                && helper.name == *name
                        })
                    {
                        exports
                            .entry((target.clone(), local.clone()))
                            .or_default()
                            .push(helper_index);
                    }
                }
                _ => {}
            }
        }
    }
    for indexes in exports.values_mut() {
        indexes.sort_unstable();
        indexes.dedup();
    }
}

/// Resolves registered test calls only from explicit crate imports or paths.
struct ImportedCallerCollector<'a> {
    path: &'a str,
    lines: &'a [&'a str],
    tests: &'a [TestCase],
    scopes: Vec<ResolutionScope>,
    target: &'a RustTarget,
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<(RustTarget, String), Vec<usize>>,
    current_test_id: Option<&'a str>,
    additions: Vec<(usize, CallerEvidence)>,
    candidate_additions: Vec<(usize, CallerEvidence)>,
}

impl<'ast> Visit<'ast> for ImportedCallerCollector<'ast> {
    fn visit_file(&mut self, i: &'ast syn::File) {
        self.scopes.push(resolution_scope(&i.items));
        visit::visit_file(self, i);
        _ = self.scopes.pop();
    }

    fn visit_item_mod(&mut self, i: &'ast ItemMod) {
        if let Some((_, items)) = &i.content {
            self.scopes.push(resolution_scope(items));
            for item in items {
                self.visit_item(item);
            }
            _ = self.scopes.pop();
        }
    }

    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        let previous = self.current_test_id;
        let test = previous.is_none().then(|| {
            self.tests.iter().find(|test| {
                test.path == self.path
                    && i.sig.ident == test.name
                    && test.line.get() <= i.sig.ident.span().start().line
                    && i.block.span().end().line <= test.end_line
            })
        });
        let test = test.flatten();
        self.current_test_id = test.map(|test| test.id.as_str());
        let mut parameters = ResolutionScope::default();
        for input in &i.sig.inputs {
            if let syn::FnArg::Typed(input) = input {
                pattern_bindings(&input.pat, &mut parameters.bindings);
            }
        }
        self.scopes.push(parameters);
        visit::visit_item_fn(self, i);
        _ = self.scopes.pop();
        self.current_test_id = previous;
    }

    fn visit_block(&mut self, i: &'ast Block) {
        self.scopes.push(block_scope(i));
        visit::visit_block(self, i);
        _ = self.scopes.pop();
    }

    fn visit_local(&mut self, i: &'ast Local) {
        visit::visit_local(self, i);
        if let Some(scope) = self.scopes.last_mut() {
            pattern_bindings(&i.pat, &mut scope.bindings);
        }
    }

    fn visit_expr_closure(&mut self, i: &'ast ExprClosure) {
        let mut parameters = ResolutionScope::default();
        for input in &i.inputs {
            pattern_bindings(input, &mut parameters.bindings);
        }
        self.scopes.push(parameters);
        visit::visit_expr_closure(self, i);
        _ = self.scopes.pop();
    }

    fn visit_expr_for_loop(&mut self, i: &'ast ExprForLoop) {
        self.visit_expr(&i.expr);
        let mut pattern = ResolutionScope::default();
        pattern_bindings(&i.pat, &mut pattern.bindings);
        self.scopes.push(pattern);
        visit::visit_block(self, &i.body);
        _ = self.scopes.pop();
    }

    fn visit_expr_if(&mut self, i: &'ast ExprIf) {
        self.visit_expr(&i.cond);
        let mut pattern = ResolutionScope::default();
        collect_let_pattern_bindings(&i.cond, &mut pattern.bindings);
        self.scopes.push(pattern);
        visit::visit_block(self, &i.then_branch);
        _ = self.scopes.pop();
        if let Some((_, expression)) = &i.else_branch {
            self.visit_expr(expression);
        }
    }

    fn visit_expr_while(&mut self, i: &'ast ExprWhile) {
        self.visit_expr(&i.cond);
        let mut pattern = ResolutionScope::default();
        collect_let_pattern_bindings(&i.cond, &mut pattern.bindings);
        self.scopes.push(pattern);
        visit::visit_block(self, &i.body);
        _ = self.scopes.pop();
    }

    fn visit_arm(&mut self, i: &'ast Arm) {
        let mut pattern = ResolutionScope::default();
        pattern_bindings(&i.pat, &mut pattern.bindings);
        self.scopes.push(pattern);
        visit::visit_arm(self, i);
        _ = self.scopes.pop();
    }

    fn visit_expr_call(&mut self, i: &'ast ExprCall) {
        let resolved = if let (Some(test_id), Expr::Path(path)) =
            (self.current_test_id, i.func.as_ref())
            && let Some((indexes, kind)) =
                resolve_imported_call(&self.scopes, self.target, self.targets, self.exports, path)
        {
            let evidence = caller_evidence(self.path, self.lines, test_id, i.span(), kind, i);
            for &index in indexes {
                self.additions.push((index, evidence.clone()));
            }
            true
        } else {
            false
        };
        if !resolved {
            self.visit_expr(&i.func);
        }
        for argument in &i.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_path(&mut self, i: &'ast ExprPath) {
        if let (Some(test_id), Some((indexes, _))) = (
            self.current_test_id,
            resolve_imported_call(&self.scopes, self.target, self.targets, self.exports, i),
        ) {
            let evidence = CallerEvidence {
                kind: "unresolvedCandidate".to_owned(),
                test_id: test_id.to_owned(),
                path: self.path.to_owned(),
                line: parser_line(i.span().start().line),
                end_line: i.span().end().line,
                column: NonZeroUsize::MIN.saturating_add(
                    source_line(self.lines, i.span().start().line)
                        .map_or(0, |text| byte_column(text, i.span().start())),
                ),
                expression: source_slice(self.lines, i.span().start(), i.span().end()),
            };
            for &index in indexes {
                self.candidate_additions.push((index, evidence.clone()));
            }
        }
        visit::visit_expr_path(self, i);
    }
}

/// Resolves one imported or qualified call without borrowing mutable visitor state.
fn resolve_imported_call<'a>(
    scopes: &[ResolutionScope],
    caller_target: &RustTarget,
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<(RustTarget, String), Vec<usize>>,
    path: &ExprPath,
) -> Option<(&'a [usize], &'static str)> {
    if path.qself.is_some() {
        return None;
    }
    let names = path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>();
    if names.first().is_some_and(|name| name == "crate") {
        return resolve_segments(
            targets,
            exports,
            caller_target,
            names.get(1..).unwrap_or_default(),
            "nativeQualified",
        );
    }
    if names.len() == 1 {
        let local = names.first()?;
        let target = scopes.iter().rev().find_map(|scope| {
            if scope.bindings.contains(local) {
                return Some(None);
            }
            scope.imports.get(local).map(|imported| imported.as_ref())
        })?;
        let target = target?;
        return resolve_imported(targets, exports, caller_target, target, "nativeImport");
    }
    None
}

/// Resolves an explicit imported alias without accepting broad globs.
fn resolve_imported<'a>(
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<(RustTarget, String), Vec<usize>>,
    caller_target: &RustTarget,
    imported: &ImportedSymbol,
    kind: &'static str,
) -> Option<(&'a [usize], &'static str)> {
    match imported {
        ImportedSymbol::Root(name) => resolve_root_symbol(targets, exports, caller_target, name)
            .map(|indexes| (indexes, kind)),
        ImportedSymbol::Module(module, name) => {
            unique_helper_indexes(targets.iter().filter(|target| {
                target.target == *caller_target && target.module == *module && target.name == *name
            }))
            .map(|indexes| (indexes, kind))
        }
    }
}

/// Resolves crate-qualified symbols through module identity or root exports.
fn resolve_segments<'a>(
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<(RustTarget, String), Vec<usize>>,
    caller_target: &RustTarget,
    segments: &[String],
    kind: &'static str,
) -> Option<(&'a [usize], &'static str)> {
    match segments {
        [name] => resolve_root_symbol(targets, exports, caller_target, name)
            .map(|indexes| (indexes, kind)),
        [module @ .., name] if !module.is_empty() => {
            unique_helper_indexes(targets.iter().filter(|target| {
                target.target == *caller_target && target.module == module && target.name == *name
            }))
            .map(|indexes| (indexes, kind))
        }
        _ => None,
    }
}

/// Resolves a crate-root definition or export only when it identifies one helper.
fn resolve_root_symbol<'a>(
    targets: &'a [HelperTarget],
    exports: &BTreeMap<(RustTarget, String), Vec<usize>>,
    caller_target: &RustTarget,
    name: &str,
) -> Option<&'a [usize]> {
    let mut indexes = exports
        .get(&(caller_target.clone(), name.to_owned()))
        .into_iter()
        .flatten()
        .copied()
        .chain(
            targets
                .iter()
                .enumerate()
                .filter(|(_, target)| {
                    target.target == *caller_target
                        && target.module.is_empty()
                        && target.name == name
                })
                .map(|(index, _)| index),
        )
        .collect::<BTreeSet<_>>()
        .into_iter();
    let target = indexes.next()?;
    if indexes.next().is_some() {
        return None;
    }
    Some(targets.get(target)?.assertion_indexes.as_slice())
}

/// Collapses multiple assertion sites from one helper, rejecting ambiguous names.
fn unique_helper_indexes<'a>(
    targets: impl Iterator<Item = &'a HelperTarget>,
) -> Option<&'a [usize]> {
    let mut targets = targets;
    let target = targets.next()?;
    if targets.next().is_some() {
        return None;
    }
    Some(target.assertion_indexes.as_slice())
}

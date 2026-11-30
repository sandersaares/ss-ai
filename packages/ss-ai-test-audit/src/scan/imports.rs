//! Imported and qualified Rust helper-call attribution.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use ss_ai_runtime::fail;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Block, Expr, ExprCall, ExprPath, Item, ItemFn, ItemMod, ItemUse, Stmt, UseTree, Visibility,
    parse_file,
};

use crate::model::{AssertionSite, CallerEvidence, TestCase};

use super::inventory::read_source;
use super::rust::{byte_column, caller_evidence, parser_line, source_line, source_slice};

/// Resolves explicit crate imports and qualified calls across Rust source files.
pub(super) fn resolve_imported_callers(
    repository_root: &Path,
    tests: &[TestCase],
    assertions: &mut [AssertionSite],
) -> Result<(), AppError> {
    let mut crates: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for path in tests.iter().map(|test| &test.path).chain(
        assertions
            .iter()
            .filter(|assertion| assertion.helper_name.is_some())
            .map(|assertion| &assertion.path),
    ) {
        if let Some(root) = rust_crate_root(repository_root, path) {
            crates.entry(root).or_default().push(path.clone());
        }
    }
    for (crate_root, mut paths) in crates {
        paths.sort();
        paths.dedup();
        resolve_crate_callers(repository_root, &crate_root, &paths, tests, assertions)?;
    }
    Ok(())
}

/// Locates the nearest Cargo package owning one repository-relative Rust path.
fn rust_crate_root(repository_root: &Path, path: &str) -> Option<PathBuf> {
    let absolute = repository_root.join(path);
    for ancestor in absolute.ancestors().skip(1) {
        if ancestor.join("Cargo.toml").is_file() {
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
    module: Vec<String>,
    name: String,
    assertion_indexes: Vec<usize>,
}

/// Adds unambiguous imported or qualified callers within one Cargo package.
fn resolve_crate_callers(
    repository_root: &Path,
    crate_root: &Path,
    paths: &[String],
    tests: &[TestCase],
    assertions: &mut [AssertionSite],
) -> Result<(), AppError> {
    let mut targets: BTreeMap<(Vec<String>, String), Vec<usize>> = BTreeMap::new();
    for (index, assertion) in assertions.iter().enumerate() {
        let Some(name) = assertion.helper_name.as_deref() else {
            continue;
        };
        let Some(module) = rust_module(crate_root, repository_root, &assertion.path) else {
            continue;
        };
        targets
            .entry((module, name.to_owned()))
            .or_default()
            .push(index);
    }
    if targets.is_empty() {
        return Ok(());
    }
    let helper_targets = targets
        .iter()
        .map(|((module, name), assertion_indexes)| HelperTarget {
            module: module.clone(),
            name: name.clone(),
            assertion_indexes: assertion_indexes.clone(),
        })
        .collect::<Vec<_>>();

    let mut exports: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let crate_source = crate_root.join("src/lib.rs");
    if let (true, Some(bytes)) = (crate_source.is_file(), read_source(&crate_source)?)
        && let Ok(source) = String::from_utf8(bytes)
        && let Ok(file) = parse_file(&source)
    {
        collect_crate_exports(&file, &helper_targets, &mut exports);
    }

    for relative in paths {
        if !relative.ends_with(".rs") {
            continue;
        }
        let path = repository_root.join(relative);
        let Some(bytes) = read_source(&path)? else {
            continue;
        };
        let Ok(source) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(file) = parse_file(&source) else {
            continue;
        };
        let lines = source.lines().collect::<Vec<_>>();
        let mut collector = ImportedCallerCollector {
            path: relative,
            lines: &lines,
            tests,
            imports: Vec::new(),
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
                    "invalidState",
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
                    "invalidState",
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

/// Retains only unambiguous crate imports directly visible in one item scope.
fn scope_imports(items: &[Item]) -> BTreeMap<String, Option<ImportedSymbol>> {
    let mut imports = BTreeMap::new();
    for item in items {
        if let Item::Use(import) = item {
            record_import(import, &mut imports);
        }
    }
    imports
}

/// Retains function-local crate imports without applying them outside the body.
fn scope_imports_from_block(block: &Block) -> BTreeMap<String, Option<ImportedSymbol>> {
    let mut imports = BTreeMap::new();
    for statement in &block.stmts {
        if let Stmt::Item(Item::Use(import)) = statement {
            record_import(import, &mut imports);
        }
    }
    imports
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
    helpers: &[HelperTarget],
    exports: &mut BTreeMap<String, Vec<usize>>,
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
                        .filter(|(_, helper)| helper.module == module)
                    {
                        exports
                            .entry(helper.name.clone())
                            .or_default()
                            .push(helper_index);
                    }
                }
                [module @ .., name] if !module.is_empty() => {
                    for (helper_index, _helper) in helpers
                        .iter()
                        .enumerate()
                        .filter(|(_, helper)| helper.module == module && helper.name == *name)
                    {
                        exports.entry(local.clone()).or_default().push(helper_index);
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
    imports: Vec<BTreeMap<String, Option<ImportedSymbol>>>,
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<String, Vec<usize>>,
    current_test_id: Option<&'a str>,
    additions: Vec<(usize, CallerEvidence)>,
    candidate_additions: Vec<(usize, CallerEvidence)>,
}

impl<'ast> Visit<'ast> for ImportedCallerCollector<'ast> {
    fn visit_file(&mut self, i: &'ast syn::File) {
        self.imports.push(scope_imports(&i.items));
        visit::visit_file(self, i);
        _ = self.imports.pop();
    }

    fn visit_item_mod(&mut self, i: &'ast ItemMod) {
        if let Some((_, items)) = &i.content {
            self.imports.push(scope_imports(items));
            for item in items {
                self.visit_item(item);
            }
            _ = self.imports.pop();
        }
    }

    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        let test = self.tests.iter().find(|test| {
            test.path == self.path
                && i.sig.ident == test.name
                && test.line.get() <= i.sig.ident.span().start().line
                && i.block.span().end().line <= test.end_line
        });
        let previous = self.current_test_id;
        if let Some(test) = test {
            self.current_test_id = Some(&test.id);
        }
        self.imports.push(scope_imports_from_block(&i.block));
        visit::visit_item_fn(self, i);
        _ = self.imports.pop();
        self.current_test_id = previous;
    }

    fn visit_expr_call(&mut self, i: &'ast ExprCall) {
        let resolved = if let (Some(test_id), Expr::Path(path)) =
            (self.current_test_id, i.func.as_ref())
            && let Some((indexes, kind)) =
                resolve_imported_call(&self.imports, self.targets, self.exports, path)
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
            resolve_imported_call(&self.imports, self.targets, self.exports, i),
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
    imports: &[BTreeMap<String, Option<ImportedSymbol>>],
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<String, Vec<usize>>,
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
            names.get(1..).unwrap_or_default(),
            "nativeQualified",
        );
    }
    if names.len() == 1 {
        let local = names.first()?;
        let target = imports
            .iter()
            .rev()
            .take(2)
            .find_map(|scope| scope.get(local))
            .and_then(Option::as_ref)?;
        return resolve_imported(targets, exports, target, "nativeImport");
    }
    None
}

/// Resolves an explicit imported alias without accepting broad globs.
fn resolve_imported<'a>(
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<String, Vec<usize>>,
    imported: &ImportedSymbol,
    kind: &'static str,
) -> Option<(&'a [usize], &'static str)> {
    match imported {
        ImportedSymbol::Root(name) => {
            resolve_export(targets, exports, name).map(|indexes| (indexes, kind))
        }
        ImportedSymbol::Module(module, name) => unique_helper_indexes(
            targets
                .iter()
                .filter(|target| target.module == *module && target.name == *name),
        )
        .map(|indexes| (indexes, kind)),
    }
}

/// Resolves crate-qualified symbols through module identity or root exports.
fn resolve_segments<'a>(
    targets: &'a [HelperTarget],
    exports: &'a BTreeMap<String, Vec<usize>>,
    segments: &[String],
    kind: &'static str,
) -> Option<(&'a [usize], &'static str)> {
    match segments {
        [name] => resolve_export(targets, exports, name).map(|indexes| (indexes, kind)),
        [module @ .., name] if !module.is_empty() => unique_helper_indexes(
            targets
                .iter()
                .filter(|target| target.module == module && target.name == *name),
        )
        .map(|indexes| (indexes, kind)),
        _ => None,
    }
}

/// Resolves a crate export only when it names one helper definition.
fn resolve_export<'a>(
    targets: &'a [HelperTarget],
    exports: &BTreeMap<String, Vec<usize>>,
    name: &str,
) -> Option<&'a [usize]> {
    let mut indexes = exports.get(name)?.iter().copied();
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

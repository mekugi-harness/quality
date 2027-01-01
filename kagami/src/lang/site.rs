//! Syntactic role of a resolved use. Only inspect the requested line in
//! the original tree: a spelling in a comment is not an additional edge.
use super::{IdentifierLookup, ParseControl, node_text, ts_js};
use crate::model::{EdgeKind, FileExtract, Language, RawRef, Span, Symbol, SymbolKind};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Use {
    Call,
    Callback,
    Registration(String),
    Lookup,
    Reference,
}

// Keep the source binding for aliases and homonyms on one line. Script
// references instead carry the imported name and module.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Binding {
    Local {
        alias: Option<String>,
        qualifier: Option<String>,
    },
    Module(String),
}

/// Only retain full receiver text for names which need disambiguation.
/// A receiver can itself be a large expression.
pub(crate) fn repeated_names(ext: &FileExtract) -> FxHashSet<(u32, &str)> {
    let mut repeated = FxHashSet::default();
    if matches!(ext.lang, Language::Rust | Language::Go) {
        let mut seen = FxHashSet::default();
        for r in &ext.refs {
            let key = (r.line as u32, r.target_name.as_str());
            if r.kind == EdgeKind::Calls && !seen.insert(key) {
                repeated.insert(key);
            }
        }
    }
    repeated
}

impl Binding {
    pub fn for_call(lang: Language, r: &RawRef, target: &Symbol, repeated: bool) -> Option<Self> {
        match lang {
            Language::Rust | Language::Go => {
                let alias = (lang == Language::Rust
                    && r.target_name != target.name
                    && r.target_name != target.qualified_name)
                    .then(|| r.target_name.clone());
                (alias.is_some() || repeated).then(|| Self::Local {
                    alias,
                    qualifier: r.qualifier.clone(),
                })
            }
            Language::TypeScript | Language::JavaScript | Language::Svelte => {
                r.qualifier.clone().map(Self::Module)
            }
            _ => None,
        }
    }
}

pub(crate) struct SiteLookup {
    syntax: IdentifierLookup,
    imports: ts_js::TsImports,
}

impl SiteLookup {
    pub fn parse(owner: &Symbol, src: String) -> Option<Self> {
        let syntax = IdentifierLookup::parse(&owner.file, src, ParseControl::default())?;
        let imports = if matches!(
            owner.lang,
            Language::TypeScript | Language::JavaScript | Language::Svelte
        ) {
            ts_js::collect_ts_imports(syntax.tree.root_node(), &syntax.src, &owner.file)
        } else {
            Default::default()
        };
        Some(Self { syntax, imports })
    }

    /// Pair the encoded parameter with the decoded result. An options
    /// parameter or a type mentioned in both bodies isn't a payload.
    pub fn signature_type(&self, owner: &Symbol, ty: &Symbol, result: bool) -> bool {
        self.syntax
            .exact_nodes(&ty.name, owner.span)
            .any(|mut node| {
                if node.kind() != "type_identifier" {
                    return false;
                }
                while let Some(parent) = node.parent() {
                    if let Some(params) = parent.child_by_field_name("parameters") {
                        let position = if result {
                            parent
                                .child_by_field_name("result")
                                .or_else(|| parent.child_by_field_name("return_type"))
                        } else {
                            Some(params)
                        };
                        return position == Some(node)
                            && parent.child_by_field_name("name").is_some_and(|name| {
                                node_text(name, &self.syntax.src) == owner.name
                            });
                    }
                    node = parent;
                }
                false
            })
    }

    /// Count ordinary receiver arguments, not type parameters. A method
    /// declaration and its calls can both carry conditional parameters.
    pub fn rust_method_arity(&self, target: &Symbol) -> Option<usize> {
        let mut methods = self
            .syntax
            .exact_nodes(&target.name, target.span)
            .filter_map(|n| {
                let item = n.parent()?;
                (item.kind() == "function_item"
                    && item.child_by_field_name("name") == Some(n)
                    && item.start_position().row + 1 == target.span.start_line)
                    .then_some(item)
            });
        let params = methods.next()?.child_by_field_name("parameters")?;
        if methods.next().is_some() || params.named_child(0)?.kind() != "self_parameter" {
            return None;
        }
        rust_count(params)?.checked_sub(1)
    }

    /// Sites are recorded to a line, not a column. Reject a guess only if
    /// every plausible call on this line contradicts the known signature.
    pub fn excludes_rust_call(&self, name: &str, line: usize, arity: usize) -> bool {
        let span = Span {
            start_line: line,
            end_line: line,
        };
        let mut mismatch = false;
        for n in self.syntax.exact_nodes(name, span) {
            let Some(field) = n.parent() else { continue };
            if field.kind() == "token_tree" {
                // Token trees do not identify argument boundaries (e.g.
                // closure parameters). An empty list is unambiguous.
                if arity > 0
                    && n.prev_sibling().is_some_and(|p| p.kind() == ".")
                    && macro_arguments(n, &self.syntax.src)
                        .is_some_and(|args| args.child_count() == 2)
                {
                    mismatch = true;
                    continue;
                }
                return false;
            }
            if field.kind() == "scoped_identifier" {
                return false;
            }
            if field.kind() != "field_expression" || field.child_by_field_name("field") != Some(n) {
                continue;
            }
            let Some(mut call) = field.parent() else {
                return false;
            };
            if call.kind() == "generic_function" {
                let Some(parent) = call.parent() else {
                    return false;
                };
                call = parent;
            }
            if call.kind() != "call_expression"
                || call
                    .child_by_field_name("arguments")
                    .and_then(rust_count)
                    .is_none_or(|n| n == arity)
            {
                return false;
            }
            mismatch = true;
        }
        mismatch
    }

    pub fn uses(
        &self,
        owner: &Symbol,
        target: &Symbol,
        line: usize,
        bindings: &[Binding],
    ) -> Vec<Use> {
        let mut roles = Vec::new();
        let spelling = if target.name == "<default>" {
            "default"
        } else {
            &target.name
        };
        if bindings.is_empty() {
            self.syntax
                .roles(target, line, spelling, &mut roles, |_| true);
        }
        for binding in bindings {
            match binding {
                Binding::Local { alias, qualifier } => {
                    self.syntax.roles(
                        target,
                        line,
                        alias.as_deref().unwrap_or(spelling),
                        &mut roles,
                        |node| {
                            matches_qualifier(node, &self.syntax.src, owner, qualifier.as_deref())
                        },
                    );
                }
                Binding::Module(path) => {
                    let mut named = false;
                    for (local, import) in &self.imports.bindings {
                        if import.target_name == target.name
                            && import.resolved_file.as_ref() == Some(path)
                        {
                            named = true;
                            self.syntax.roles(target, line, local, &mut roles, |node| {
                                script_object(node).is_none()
                            });
                        }
                    }
                    let namespace = self.imports.namespaces.values().any(|p| p == path);
                    self.syntax
                        .roles(target, line, spelling, &mut roles, |node| {
                            let Some(obj) = script_object(node) else {
                                return !named && !namespace;
                            };
                            let src = &self.syntax.src;
                            if let Some(module) = self.imports.namespaces.get(node_text(obj, src)) {
                                return module == path;
                            }
                            if let Some(module) = ts_js::awaited_import(obj, src).and_then(|spec| {
                                ts_js::resolve_ts_import_qualifier(&owner.file, &spec)
                            }) {
                                return module == *path;
                            }
                            !named && !namespace
                        });
                }
            }
        }
        roles.sort();
        roles.dedup();
        roles
    }
}

fn script_object(node: Node<'_>) -> Option<Node<'_>> {
    let key = if matches!(node.kind(), "string_fragment" | "string_content") {
        node.parent()?
    } else {
        node
    };
    let access = key.parent()?;
    let property = access
        .child_by_field_name("property")
        .or_else(|| access.child_by_field_name("index"))?;
    if property != key {
        return None;
    }
    access
        .child_by_field_name("object")
        .map(ts_js::unwrap_ts_expr)
}

fn matches_qualifier(node: Node<'_>, src: &str, owner: &Symbol, expected: Option<&str>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() == "scoped_identifier" {
        let path = super::rust::strip_balanced_generics(node_text(parent, src));
        let path = path.trim_start_matches("::");
        let scope = path.strip_prefix("self::").unwrap_or(path);
        let qualifier = scope.rsplit_once("::").map(|(path, _)| path);
        return match qualifier {
            Some("Self") => owner.qualified_name.rsplit_once("::").map(|(ty, _)| ty) == expected,
            _ => qualifier == expected,
        };
    }
    let object = match parent.kind() {
        "field_expression" => parent.child_by_field_name("value"),
        "selector_expression" => parent.child_by_field_name("operand"),
        _ => None,
    };
    object.map(|obj| node_text(obj, src)) == expected
}

fn rust_count(list: Node<'_>) -> Option<usize> {
    if list.has_error() {
        return None;
    }
    let mut count = 0;
    for node in list.named_children(&mut list.walk()) {
        if node.kind() == "attribute_item" {
            return None;
        }
        if !node.is_extra() {
            count += 1;
        }
    }
    Some(count)
}

impl IdentifierLookup {
    fn roles(
        &self,
        target: &Symbol,
        line: usize,
        spelling: &str,
        found: &mut Vec<Use>,
        select: impl Fn(Node<'_>) -> bool,
    ) {
        let name = spelling.rsplit([':', '.']).next().unwrap_or_default();
        let span = Span {
            start_line: line,
            end_line: line,
        };
        for mut node in self.exact_nodes(name, span).filter(|&node| select(node)) {
            if matches!(node.kind(), "string_fragment" | "string_content")
                && let Some(literal) = node.parent()
                && let Some(index) = literal.parent()
                && index.kind() == "subscript_expression"
                && index.child_by_field_name("index") == Some(literal)
                && literal.end_byte() - literal.start_byte() == name.len() + 2
            {
                found.push(Use::Lookup);
                continue;
            }
            if !node.kind().ends_with("identifier")
                && !matches!(node.kind(), "name" | "variable_name")
            {
                continue;
            }
            if target.lang == Language::Rust
                && let Some(parent) = node.parent()
            {
                // A call and its arguments can repeat the name on one line:
                // `Item::new(new)`, `x.load(&y.load)`, `key: key(value)`.
                let field = parent.child_by_field_name("field") == Some(node);
                let relevant = match parent.kind() {
                    "field_initializer" if field => false,
                    "field_expression" if field => {
                        target.kind == SymbolKind::Method
                            && parent.parent().is_some_and(|call| {
                                call.child_by_field_name("function") == Some(parent)
                            })
                    }
                    "scoped_identifier" | "token_tree" => true,
                    _ => target.kind != SymbolKind::Method,
                };
                if !relevant {
                    continue;
                }
            }
            while let Some(parent) = node.parent() {
                if matches!(
                    parent.kind(),
                    "member_expression"
                        | "field_expression"
                        | "selector_expression"
                        | "scoped_identifier"
                        | "qualified_name"
                        | "attribute"
                ) && parent.end_byte() == node.end_byte()
                    || matches!(
                        parent.kind(),
                        "generic_function"
                            | "parenthesized_expression"
                            | "reference_expression"
                            | "argument"
                    )
                {
                    node = parent;
                } else {
                    break;
                }
            }
            if let Some(role) = role(node, &self.src, target) {
                found.push(role);
            }
        }
    }
}

fn macro_arguments<'a>(node: Node<'a>, src: &str) -> Option<Node<'a>> {
    node.next_sibling()
        .filter(|n| n.kind() == "token_tree" && node_text(*n, src).starts_with('('))
}

fn role(node: Node<'_>, src: &str, target: &Symbol) -> Option<Use> {
    let parent = node.parent()?;
    if parent.kind().ends_with("_pattern") && parent.child_by_field_name("type") != Some(node) {
        return None;
    }
    if matches!(
        parent.kind(),
        "let_declaration" | "let_condition" | "variable_declarator" | "parameter" | "var_spec"
    ) && (parent.child_by_field_name("pattern") == Some(node)
        || parent.child_by_field_name("name") == Some(node))
        || parent.kind() == "expression_list"
            && parent.parent().is_some_and(|binding| {
                binding.kind() == "short_var_declaration"
                    && binding.child_by_field_name("left") == Some(parent)
            })
    {
        // In `let value = source.value()` only the right side is a use.
        return None;
    }
    if matches!(
        parent.kind(),
        "call_expression"
            | "function_call_expression"
            | "method_call_expression"
            | "member_call_expression"
            | "call"
    ) && (parent.child_by_field_name("function") == Some(node)
        || parent.child_by_field_name("name") == Some(node)
        || parent.named_child(0) == Some(node))
    {
        // e.g. install(&mut registry) and install_plugins(&mut registry).
        // A name prefix alone, without a shared registry, is not a group.
        let name = node_text(node, src).rsplit([':', '.']).next()?;
        if (name == "install"
            || name.starts_with("install_")
            || name == "register"
            || name.starts_with("register_"))
            && let Some(args) = parent.child_by_field_name("arguments")
            && let Some(arg) = args.named_child(0)
            && let Some(binding) = node_text(arg, src).strip_prefix("&mut ")
            && binding.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            return Some(Use::Registration(format!("registry {binding}")));
        }
        return Some(Use::Call);
    }
    if matches!(
        parent.kind(),
        "arguments" | "argument_list" | "value_arguments"
    ) {
        // Passing a constant as an argument is not evidence of a callback.
        if target.lang == Language::Rust && target.kind == SymbolKind::Const {
            return Some(Use::Reference);
        }
        if let Some(function) = parent
            .parent()
            .and_then(|p| p.child_by_field_name("function"))
        {
            let target = node_text(function, src);
            if is_registrar(target) {
                return Some(Use::Registration(target.to_owned()));
            }
        }
        return Some(Use::Callback);
    }
    // Rust macro token trees have no call_expression nodes.
    if parent.kind() == "token_tree" && macro_arguments(node, src).is_some() {
        return Some(Use::Call);
    }
    if parent.child_by_field_name("name") == Some(node)
        && (parent.kind().contains("declaration") || parent.kind().ends_with("_item"))
    {
        return None;
    }
    Some(Use::Reference)
}

pub(super) fn is_registrar(target: &str) -> bool {
    let short = target
        .rsplit(['.', ':'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        short.as_str(),
        "register"
            | "route"
            | "on"
            | "handle"
            | "handlefunc"
            | "add_handler"
            | "add_route"
            | "addeventlistener"
    ) || short.starts_with("register_")
}

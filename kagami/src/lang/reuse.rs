//! Evidence deliberately discarded by canonical IR: function boundaries,
//! signatures, import identities, order, literal contents and local closures.
mod commands;

use super::rust::RustPaths;
use super::{
    ParseControl, build_line_starts, go, node_span, node_text, php_swift, rust, svelte,
    syntax_tree, ts_js,
};
use crate::ir::similar::hash_len_str;
use crate::model::{FileExtract, Language, Span, Symbol, SymbolKind};
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use tree_sitter::Node;

pub(crate) struct Helper<'a> {
    pub owner: Option<&'a Symbol>,
    pub name: String,
    pub signature: String,
    pub span: Span,
    pub typed: bool,
    /// Bare names need declaration evidence before two modules can agree.
    pub nominal: Vec<String>,
    pub local: bool,
    pub default_export: bool,
    pub instance: bool,
    pub calls: Vec<String>,
    pub line: usize,
    pub snippet: String,
    pub contract: [u8; 32],
    pub body: [u8; 32],
    pub body_bytes: std::ops::Range<usize>,
    pub body_line: usize,
}

fn imports(ext: &FileExtract, root: Node<'_>, src: &str) -> FxHashMap<String, String> {
    match ext.lang {
        Language::Go => go::build_import_alias_map(&ext.imports)
            .into_iter()
            .map(|(name, path)| (name.to_string(), path.to_string()))
            .collect(),
        Language::TypeScript | Language::JavaScript | Language::Svelte => {
            let ts = ts_js::collect_ts_imports(root, src, &ext.file);
            let mut names: FxHashMap<_, _> = ts
                .namespaces
                .into_iter()
                .chain(ts.type_namespaces)
                .collect();
            for (key, value) in ts.bindings.into_iter().chain(ts.type_bindings) {
                if let Some(file) = value.resolved_file {
                    names.insert(key, format!("{file}.{}", value.target_name));
                }
            }
            names
        }
        _ => FxHashMap::default(),
    }
}

fn function(n: Node<'_>) -> bool {
    matches!(
        n.kind(),
        "function_declaration"
            | "method_declaration"
            | "function_item"
            | "method_definition"
            | "function_expression"
            | "func_literal"
            | "arrow_function"
            | "closure_expression"
            | "function_definition"
    )
}

fn binding(n: Node<'_>) -> Option<Node<'_>> {
    let parent = n.parent()?;
    match parent.kind() {
        "variable_declarator" | "var_spec" => parent.child_by_field_name("name"),
        "let_declaration" => parent.child_by_field_name("pattern"),
        "expression_list" => parent
            .parent()?
            .child_by_field_name("left")
            .and_then(|lhs| lhs.named_child(0)),
        _ => None,
    }
}

// Walk concrete tokens, not reconstructed source. Comments and whitespace
// disappear, but e.g. " " and "" must never acquire the same fingerprint.
fn visit<'a>(root: Node<'a>, src: &str, mut enter: impl FnMut(Node<'a>) -> bool) {
    let mut walk = root.walk();
    loop {
        let n = walk.node();
        if ((!n.is_extra() && !n.is_error()) || super::supported_recovery(n, src))
            && enter(n)
            && walk.goto_first_child()
        {
            continue;
        }
        while !walk.goto_next_sibling() {
            if !walk.goto_parent() {
                return;
            }
        }
    }
}

// Read static selectors from the tree: a comment or newline can separate
// the receiver from the operation, but a call or subscript breaks the path.
fn member_path<'s>(mut node: Node<'_>, src: &'s str) -> Option<(&'s str, String)> {
    let mut parts = Vec::new();
    loop {
        let (receiver, member) = match node.kind() {
            "field_expression" => ("value", "field"),
            "selector_expression" => ("operand", "field"),
            "member_expression" => ("object", "property"),
            "identifier" | "self" | "this" => {
                let root = node_text(node, src);
                parts.push(root);
                parts.reverse();
                return Some((root, parts.join(".")));
            }
            _ => return None,
        };
        parts.push(node_text(node.child_by_field_name(member)?, src));
        node = node.child_by_field_name(receiver)?;
    }
}

fn parameter_list(n: Node<'_>) -> Option<Node<'_>> {
    n.child_by_field_name("parameters")
        .or_else(|| n.child_by_field_name("parameter"))
}

fn parameters<'a>(params: Node<'_>, src: &'a str) -> (FxHashMap<&'a str, usize>, bool) {
    let mut slots = FxHashMap::default();
    let mut typed = true;
    let mut cursor = params.walk();
    for decl in params.named_children(&mut cursor).filter(|n| !n.is_extra()) {
        if params.kind() == "function_declaration" && decl.kind() != "parameter" {
            continue;
        }
        typed &= params.kind() == "function_declaration"
            || decl.child_by_field_name("type").is_some()
            || decl.kind() == "self_parameter";
        let mut names = decl.walk();
        for name in decl
            .children_by_field_name("name", &mut names)
            .chain(decl.child_by_field_name("pattern"))
            .chain(
                (params.kind() == "closure_parameters" || decl.kind() == "identifier")
                    .then_some(decl),
            )
        {
            visit(name, src, |part| {
                if matches!(
                    part.kind(),
                    "identifier"
                        | "shorthand_property_identifier_pattern"
                        | "variable_name"
                        | "simple_identifier"
                ) {
                    let index = slots.len();
                    slots.entry(node_text(part, src)).or_insert(index);
                }
                part.kind().ends_with("_pattern")
            });
        }
    }
    if params.kind() == "identifier" {
        slots.insert(node_text(params, src), 0);
        typed = false;
    }
    (slots, typed)
}

// Compact the outer parameter list only. A trailing comma in a tuple
// type or whitespace inside a literal can change its meaning.
fn compact_signature(n: Node<'_>, params: Node<'_>, raw: &str) -> String {
    let mut signature = raw.to_owned();
    if !signature.contains('\n') {
        return signature;
    }
    let start = params.start_byte() - n.start_byte();
    let end = params.end_byte() - n.start_byte();
    if let Some(inner) = raw
        .get(start..end)
        .and_then(|s| s.strip_prefix('('))
        .and_then(|s| s.strip_suffix(')'))
        .filter(|s| s.contains('\n'))
    {
        let inner = inner.trim();
        signature.replace_range(start + 1..end - 1, inner.strip_suffix(',').unwrap_or(inner));
    }
    signature
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_literal(n: Node<'_>) -> bool {
    super::text_literal(n)
        || matches!(
            n.kind(),
            "escape_sequence"
                | "str_escaped_char"
                | "char_literal"
                | "rune_literal"
                | "int_literal"
                | "integer_literal"
                | "float_literal"
                | "number"
                | "boolean_literal"
                | "true"
                | "false"
                | "nil"
                | "null"
                | "integer"
                | "float"
        )
}

struct File<'a> {
    ext: &'a FileExtract,
    src: &'a str,
    imports: FxHashMap<String, String>,
    rust_uses: FxHashMap<(&'a str, &'a str, bool), Cow<'a, str>>,
    php_refs: FxHashMap<&'a str, Vec<&'a str>>,
    requested: &'a [String],
    lines: &'a [usize],
    line_offset: usize,
    byte_offset: usize,
    instance: bool,
}

impl<'a> File<'a> {
    fn helper<'e>(&self, n: Node<'_>, active: &[&'e Symbol]) -> Option<Helper<'e>> {
        let body = n.child_by_field_name("body")?;
        // Swift declares parameters directly on the function node.
        let swift = self.ext.lang == Language::Swift;
        let params = if swift { n } else { parameter_list(n)? };
        if super::syntax_gap(n, self.src).is_some() {
            return None;
        }
        let declared = n.child_by_field_name("name").or_else(|| binding(n));
        let name = declared
            .map(|v| node_text(v, self.src))
            .unwrap_or("<closure>");
        let mut span = node_span(n, self.line_offset);
        // A variable declarator can start several lines before its arrow.
        if let Some(binding) = declared.filter(|v| v.start_byte() < n.start_byte()) {
            span.start_line = binding.start_position().row + 1 + self.line_offset;
        }
        let owner = active
            .iter()
            .copied()
            .min_by_key(|s| (s.name != name, s.span.end_line - s.span.start_line));
        let scope = owner
            .and_then(|s| self.ext.symbol_mod_scopes.get(&s.id))
            .map_or("", String::as_str);
        let test = self.ext.is_test_file || owner.is_some_and(|s| s.is_test);
        let imported = |name: &'a str| {
            if self.ext.lang == Language::Rust {
                if test && let Some(path) = self.rust_uses.get(&(scope, name, true)) {
                    return Some(path.as_ref());
                }
                self.rust_uses.get(&(scope, name, false)).map(Cow::as_ref)
            } else {
                self.imports.get(name).map(String::as_str)
            }
        };
        // A nested item can have a name without being callable from the
        // destination file. This applies to fn items as well as lambdas.
        let ancestors = || std::iter::successors(n.parent(), |p| p.parent());
        let local = ancestors().any(function)
            || n.child_by_field_name("name").is_none()
                && !owner.is_some_and(|s| s.name == name && s.span.start_line == span.start_line);
        let default_export = ancestors()
            .any(|p| p.kind() == "export_statement" && ts_js::has_child_kind(p, "default"));
        let (mut slots, typed) = parameters(params, self.src);
        let out = n
            .child_by_field_name("result")
            .or_else(|| n.child_by_field_name("return_type"));
        let typed = typed
            && (out.is_some() || swift || matches!(self.ext.lang, Language::Go | Language::Rust));
        let dotted = self.requested.iter().any(|term| term.contains('.'));
        let mut used = vec![None; self.requested.len()];
        let mut mark = |raw: &str, canonical: &str, line| {
            for (term, site) in self.requested.iter().zip(&mut used) {
                let leaf = canonical.rsplit(['.', ':']).next().unwrap_or_default();
                if (term == raw || term == canonical || term == leaf) && site.is_none() {
                    *site = Some(line);
                }
            }
        };
        let named_path = |n: Node<'_>| {
            !self.requested.is_empty()
                && matches!(
                    n.kind(),
                    "scoped_type_identifier"
                        | "qualified_type"
                        | "nested_type_identifier"
                        | "scoped_identifier"
                )
        };
        let mut contract = blake3::Hasher::new();
        let mut tokens = blake3::Hasher::new();
        let mut nominal = Vec::new();
        // Type and effect differences disqualify even a perfect IR score.
        for part in [
            n.child_by_field_name("receiver"),
            n.child_by_field_name("type_parameters"),
            Some(params),
            out,
        ]
        .into_iter()
        .flatten()
        {
            visit(part, self.src, |t| {
                if swift
                    && (t == body
                        || Some(t) == n.child_by_field_name("name")
                        || t.kind() == "visibility_modifier")
                {
                    return false;
                }
                if t.kind() == "," && t.parent() == Some(params) && t.next_named_sibling().is_none()
                {
                    return false;
                }
                if named_path(t) {
                    let path = node_text(t, self.src);
                    mark(path, path, t.start_position().row + 1);
                }
                if t.child_count() == 0 || t.kind() == "variable_name" {
                    let text = node_text(t, self.src);
                    let import = imported(text);
                    let canonical = import.unwrap_or(text);
                    if t.kind() == "type_identifier"
                        && import.is_none()
                        && !t.parent().is_some_and(|p| {
                            matches!(
                                p.kind(),
                                "qualified_type"
                                    | "scoped_type_identifier"
                                    | "nested_type_identifier"
                            )
                        })
                        && match self.ext.lang {
                            Language::Go => !go::is_go_builtin_type(text),
                            Language::Rust => !rust::is_rust_builtin_type(text),
                            Language::TypeScript | Language::Svelte => true,
                            _ => false,
                        }
                    {
                        nominal.push(text.to_owned());
                    }
                    // A Swift parameter doubles as its argument label unless
                    // the signature supplies a separate external name.
                    let parameter = match t.kind() {
                        "simple_identifier" => t.parent().is_some_and(|p| {
                            p.kind() == "parameter"
                                && p.child_by_field_name("external_name").is_some()
                                && p.child_by_field_name("name") == Some(t)
                        }),
                        "identifier" | "variable_name" => true,
                        _ => false,
                    };
                    if parameter && let Some(i) = slots.get(text) {
                        hash_len_str(&mut contract, &format!("#{i}"));
                    } else {
                        hash_len_str(&mut contract, canonical);
                        mark(text, canonical, t.start_position().row + 1);
                    }
                    return false;
                }
                true
            });
            hash_len_str(&mut contract, ";");
        }
        let raw = self.src[n.start_byte()..body.start_byte()].trim_end();
        for modifier in ["async", "unsafe", "extern", "const", "throws"] {
            if raw.split_whitespace().any(|word| word == modifier) {
                hash_len_str(&mut contract, modifier);
            }
        }
        let mut ambiguous_binding = false;
        let mut calls = Vec::new();
        let mut assignment = false;
        let mut uses_input = false;
        let nparams = slots.len();
        let mut callbacks = vec![];
        visit(body, self.src, |t| {
            while callbacks
                .last()
                .is_some_and(|(end, _)| t.start_byte() >= *end)
            {
                slots = callbacks.pop().unwrap().1;
            }
            if function(t) {
                // A local declaration is not its enclosing helper's operation.
                // Inline arguments are, but their bindings end with the callback.
                if !t
                    .parent()
                    .is_some_and(|p| matches!(p.kind(), "arguments" | "argument_list"))
                {
                    ambiguous_binding = true;
                    hash_len_str(&mut tokens, node_text(t, self.src));
                    return false;
                }
                callbacks.push((t.end_byte(), slots.clone()));
                if let Some(list) = parameter_list(t) {
                    let next = slots.len();
                    for (name, index) in parameters(list, self.src).0 {
                        ambiguous_binding |= slots.insert(name, next + index).is_some();
                    }
                }
                if let Some(name) = t.child_by_field_name("name") {
                    ambiguous_binding |= slots
                        .insert(node_text(name, self.src), slots.len())
                        .is_some();
                }
            }
            let kind = t.kind();
            let text = || node_text(t, self.src);
            let line = t.start_position().row + 1;
            if named_path(t) {
                mark(text(), text(), line);
            }
            let new_name = match kind {
                "short_var_declaration" => t
                    .child_by_field_name("left")
                    .filter(|lhs| lhs.named_child_count() == 1)
                    .and_then(|lhs| lhs.named_child(0)),
                "variable_declarator" | "var_spec" => t.child_by_field_name("name"),
                "let_declaration" => t.child_by_field_name("pattern"),
                _ => None,
            };
            if let Some(name) = new_name.filter(|name| name.kind() == "identifier") {
                let name = node_text(name, self.src);
                if slots.insert(name, slots.len()).is_some() {
                    // Rebinding a slot can change the meaning of every following use.
                    ambiguous_binding = true;
                }
            }
            if let Some(func) = match kind {
                "call_expression" if swift => t.named_child(0).map(php_swift::swift_callee),
                "call_expression" | "function_call_expression" => t.child_by_field_name("function"),
                "macro_invocation" => t.child_by_field_name("macro"),
                "member_call_expression"
                | "nullsafe_member_call_expression"
                | "scoped_call_expression" => t.child_by_field_name("name"),
                _ => None,
            } {
                let raw = node_text(func, self.src);
                // Call expressions start at the receiver, possibly several
                // lines before the operation. Cite the selected name.
                let callee = func.child_by_field_name("function").unwrap_or(func);
                let member = callee
                    .child_by_field_name("field")
                    .or_else(|| callee.child_by_field_name("property"))
                    .or_else(|| {
                        callee
                            .child_by_field_name("suffix")?
                            .child_by_field_name("suffix")
                    });
                let line = member
                    .or_else(|| callee.child_by_field_name("name"))
                    .unwrap_or(callee)
                    .start_position()
                    .row
                    + 1;
                let selector = if dotted && member.is_some() {
                    member_path(callee, self.src)
                } else {
                    None
                };
                let (head, raw) = match &selector {
                    Some((head, path)) => (*head, path.as_str()),
                    None => (raw.split(['.', ':', '(']).next().unwrap_or_default(), raw),
                };
                let bound = slots.contains_key(head);
                let path = (!bound).then(|| imported(head)).flatten();
                let canonical = if let Some(path) = path {
                    format!("{path}{}", &raw[head.len()..])
                } else if let Some(field) = member {
                    format!(".{}", node_text(field, self.src))
                } else {
                    raw.to_owned()
                };
                if !bound {
                    mark(raw, &canonical, line);
                }
                // A local variable can shadow a package (strings.Fields).
                // Require an intervening field before accepting a local
                // selector. Rust uses :: for module paths, so the field
                // and method alone are also an unambiguous dotted query.
                if selector.is_some()
                    && let Some((_, fields)) = raw.split_once('.')
                    && fields.contains('.')
                {
                    let short = if self.ext.lang == Language::Rust {
                        fields
                    } else {
                        raw
                    };
                    mark(raw, short, line);
                }
                let label = canonical.rsplit('/').next().unwrap_or(&canonical);
                if path.is_some() && label != canonical {
                    mark(label, &canonical, line);
                }
                calls.push((t.end_byte(), line, label.to_owned()));
                hash_len_str(&mut contract, &canonical);
            }
            if matches!(
                kind,
                "return"
                    | "throw"
                    | "try"
                    | "catch"
                    | "defer"
                    | "go"
                    | "await"
                    | "?"
                    | "panic"
                    | "break"
                    | "continue"
                    | "yield"
                    | "="
                    | ":="
                    | "++"
                    | "--"
            ) {
                hash_len_str(&mut contract, kind);
                assignment |= matches!(kind, "=" | ":=" | "++" | "--");
            }
            if is_literal(t) {
                hash_len_str(&mut contract, text());
                hash_len_str(&mut tokens, text());
                return false;
            }
            if t.child_count() == 0 || kind == "variable_name" {
                let text = text();
                if matches!(
                    kind,
                    "identifier"
                        | "type_identifier"
                        | "package_identifier"
                        | "simple_identifier"
                        | "variable_name"
                        | "name"
                ) {
                    if let Some(i) = slots.get(text) {
                        uses_input |= *i < nparams;
                        hash_len_str(&mut tokens, &format!("#{i}"));
                        return false;
                    }
                    let import = imported(text);
                    let canonical = import.unwrap_or(text);
                    mark(text, canonical, line);
                    hash_len_str(&mut tokens, canonical);
                    // A local function/global in another package cannot be
                    // identified by its spelling. Bind it to its lexical owner.
                    if import.is_none() {
                        hash_len_str(&mut contract, &self.ext.package_or_module);
                    }
                } else {
                    if matches!(kind, "field_identifier" | "property_identifier") {
                        mark(text, text, line);
                    }
                    hash_len_str(&mut tokens, text);
                }
                return false;
            }
            true
        });
        if used.iter().any(Option::is_none) {
            return None;
        }
        if self.requested.is_empty()
            && (ambiguous_binding
                || local && (!typed || name == "<closure>")
                || !uses_input
                || calls.is_empty()
                || (calls.len() == 1 && !assignment && calls[0].2.starts_with('.')))
        {
            return None;
        }
        calls.sort_by_key(|op| op.0);
        let line = used
            .first()
            .copied()
            .flatten()
            .or_else(|| calls.first().map(|c| c.1))?;
        let snippet = self
            .src
            .get(*self.lines.get(line - 1)?..)?
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .chars()
            .take(160)
            .collect();
        let signature = compact_signature(n, params, raw);
        let signature = if n.child_by_field_name("name").is_none() {
            format!("{name}: {signature}")
        } else {
            signature
        };
        // Preserve namespace-relative and aliased PHP references in
        // source order, including dependencies with no graph edge.
        if let Some(s) = owner.filter(|s| s.name == name)
            && let Some(refs) = self.php_refs.get(s.id.as_str())
        {
            for target in refs {
                hash_len_str(&mut contract, target);
            }
        }
        Some(Helper {
            owner,
            name: name.to_owned(),
            signature,
            span,
            typed,
            nominal,
            local,
            default_export,
            instance: self.instance,
            calls: calls.into_iter().map(|(_, _, name)| name).collect(),
            line: line + self.line_offset,
            snippet,
            contract: *contract.finalize().as_bytes(),
            body: *tokens.finalize().as_bytes(),
            body_bytes: body.start_byte() + self.byte_offset..body.end_byte() + self.byte_offset,
            body_line: body.start_position().row + self.line_offset + 1,
        })
    }
}

pub(crate) fn helpers<'a>(
    ext: &'a FileExtract,
    src: &str,
    uses: &[String],
) -> Option<(Vec<Helper<'a>>, bool, RustPaths)> {
    let mut helpers = vec![];
    let mut paths = RustPaths::default();
    let mut partial = false;
    if matches!(ext.lang, Language::Bash | Language::Just) {
        if ext.lang == Language::Bash {
            let tree = syntax_tree(ext.lang, &ext.file, src, ParseControl::default())?;
            partial = super::syntax_gap(tree.root_node(), src).is_some();
        }
        return Some((commands::helpers(ext, src, uses), partial, paths));
    }
    // A local closure shares the enclosing declaration's imports, test
    // context and graph edges. Advance the active spans in source order.
    let mut symbols: Vec<_> = ext
        .symbols
        .iter()
        .filter(|s| {
            matches!(
                s.kind,
                SymbolKind::Function | SymbolKind::Method | SymbolKind::Var
            )
        })
        .collect();
    symbols.sort_by_key(|s| s.span.start_line);
    let mut symbols = symbols.into_iter().peekable();
    let mut active = Vec::new();
    let mut collect = |lang, range: std::ops::Range<usize>, line_offset, instance| {
        let body = &src[range.clone()];
        let tree = syntax_tree(lang, &ext.file, body, ParseControl::default())?;
        let root = tree.root_node();
        let mut php_refs = FxHashMap::default();
        if ext.lang == Language::Php {
            for r in &ext.refs {
                php_refs
                    .entry(r.from_symbol_id.as_str())
                    .or_insert_with(Vec::new)
                    .push(r.target_name.as_str());
            }
        }
        let file = File {
            ext,
            php_refs,
            rust_uses: ext
                .rust_uses
                .iter()
                .filter(|u| u.local_name != "*")
                .map(|u| {
                    (
                        (u.mod_scope.as_str(), u.local_name.as_str(), u.is_test),
                        rust::inline_import_path(&u.mod_scope, &u.target_path),
                    )
                })
                .collect(),
            src: body,
            imports: imports(ext, root, body),
            requested: uses,
            lines: &build_line_starts(body),
            line_offset,
            byte_offset: range.start,
            instance,
        };
        if ext.lang == Language::Rust {
            paths = rust::access_paths(root, body, ext);
        }
        visit(root, body, |node| {
            if function(node) {
                let line = node.start_position().row + 1 + line_offset;
                while let Some(s) = symbols.next_if(|s| s.span.start_line <= line) {
                    active.push(s);
                }
                active.retain(|s| line <= s.span.end_line);
                if let Some(value) = file.helper(node, &active) {
                    if ext.lang == Language::Rust
                        && let Some(s) = value.owner
                        && s.visibility == crate::model::Visibility::Internal
                        && let rust::Exposure::Restricted(path) = rust::exposure(node, body)
                    {
                        paths.item_limits.insert(s.id.clone(), path);
                    }
                    helpers.push(value);
                }
            }
            true
        });
        partial |= super::syntax_gap(root, body).is_some();
        Some(())
    };
    if ext.lang == Language::Svelte {
        // A line-preserving projection is insufficient for a byte range
        // into the original file. Bind imports in each script separately.
        let blocks = svelte::component_blocks(src);
        for block in blocks.scripts {
            collect(
                Language::TypeScript,
                block.body_start..block.body_end,
                block.line_offset,
                !block.is_module,
            )?;
        }
        partial |= blocks.unclosed.is_some();
    } else {
        collect(ext.lang, 0..src.len(), 0, false)?;
    }
    Some((helpers, partial, paths))
}

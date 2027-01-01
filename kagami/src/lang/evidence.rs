//! Optional facts for consumers that need source sites outside the
//! reachability graph. Literal text stays in the input, not in the index.
use super::{
    ParseControl, extract_observing, node_text, site, strip_quotes, svelte, syntax_tree, ts_js,
};
use crate::config::MarkdownConfig;
use crate::model::{FileExtract, Language};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

#[derive(Default, Serialize, Deserialize)]
pub struct Facts {
    pub recovery_line: Option<usize>,
    pub errors: Vec<(usize, usize)>,
    pub literals: Vec<Literal>,
    pub bindings: Vec<Binding>,
    /// CommonJS mutation can supply names outside the static export graph.
    pub dynamic_exports: bool,
    /// Declarations erased at runtime (classes also have kind Type).
    pub type_names: Vec<String>,
    pub type_queries: Vec<(usize, String)>,
    /// (line, module, export) reads that explicitly handle absence.
    pub optional_reads: Vec<(usize, String, String)>,
}

#[derive(Serialize, Deserialize)]
pub struct Literal {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub role: Role,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub enum Role {
    Text,
    Lookup(String),
    ImportedLookup(String),
    Registration,
    WireField,
    WireAlias,
    Alias,
    Compatibility,
    NegativeAssertion,
}

#[derive(Serialize, Deserialize)]
pub struct Binding {
    pub module: Option<String>,
    pub original: String,
    pub local: String,
    pub line: usize,
    pub exported: bool,
    pub type_only: bool,
}

/// Extract graph and supplementary syntax facts in the same parse.
pub fn extract(
    path: &str,
    lang: Language,
    src: &str,
    hash: String,
    md: &MarkdownConfig,
) -> Result<(FileExtract, Facts)> {
    let mut facts = None;
    let (ext, gap) =
        extract_observing(path, lang, src, hash, md, ParseControl::default(), |tree| {
            let mut observed = Facts::default();
            observed.collect(path, tree.root, src, 0, 0);
            facts = Some(observed);
        })?;
    let mut facts = facts.unwrap_or_else(|| inspect(path, lang, src));
    facts.recovery_line = gap.or(facts.recovery_line);
    Ok((ext, facts))
}

/// Complete an extract made by an earlier graph-only query.
pub fn inspect(path: &str, lang: Language, src: &str) -> Facts {
    let mut facts = Facts::default();
    match lang {
        Language::Markdown | Language::JsonSchema => {}
        Language::Just => facts.quoted_lines(src, 0, 0),
        Language::Svelte => {
            let svelte::Blocks {
                scripts,
                skip,
                unclosed,
            } = svelte::component_blocks(src);
            for script in scripts {
                let body = &src[script.body_start..script.body_end];
                facts.parse(
                    path,
                    Language::TypeScript,
                    body,
                    script.body_start,
                    script.line_offset,
                );
            }
            facts.recovery_line = facts.recovery_line.or(unclosed);
            let mut pos = 0;
            let mut row = 0;
            for (start, end) in skip.into_iter().chain([(src.len(), src.len())]) {
                facts.quoted_lines(&src[pos..start], pos, row);
                row += src[pos..end].matches('\n').count();
                pos = end;
            }
        }
        _ => facts.parse(path, lang, src, 0, 0),
    }
    facts
}

impl Facts {
    fn parse(&mut self, path: &str, lang: Language, src: &str, offset: usize, row: usize) {
        if let Some(tree) = syntax_tree(lang, path, src, ParseControl::default()) {
            if let Some(line) = super::syntax_gap(tree.root_node(), src) {
                self.recovery_line.get_or_insert(row + line);
            }
            self.collect(path, tree.root_node(), src, offset, row);
        } else {
            self.recovery_line.get_or_insert(row + 1);
        }
    }

    fn collect(&mut self, path: &str, root: Node<'_>, src: &str, offset: usize, row: usize) {
        let script = root.kind() == "program";
        let bindings = self.bindings.len();
        let mut members = Vec::new();
        let mut cursor = root.walk();
        'walk: loop {
            let n = cursor.node();
            let line = row + n.start_position().row + 1;
            if script {
                self.script_node(path, root, n, src, row, line);
                if matches!(n.kind(), "member_expression" | "subscript_expression") {
                    members.push(n);
                }
            }
            let is_literal = super::text_literal(n);
            if n.is_error() && !super::supported_recovery(n, src)
                || n.is_missing()
                || (is_literal && n.has_error())
            {
                let start = src[..n.start_byte()].rfind('\n').map_or(0, |i| i + 1);
                let end = src[n.end_byte()..]
                    .find('\n')
                    .map_or(src.len(), |i| n.end_byte() + i);
                self.errors.push((offset + start, offset + end));
            }
            if is_literal {
                self.literals.push(Literal {
                    start: offset + n.start_byte(),
                    end: offset + n.end_byte(),
                    line,
                    role: role(n, src, path),
                });
            } else if !n.is_extra() && cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        // Imports are hoisted. Match only namespace and awaited imports,
        // not a bare identifier or an unrelated same-named property.
        let namespaces: std::collections::HashMap<_, _> = self.bindings[bindings..]
            .iter()
            .filter(|b| b.original == "*")
            .filter_map(|b| Some((b.local.as_str(), b.module.as_ref()?)))
            .collect();
        let mut reads = std::collections::BTreeMap::new();
        for n in members {
            let Some(obj) = n.child_by_field_name("object").map(ts_js::unwrap_ts_expr) else {
                continue;
            };
            let module = if obj.kind() == "identifier" {
                namespaces.get(node_text(obj, src)).map(|m| (*m).clone())
            } else {
                ts_js::awaited_import(obj, src)
                    .and_then(|s| ts_js::resolve_ts_import_qualifier(path, &s))
            };
            let Some(module) = module else { continue };
            let (key, name) = if let Some(prop) = n.child_by_field_name("property") {
                (prop, node_text(prop, src).to_owned())
            } else if let Some(key) = n.child_by_field_name("index")
                && let Some(value) = ts_js::static_literal(node_text(key, src))
            {
                (key, value)
            } else {
                continue;
            };
            // Raw graph sites group identical reads by line. A required
            // call on the same line wins over an optional check.
            let site = (
                row + key.start_position().row + 1,
                module,
                ts_js::export_name(&name).to_owned(),
            );
            *reads.entry(site).or_insert(true) &= accepts_absence(n, src);
        }
        self.optional_reads.extend(
            reads
                .into_iter()
                .filter_map(|(k, optional)| optional.then_some(k)),
        );
    }

    fn script_node(
        &mut self,
        path: &str,
        root: Node<'_>,
        n: Node<'_>,
        src: &str,
        row: usize,
        line: usize,
    ) {
        if matches!(
            n.kind(),
            "import_clause" | "import_specifier" | "export_specifier" | "namespace_import"
        ) && let Some(binding) = binding(path, n, src, line)
        {
            self.bindings.push(binding);
        }
        if n.kind() == "export_statement"
            && ts_js::has_child_kind(n, "default")
            && let Some(value) = n.child_by_field_name("value")
            && value.kind() == "identifier"
        {
            self.bindings.push(Binding {
                module: None,
                original: node_text(value, src).into(),
                local: "<default>".into(),
                line,
                exported: true,
                type_only: false,
            });
        }
        if n.kind() == "type_query"
            && let Some(operand) = n.named_child(0)
            && matches!(
                operand.kind(),
                "identifier" | "member_expression" | "nested_identifier"
            )
        {
            self.type_queries.push((
                row + operand.start_position().row + 1,
                node_text(operand, src).to_owned(),
            ));
        }
        if matches!(n.kind(), "interface_declaration" | "type_alias_declaration")
            && let Some(decl) = n.parent()
            && (decl == root || decl.kind() == "export_statement")
            && let Some(name) = n.child_by_field_name("name")
        {
            self.type_names.push(node_text(name, src).to_owned());
            if decl != root && ts_js::has_child_kind(decl, "default") {
                self.type_names.push("<default>".into());
            }
        }
        // Do not infer absence of an export from the ES module
        // declarations alone in the presence of CommonJS interop.
        if !self.dynamic_exports {
            self.dynamic_exports = match n.kind() {
                "identifier" => {
                    node_text(n, src) == "exports"
                        && n.parent().is_some_and(|p| {
                            matches!(
                                p.kind(),
                                "member_expression" | "subscript_expression" | "arguments"
                            )
                        })
                }
                "member_expression" | "subscript_expression" => {
                    n.child_by_field_name("object")
                        .is_some_and(|o| node_text(o, src) == "module")
                        && n.child_by_field_name("property")
                            .or_else(|| n.child_by_field_name("index"))
                            .is_some_and(|key| strip_quotes(node_text(key, src)) == "exports")
                }
                "export_statement" => {
                    // Some valid exports have no ordinary top-level
                    // symbol in the current graph. Abstain rather than
                    // declaring a client of one of them broken.
                    let mut cursor = n.walk();
                    n.children(&mut cursor).any(|child| {
                        matches!(
                            child.kind(),
                            "=" | "ambient_declaration"
                                | "function_signature"
                                | "namespace_export"
                                | "internal_module"
                                | "module"
                        )
                    })
                }
                "variable_declarator" => {
                    n.child_by_field_name("name")
                        .is_some_and(|name| name.kind() != "identifier")
                        && n.parent()
                            .and_then(|p| p.parent())
                            .is_some_and(|p| p.kind() == "export_statement")
                }
                _ => false,
            };
        }
    }

    // Just recipes and markup do not have a single source grammar.
    fn quoted_lines(&mut self, src: &str, offset: usize, row: usize) {
        let mut pos = offset;
        for (i, line) in src.split_inclusive('\n').enumerate() {
            let mut chars = line.char_indices();
            while let Some((start, quote)) = chars.next() {
                if quote == '#' || line[start..].starts_with("<!--") {
                    break;
                }
                if !matches!(quote, '"' | '\'' | '\x60') {
                    continue;
                }
                while let Some((j, c)) = chars.next() {
                    if c == '\\' {
                        chars.next();
                    } else if c == quote {
                        self.literals.push(Literal {
                            start: pos + start,
                            end: pos + j + 1,
                            line: row + i + 1,
                            role: Role::Text,
                        });
                        break;
                    }
                }
            }
            pos += line.len();
        }
    }
}

// Test the immediate use, never an enclosing expression: asserting that
// api.f is absent is safe, asserting anything about api.f() still calls it.
fn accepts_absence(mut member: Node<'_>, src: &str) -> bool {
    while let Some(p) = member
        .parent()
        .filter(|p| p.kind() == "parenthesized_expression")
    {
        member = p;
    }
    let Some(parent) = member.parent() else {
        return false;
    };
    match parent.kind() {
        "unary_expression" => ts_js::has_child_kind(parent, "typeof"),
        "binary_expression" => {
            parent.child_by_field_name("left") == Some(member)
                && parent
                    .child_by_field_name("operator")
                    .is_some_and(|op| matches!(op.kind(), "??" | "||" | "&&"))
        }
        "member_expression" | "subscript_expression" | "call_expression" => {
            parent
                .child_by_field_name("object")
                .or_else(|| parent.child_by_field_name("function"))
                == Some(member)
                && (ts_js::has_child_kind(parent, "optional_chain")
                    || ts_js::has_child_kind(parent, "?."))
        }
        "arguments" if parent.named_child_count() == 1 => {
            let Some(expect) = parent.parent().filter(|p| {
                p.child_by_field_name("function")
                    .is_some_and(|f| node_text(f, src) == "expect")
            }) else {
                return false;
            };
            let Some(first) = expect.parent() else {
                return false;
            };
            let property = |node: Node<'_>| {
                node.child_by_field_name("property")
                    .map(|p| node_text(p, src))
            };
            match property(first) {
                Some("toBeUndefined") => true,
                Some("not") => first.parent().and_then(property) == Some("toBeDefined"),
                _ => false,
            }
        }
        _ => false,
    }
}

fn binding(path: &str, n: Node<'_>, src: &str, line: usize) -> Option<Binding> {
    let mut stmt = n.parent()?;
    while !matches!(stmt.kind(), "import_statement" | "export_statement") {
        stmt = stmt.parent()?;
    }
    let exported = stmt.kind() == "export_statement";
    let module = stmt
        .child_by_field_name("source")
        .and_then(|s| ts_js::resolve_ts_import_qualifier(path, &strip_quotes(node_text(s, src))));
    let (original, local) = if n.kind() == "import_clause" {
        // If present, the default precedes namespace or named imports.
        let mut cursor = n.walk();
        let id = n.children(&mut cursor).find(|c| c.kind() == "identifier")?;
        ("default", node_text(id, src))
    } else if n.kind() == "namespace_import" {
        ("*", node_text(n.named_child(0)?, src))
    } else {
        let name = node_text(n.child_by_field_name("name")?, src);
        let local = n
            .child_by_field_name("alias")
            .map_or(name, |a| node_text(a, src));
        (name, local)
    };
    Some(Binding {
        module,
        original: strip_quotes(ts_js::export_name(original)),
        local: strip_quotes(ts_js::export_name(local)),
        line,
        exported,
        type_only: ts_js::has_child_kind(stmt, "type") || ts_js::has_child_kind(n, "type"),
    })
}

// A constant name accessor is another way to register a contract. Only
// accept a single literal return, optionally wrapped by a constructor.
// Do not turn a log message, fallback or input check into an owned key.
fn returned_key(n: Node<'_>, function: Node<'_>) -> bool {
    let Some(block) = function.child_by_field_name("body") else {
        return false;
    };
    let mut expr = n;
    if let Some(args) = expr.parent()
        && matches!(args.kind(), "arguments" | "argument_list")
        && args.named_child_count() == 1
        && let Some(call) = args.parent()
        && matches!(call.kind(), "call_expression" | "function_call_expression")
    {
        expr = call;
    }
    while let Some(parent) = expr.parent() {
        if parent == block {
            return parent.named_child_count() == 1;
        }
        if !matches!(
            parent.kind(),
            "return_expression"
                | "return_statement"
                | "expression_statement"
                | "expression_list"
                | "parenthesized_expression"
        ) || parent.named_child_count() != 1
        {
            break;
        }
        expr = parent;
    }
    false
}

fn role(n: Node<'_>, src: &str, path: &str) -> Role {
    let Some(parent) = n.parent() else {
        return Role::Text;
    };
    if parent.kind() == "subscript_expression"
        && parent.child_by_field_name("index") == Some(n)
        && let Some(obj) = parent.child_by_field_name("object")
    {
        if obj.kind() == "identifier" {
            return Role::Lookup(node_text(obj, src).to_owned());
        }
        if let Some(spec) = ts_js::awaited_import(obj, src)
            && let Some(module) = ts_js::resolve_ts_import_qualifier(path, &spec)
        {
            return Role::ImportedLookup(module);
        }
    }
    if matches!(
        parent.kind(),
        "arguments" | "argument_list" | "value_arguments"
    ) && parent.named_child(0) == Some(n)
        && let Some(callee) = parent
            .parent()
            .and_then(|p| p.child_by_field_name("function"))
        && site::is_registrar(node_text(callee, src))
    {
        return Role::Registration;
    }
    let mut ancestor = Some(parent);
    while let Some(p) = ancestor {
        match p.kind() {
            "attribute_item" => {
                let attr = node_text(p, src);
                let key = src[p.start_byte()..n.start_byte()]
                    .trim_end()
                    .trim_end_matches('=')
                    .trim_end()
                    .rsplit(['(', ' ', ','])
                    .next();
                if attr.contains("serde(") {
                    match key {
                        Some("rename") => return Role::WireField,
                        Some("alias") => return Role::WireAlias,
                        _ => {}
                    }
                }
                if matches!(key, Some("alias" | "visible_alias")) {
                    return Role::Alias;
                }
                if matches!(key, Some("rename" | "long" | "name"))
                    && (attr.contains("arg(") || attr.contains("command("))
                {
                    return Role::Registration;
                }
            }
            "macro_invocation"
            | "call_expression"
            | "function_call_expression"
            | "member_call_expression" => {
                let Some(callee) = p
                    .child_by_field_name("function")
                    .or_else(|| p.child_by_field_name("macro"))
                    .or_else(|| p.child_by_field_name("name"))
                else {
                    break;
                };
                let name = node_text(callee, src);
                let short = name
                    .rsplit(['.', ':'])
                    .next()
                    .unwrap_or(name)
                    .to_ascii_lowercase();
                let args = src[callee.end_byte()..p.end_byte()]
                    .trim_start_matches('!')
                    .trim_start()
                    .trim_start_matches(['(', '['])
                    .trim_start();
                if name.contains(".not.")
                    || matches!(
                        short.as_str(),
                        "assert_ne"
                            | "assertnotcontains"
                            | "assert_not_contains"
                            | "assertfalse"
                            | "assert_false"
                            | "notcontains"
                            | "not_contains"
                    )
                    || short.starts_with("assert")
                        && (args.starts_with('!') || args.starts_with("not "))
                {
                    return Role::NegativeAssertion;
                }
                if short.contains("legacy") || short.contains("compat") {
                    return Role::Compatibility;
                }
            }
            "function_item"
            | "function_declaration"
            | "method_definition"
            | "method_declaration" => {
                if let Some(name) = p.child_by_field_name("name") {
                    let name = node_text(name, src).to_ascii_lowercase();
                    if name.contains("legacy") || name.contains("compat") {
                        return Role::Compatibility;
                    }
                    if matches!(
                        name.rsplit('_').next(),
                        Some("id" | "key" | "slug" | "name")
                    ) && returned_key(n, p)
                    {
                        return Role::Registration;
                    }
                }
                break;
            }
            _ => {}
        }
        ancestor = p.parent();
    }
    Role::Text
}

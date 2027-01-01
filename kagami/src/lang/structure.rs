//! Source-local facts for focused queries that need syntax, not resolved edges.
use super::{ParseControl, node_text, rust};
use crate::model::SymbolKind;
use tree_sitter::Node;

#[derive(Debug)]
pub enum Fact<'a> {
    Declaration {
        name: &'a str,
        kind: SymbolKind,
        members: usize,
        public: bool,
    },
    Branch {
        nested: bool,
        dispatch: bool,
    },
    Loop,
    Jump,
    UnsafeOrForeign,
    Call {
        receiver: &'a str,
        name: &'a str,
    },
    Attribute(&'a str),
}

/// A borrowed view of the complete file during extraction. It cannot
/// outlive the parser's tree or escape the source worker.
pub struct Syntax<'a> {
    pub(super) root: Node<'a>,
    pub(super) src: &'a str,
    pub(super) control: ParseControl<'a>,
}

impl<'a> Syntax<'a> {
    /// First line affected by unsupported syntax, if any.
    pub fn first_gap(&self) -> Option<usize> {
        super::syntax_gap(self.root, self.src)
    }

    /// Visit facts at one-based lines, skipping comments, parse errors
    /// and Rust items gated solely to tests. Cancellation returns None.
    pub fn visit(self, mut emit: impl FnMut(usize, Fact<'a>)) -> Option<()> {
        let Self { root, src, control } = self;
        let mut cursor = root.walk();
        let mut depth = 0usize;
        loop {
            if control.is_cancelled() {
                return None;
            }
            let node = cursor.node();
            if !node.is_extra() && !node.is_error() && !test_item(node, src) {
                if let Some((line, fact)) = classify(node, src, depth >= 2) {
                    emit(line, fact);
                }
                if cursor.goto_first_child() {
                    depth += usize::from(is_block(node));
                    continue;
                }
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Some(());
                }
                depth -= usize::from(is_block(cursor.node()));
            }
        }
    }
}

fn is_block(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "block" | "statement_block" | "match_block" | "switch_body"
    )
}

fn test_item(node: Node<'_>, src: &str) -> bool {
    if node.kind() == "attribute_item" || !node.kind().ends_with("_item") {
        return false;
    }
    let mut prev = node.prev_named_sibling();
    while let Some(attr) = prev {
        if attr.kind() == "attribute_item" {
            if rust::attr_is_test(node_text(attr, src)) {
                return true;
            }
        } else if !attr.is_extra() {
            break;
        }
        prev = attr.prev_named_sibling();
    }
    false
}

fn classify<'a>(node: Node<'_>, src: &'a str, nested: bool) -> Option<(usize, Fact<'a>)> {
    let kind = node.kind();
    let child = |field| node.child_by_field_name(field);
    let fact = match kind {
        "struct_item"
        | "enum_item"
        | "trait_item"
        | "type_spec"
        | "enum_declaration"
        | "class_declaration"
        | "abstract_class_declaration"
        | "type_alias_declaration"
        | "interface_declaration" => {
            let name = node_text(child("name")?, src);
            let ty = match kind {
                "struct_item" => SymbolKind::Struct,
                "type_spec" if child("type")?.kind() == "struct_type" => SymbolKind::Struct,
                "enum_item" | "enum_declaration" => SymbolKind::Enum,
                "class_declaration" | "abstract_class_declaration" | "type_alias_declaration" => {
                    SymbolKind::Type
                }
                "interface_declaration" => SymbolKind::Interface,
                "trait_item" => SymbolKind::Trait,
                _ => return None,
            };
            let body = match kind {
                "type_spec" => child("type")?.named_child(0),
                "type_alias_declaration" => child("value"),
                _ => child("body"),
            };
            let members = body.map_or(0, member_count);
            let public = node
                .child(0)
                .is_some_and(|n| n.kind() == "visibility_modifier")
                || node
                    .parent()
                    .is_some_and(|p| p.kind() == "export_statement")
                || (kind == "type_spec" && name.starts_with(char::is_uppercase));
            Fact::Declaration {
                name,
                kind: ty,
                members,
                public,
            }
        }
        "match_expression"
        | "switch_statement"
        | "expression_switch_statement"
        | "type_switch_statement"
        | "case_statement" => Fact::Branch {
            nested,
            dispatch: true,
        },
        "if_expression" | "if_statement" | "catch_clause" | "switch_case" | "expression_case"
        | "type_case" => Fact::Branch {
            nested,
            dispatch: false,
        },
        "&&" | "||" if node.parent()?.kind() == "binary_expression" => Fact::Branch {
            nested: false,
            dispatch: false,
        },
        "while_expression" | "while_statement" | "loop_expression" | "for_expression"
        | "for_statement" | "for_in_statement" => Fact::Loop,
        "continue_expression" | "continue_statement" | "break_expression" | "break_statement" => {
            Fact::Jump
        }
        "unsafe_block" | "extern_modifier" => Fact::UnsafeOrForeign,
        "unsafe"
            if matches!(
                node.parent()?.kind(),
                "function_modifiers" | "impl_item" | "trait_item"
            ) =>
        {
            Fact::UnsafeOrForeign
        }
        "macro_invocation"
            if node_text(child("macro")?, src).rsplit("::").next() == Some("asm") =>
        {
            Fact::UnsafeOrForeign
        }
        "attribute" => Fact::Attribute(node_text(node.named_child(0)?, src)),
        "call_expression" => {
            let callee = child("function")?;
            let part = |field| callee.child_by_field_name(field);
            let (receiver, name) = match callee.kind() {
                "identifier" => ("", callee),
                "scoped_identifier" => (node_text(part("path")?, src), part("name")?),
                "selector_expression" => (node_text(part("operand")?, src), part("field")?),
                "field_expression" => (node_text(part("value")?, src), part("field")?),
                "member_expression" => (node_text(part("object")?, src), part("property")?),
                _ => return None,
            };
            return Some((
                name.start_position().row + 1,
                Fact::Call {
                    receiver,
                    name: node_text(name, src),
                },
            ));
        }
        _ => return None,
    };
    Some((node.start_position().row + 1, fact))
}

fn member_count(body: Node<'_>) -> usize {
    match body.kind() {
        "class_body" | "interface_body" | "object_type" => body
            .named_children(&mut body.walk())
            .filter(|n| {
                matches!(
                    n.kind(),
                    "field_definition" | "public_field_definition" | "property_signature"
                )
            })
            .count(),
        "ordered_field_declaration_list" => body
            .children_by_field_name("type", &mut body.walk())
            .count(),
        "field_declaration_list" | "enum_body" | "enum_variant_list" => body
            .named_children(&mut body.walk())
            .filter(|n| !n.is_extra() && n.kind() != "attribute_item")
            .map(|n| {
                n.children_by_field_name("name", &mut n.walk())
                    .count()
                    .max(1)
            })
            .sum(),
        _ => 0,
    }
}

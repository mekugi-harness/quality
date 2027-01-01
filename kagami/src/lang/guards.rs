//! Local evidence only. IR filters the files to inspect; syntax establishes
//! adjacency, the condition, and an unconditional exit in the same block.
use super::{IdentifierLookup, ParseControl, node_text};
use crate::ir::{IrNode, LitClass};
use serde::Serialize;
use tree_sitter::Node;

#[derive(Debug, Clone, Serialize)]
pub struct Guard {
    pub line: usize,
    pub condition: String,
    /// No prior guard is needed for a literal false condition.
    pub returned_at: Option<usize>,
}

pub(crate) fn candidate(node: &IrNode) -> bool {
    use IrNode::*;
    match node {
        Seq(list) => {
            list.windows(2)
                .any(|pair| matches!(pair, [Branch {cond: a, ..}, Branch {cond: b, ..}] if a == b))
                || list.iter().any(candidate)
        }
        Branch {
            cond,
            then_br,
            else_br,
        } => {
            matches!(cond.as_ref(), Lit(LitClass::Exact(value)) | Var(value) if value == "false")
                || matches!(cond.as_ref(), Lit(LitClass::Bool(false)))
                || candidate(then_br)
                || else_br.as_deref().is_some_and(candidate)
        }
        Loop { body, .. } => candidate(body),
        MultiBranch { arms, default, .. } => {
            arms.iter().any(|(_, body)| candidate(body))
                || default.as_deref().is_some_and(candidate)
        }
        Assign { val, .. } | Return(Some(val)) => candidate(val),
        _ => false,
    }
}

fn unwrap(mut node: Node<'_>) -> Node<'_> {
    while matches!(
        node.kind(),
        "parenthesized_expression" | "expression_statement"
    ) && node.named_child_count() == 1
    {
        node = node.named_child(0).unwrap();
    }
    node
}

fn stable_input(n: Node<'_>) -> bool {
    matches!(
        n.kind(),
        "identifier"
            | "true"
            | "false"
            | "nil"
            | "null"
            | "integer_literal"
            | "int_literal"
            | "number"
            | "boolean_literal"
    )
}

fn condition<'a>(node: Node<'a>, src: &'a str) -> Option<&'a str> {
    if !matches!(node.kind(), "if_statement" | "if_expression")
        || node.child_by_field_name("initializer").is_some()
        || node.has_error()
    {
        return None;
    }
    let expr = unwrap(node.child_by_field_name("condition")?);
    // Do not assume purity of calls, property access, or arbitrary expressions.
    let simple = match expr.kind() {
        "unary_expression" => expr.child(0)?.kind() == "!" && stable_input(expr.named_child(0)?),
        "binary_expression" => {
            matches!(
                expr.child(1)?.kind(),
                "==" | "!=" | "===" | "!==" | "<" | ">" | "<=" | ">="
            ) && stable_input(expr.child_by_field_name("left")?)
                && stable_input(expr.child_by_field_name("right")?)
        }
        _ => stable_input(expr),
    };
    simple.then(|| node_text(expr, src))
}

fn returns(mut node: Node<'_>) -> bool {
    while matches!(node.kind(), "block" | "statement_block" | "statement_list") {
        let mut cursor = node.walk();
        let Some(first) = node.named_children(&mut cursor).find(|n| !n.is_extra()) else {
            return false;
        };
        node = first;
    }
    matches!(
        unwrap(node).kind(),
        "return_expression" | "return_statement" | "throw_statement"
    )
}

fn inspect(node: Node<'_>, src: &str) -> Option<Guard> {
    let cond = condition(node, src)?;
    let returned_at = if cond == "false" {
        None
    } else {
        let parent = node.parent()?;
        let stmt = if parent.kind() == "expression_statement" {
            parent
        } else {
            node
        };
        if !matches!(
            stmt.parent()?.kind(),
            "block" | "statement_block" | "statement_list"
        ) {
            return None;
        }
        let mut prev = stmt.prev_named_sibling()?;
        while prev.is_extra() {
            prev = prev.prev_named_sibling()?;
        }
        let prev = unwrap(prev);
        if condition(prev, src)? != cond
            || prev.child_by_field_name("alternative").is_some()
            || !returns(prev.child_by_field_name("consequence")?)
        {
            return None;
        }
        Some(prev.start_position().row + 1)
    };
    Some(Guard {
        line: node.start_position().row + 1,
        condition: cond.to_string(),
        returned_at,
    })
}

pub(crate) fn guards(file: &str, source: String) -> Option<Vec<Guard>> {
    let tree = IdentifierLookup::parse(file, source, ParseControl::default())?;
    let mut out = Vec::new();
    let mut cursor = tree.tree.walk();
    loop {
        let node = cursor.node();
        if let Some(guard) = inspect(node, &tree.src) {
            out.push(guard);
        }
        if !node.is_extra() && !node.is_error() && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(out);
            }
        }
    }
}

pub mod bash;
pub mod evidence;
pub mod go;
pub mod guards;
pub mod justfile;
pub mod markdown;
mod php_swift;
pub(crate) use php_swift::swift_target;
pub(crate) mod reuse;
pub mod rust;
pub mod site;
pub mod structure;
pub mod svelte;
pub mod ts_js;

use crate::config::MarkdownConfig;
use crate::ir::{IrNode, LitClass, OpClass, UnOpClass};
use crate::model::{
    BridgeHint, BridgeKind, BridgeRole, Confidence, FileExtract, Language, MarkdownImportRef, Span,
    Symbol, SymbolKind, Visibility,
};
use anyhow::Result;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tree_sitter::{Node, ParseOptions, ParseState, Parser, Point, Tree};

/// Conventional test filename, independent of directory and module gates.
/// A fixture under tests/ may be test-only without being a test suite.
pub fn is_test_filename(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    match ext {
        "go" => stem.ends_with("_test"),
        "py" => stem.ends_with("_test") || stem.starts_with("test_"),
        "rs" => stem.ends_with("_test") || stem.ends_with("_tests") || stem == "tests",
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => {
            stem.ends_with(".test")
                || stem.ends_with("_test")
                || stem.ends_with(".spec")
                || stem.ends_with("_spec")
        }
        "sh" | "bash" => stem
            .split(['.', '-', '_'])
            .any(|part| matches!(part, "test" | "tests")),
        _ => false,
    }
}

/// Test conventions for repository-relative paths. A false result doesn't
/// rule out source-level test gates, notably Rust's `#[cfg(test)]`.
pub fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    let ext = file.rsplit_once('.').map_or("", |(_, ext)| ext);
    let script = matches!(ext, "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "svelte");
    // A page called "tests" is still a production route.
    let mut in_routes = false;
    for dir in lower.rsplit_once('/').map_or("", |(dir, _)| dir).split('/') {
        match dir {
            "routes" if script => in_routes = true,
            "test" | "tests" if !in_routes => return true,
            "__tests__" | "testdata" | "__snapshots__" | "snapshots" => return true,
            "benches" if ext == "rs" => return true,
            "testsupport" if ext == "go" => return true,
            _ => {}
        }
    }
    lower.starts_with("test_")
        || file.ends_with(".snap")
        || is_test_filename(file)
        || (script && (file.contains(".test.") || file.contains(".spec.")))
        || path.ends_with("Test.php")
        || path.ends_with("Tests.swift")
}

/// Returned when cooperative cancellation is triggered during parsing or graph construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelledError;

impl fmt::Display for CancelledError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("operation cancelled")
    }
}

impl std::error::Error for CancelledError {}

/// Returned when a tree-sitter parse exceeds the configured `parse_timeout_micros`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTimeoutError {
    pub file: String,
    pub timeout_micros: u64,
}

impl fmt::Display for ParseTimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tree-sitter parse timed out after {}us on {}",
            self.timeout_micros, self.file
        )
    }
}

impl std::error::Error for ParseTimeoutError {}

/// Cooperative cancellation and per-parse timeout controls for in-process library execution.
#[derive(Clone, Copy, Default)]
pub struct ParseControl<'a> {
    /// Optional cooperative cancellation flag polled during parsing and graph resolution.
    pub cancel: Option<&'a AtomicBool>,
    /// Optional per-parse timeout in microseconds (`None` or `Some(0)` disables).
    pub parse_timeout_micros: Option<u64>,
}

impl<'a> ParseControl<'a> {
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParseFailure {
    Cancelled,
    TimedOut,
    Failed,
}

pub(crate) fn parse_with_control(
    parser: &mut Parser,
    src: &str,
    control: ParseControl<'_>,
) -> std::result::Result<Tree, ParseFailure> {
    if control.is_cancelled() {
        return Err(ParseFailure::Cancelled);
    }
    let timeout_us = control.parse_timeout_micros.filter(|&us| us > 0);
    if control.cancel.is_none() && timeout_us.is_none() {
        return parser.parse(src, None).ok_or(ParseFailure::Failed);
    }
    let deadline = timeout_us.map(|us| Instant::now() + Duration::from_micros(us));
    let mut reason: Option<ParseFailure> = None;
    let bytes = src.as_bytes();
    let mut progress = |_state: &ParseState| {
        if control.is_cancelled() {
            reason = Some(ParseFailure::Cancelled);
            return true;
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            reason = Some(ParseFailure::TimedOut);
            return true;
        }
        false
    };
    let opts = ParseOptions::new().progress_callback(&mut progress);
    let mut input =
        |byte_offset: usize, _pos: Point| -> &[u8] { bytes.get(byte_offset..).unwrap_or(&[]) };
    match parser.parse_with_options(&mut input, None, Some(opts)) {
        Some(tree) => Ok(tree),
        None => {
            parser.reset();
            Err(reason.unwrap_or_else(|| {
                if control.is_cancelled() {
                    ParseFailure::Cancelled
                } else {
                    ParseFailure::Failed
                }
            }))
        }
    }
}

pub(crate) fn parse_failure_to_anyhow(
    err: ParseFailure,
    lang_label: &str,
    rel_path: &str,
    control: ParseControl<'_>,
) -> anyhow::Error {
    match err {
        ParseFailure::Cancelled => CancelledError.into(),
        ParseFailure::TimedOut => ParseTimeoutError {
            file: rel_path.to_string(),
            timeout_micros: control.parse_timeout_micros.unwrap_or(0),
        }
        .into(),
        ParseFailure::Failed => anyhow::anyhow!("failed to parse {} file {}", lang_label, rel_path),
    }
}

// Recognize grammar errors only when the intact surrounding nodes
// carry the relationship (field, type or redirect destination).
// Never forgive an adjacent malformed field, missing token or bad import.
fn supported_recovery(n: Node<'_>, src: &str) -> bool {
    if !n.is_error() {
        return false;
    }
    let (Some(parent), Some(next)) = (n.parent(), n.next_named_sibling()) else {
        return false;
    };
    match (parent.kind(), next.kind()) {
        ("struct_pattern", "field_pattern") => node_text(n, src)
            .strip_prefix("#[cfg(")
            .and_then(|rest| rest.strip_suffix(")]"))
            .is_some_and(|flag| {
                flag.starts_with(|c: char| c.is_ascii_alphabetic())
                    && flag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }),
        // Bash file descriptors can be opened for both reading and
        // writing. Whitespace between the two tokens is not equivalent.
        ("file_redirect", _) => {
            node_text(n, src) == ">"
                && n.prev_sibling()
                    .is_some_and(|prev| prev.kind() == "<" && prev.end_byte() == n.start_byte())
                && parent.child_by_field_name("destination") == Some(next)
        }
        // In a type annotation, import("./flags").Flag[] or Flag["x"]
        // can parse as an intact member followed by a tuple.
        ("type_annotation", "tuple_type")
            if node_text(next, src) == "[]"
                || next.child_count() == 3
                    && next
                        .named_child(0)
                        .is_some_and(|key| key.kind() == "literal_type" && !key.has_error()) =>
        {
            n.named_child(0).is_some_and(|m| {
                m.kind() == "member_expression"
                    && m.byte_range() == n.byte_range()
                    && !m.has_error()
                    && ts_js::imported_type(m, src).is_some()
            })
        }
        _ => false,
    }
}

/// First source line the grammar could not account for.
pub(crate) fn syntax_gap(root: Node<'_>, src: &str) -> Option<usize> {
    if !root.has_error() {
        return None;
    }
    let mut cursor = root.walk();
    loop {
        let n = cursor.node();
        if n.is_missing() || n.is_error() && !supported_recovery(n, src) {
            return Some(n.start_position().row + 1);
        }
        if n.has_error() && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return None;
            }
        }
    }
}

fn syntax_tree(
    lang: Language,
    rel_path: &str,
    src: &str,
    control: ParseControl<'_>,
) -> Option<Tree> {
    let grammar = match lang {
        Language::Go => tree_sitter_go::LANGUAGE,
        Language::Rust => tree_sitter_rust::LANGUAGE,
        Language::TypeScript if ts_js::path_is_tsx(rel_path) => {
            tree_sitter_typescript::LANGUAGE_TSX
        }
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        Language::JavaScript => tree_sitter_javascript::LANGUAGE,
        Language::Bash => tree_sitter_bash::LANGUAGE,
        Language::Php => tree_sitter_php::LANGUAGE_PHP,
        Language::Swift => tree_sitter_swift::LANGUAGE,
        Language::Just | Language::Svelte | Language::JsonSchema | Language::Markdown => {
            return None;
        }
    };
    let mut parser = Parser::new();
    parser.set_language(&grammar.into()).ok()?;
    if lang == Language::Go {
        go::parse(&mut parser, src, control).ok()
    } else {
        parse_with_control(&mut parser, src, control).ok()
    }
}

fn build_line_starts(src: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

/// Syntax lookup for locals and fields without graph nodes.
/// Parse one file once, including Svelte's line-preserving projection.
pub struct IdentifierLookup {
    src: String,
    starts: Vec<usize>,
    tree: Tree,
}

impl IdentifierLookup {
    pub fn parse(rel_path: &str, src: String, control: ParseControl<'_>) -> Option<Self> {
        let lang = crate::walker::detect_language(std::path::Path::new(rel_path))?;
        let (lang, src) = if lang == Language::Svelte {
            (
                Language::TypeScript,
                svelte::typescript_source(rel_path, &src, control)?,
            )
        } else {
            (lang, src)
        };
        let tree = syntax_tree(lang, rel_path, &src, control)?;
        let starts = build_line_starts(&src);
        Some(Self { src, starts, tree })
    }

    fn exact_nodes<'a>(&'a self, name: &'a str, span: Span) -> impl Iterator<Item = Node<'a>> {
        let src = &self.src;
        let start = span
            .start_line
            .checked_sub(1)
            .and_then(|i| self.starts.get(i))
            .copied()
            .unwrap_or(src.len());
        let end = self.starts.get(span.end_line).copied().unwrap_or(src.len());
        src.get(start..end)
            .unwrap_or_default()
            .match_indices(name)
            .take_while(move |_| !name.is_empty())
            .filter_map(move |(offset, _)| {
                let start = start + offset;
                let end = start + name.len();
                let node = self
                    .tree
                    .root_node()
                    .descendant_for_byte_range(start, end)?;
                (node.byte_range() == (start..end)).then_some(node)
            })
    }

    /// Yield exact identifier occurrences in an inclusive, one-based span.
    pub fn lines<'a>(&'a self, query: &'a str, span: Span) -> impl Iterator<Item = usize> + 'a {
        let name = query.rsplit([':', '.']).next().unwrap_or_default();
        let src = &self.src;
        self.exact_nodes(name, span).filter_map(move |mut node| {
            let end = node.end_byte();
            let line = node.start_position().row + 1;
            let kind = node.kind();
            if !(kind.ends_with("identifier")
                || matches!(
                    kind,
                    "shorthand_property_identifier_pattern" | "name" | "variable_name"
                ))
            {
                return None;
            }
            if name == query {
                return Some(line);
            }
            // A formatted receiver can span several lines. In a Rust macro the
            // access is a chain of sibling tokens, not a field expression.
            let matches = |start: Node<'_>| {
                start.start_position().row + 1 >= span.start_line
                    && src[start.start_byte()..end]
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .eq(query.chars())
            };
            let parent = node.parent()?;
            if parent.kind() == "token_tree" {
                while let Some(op) = node
                    .prev_sibling()
                    .filter(|n| matches!(n.kind(), "." | "::"))
                {
                    node = op.prev_sibling()?;
                }
                return matches(node).then_some(line);
            }
            node = parent;
            while node.end_byte() == end {
                if matches(node) {
                    return Some(line);
                }
                node = node.parent()?;
            }
            None
        })
    }
}

pub fn extract_file(
    rel_path: &str,
    lang: Language,
    src: &str,
    blake3_hex: String,
) -> Result<FileExtract> {
    extract_file_with_options(
        rel_path,
        lang,
        src,
        blake3_hex,
        &MarkdownConfig::default(),
        ParseControl::default(),
    )
}

pub fn extract_file_with_config(
    rel_path: &str,
    lang: Language,
    src: &str,
    blake3_hex: String,
    md_cfg: &MarkdownConfig,
) -> Result<FileExtract> {
    extract_file_with_options(
        rel_path,
        lang,
        src,
        blake3_hex,
        md_cfg,
        ParseControl::default(),
    )
}

pub fn extract_file_with_options(
    rel_path: &str,
    lang: Language,
    src: &str,
    blake3_hex: String,
    md_cfg: &MarkdownConfig,
    control: ParseControl<'_>,
) -> Result<FileExtract> {
    extract_observing(rel_path, lang, src, blake3_hex, md_cfg, control, |_| {})
        .map(|(file, _)| file)
}

// Observe only the initial source tree, never recovery parses,
// embedded snippets, module-only scans or generated fragments.
type OnTree<'a> = &'a mut dyn FnMut(&Tree);

pub(crate) fn extract_observing(
    rel_path: &str,
    lang: Language,
    src: &str,
    blake3_hex: String,
    md_cfg: &MarkdownConfig,
    control: ParseControl<'_>,
    mut observe: impl FnMut(structure::Syntax<'_>),
) -> Result<(FileExtract, Option<usize>)> {
    if control.is_cancelled() {
        return Err(CancelledError.into());
    }
    // Coverage also accounts for script regions, which must not be
    // passed to observers expecting a single, complete source tree.
    let mut gap = None;
    let on_tree: OnTree<'_> = &mut |tree| {
        let syntax = structure::Syntax {
            root: tree.root_node(),
            src,
            control,
        };
        gap = syntax.first_gap();
        observe(syntax)
    };
    let mut ext = match lang {
        Language::Php | Language::Swift => {
            php_swift::extract(rel_path, src, blake3_hex, lang, control, on_tree)
        }
        Language::Go => go::extract_observing(rel_path, src, blake3_hex, control, on_tree),
        Language::Rust => rust::extract_items(rel_path, src, blake3_hex, control, false, on_tree),
        Language::TypeScript | Language::JavaScript => ts_js::extract_with_context_inner(
            rel_path,
            src,
            blake3_hex,
            lang,
            ts_js::path_is_tsx(rel_path),
            0,
            None,
            control,
            on_tree,
        ),
        Language::Svelte => {
            svelte::extract_with_recovery(rel_path, src, blake3_hex, control, &mut gap)
        }
        Language::Bash => {
            bash::extract_observing(rel_path, src, blake3_hex, 0, None, control, on_tree)
        }
        Language::Just => justfile::extract_with_control(rel_path, src, blake3_hex, control),
        Language::JsonSchema => extract_json_schema(rel_path, src, blake3_hex),
        Language::Markdown => {
            markdown::extract_with_control(rel_path, src, blake3_hex, md_cfg, control)
        }
    }?;
    if is_generated_source(rel_path, lang, src) {
        ext.is_generated = true;
        for sym in &mut ext.symbols {
            sym.is_generated = true;
        }
    }
    Ok((ext, gap))
}

const GENERATED_HEADER_MAX_LINES: usize = 10;
const GENERATED_HEADER_MAX_BYTES: usize = 1024;

/// Detect whether a source file is auto-generated by checking conservative generated-file
/// extensions (protobuf outputs) and standard generated-file leading comment headers within the
/// first 10 lines / 1 KB of content (stopping at the first non-comment, non-blank source line).
pub fn is_generated_source(rel_path: &str, lang: Language, src: &str) -> bool {
    let lower_path = rel_path.to_ascii_lowercase();
    if lower_path.ends_with(".pb.go")
        || lower_path.ends_with(".pb.gw.go")
        || lower_path.ends_with(".pb.rs")
        || lower_path.ends_with(".pb.ts")
        || lower_path.ends_with(".pb.js")
    {
        return true;
    }

    let allows_c_comments = matches!(
        lang,
        Language::Go
            | Language::Rust
            | Language::TypeScript
            | Language::JavaScript
            | Language::Php
            | Language::Swift
    );
    let allows_hash_comments = matches!(lang, Language::Bash | Language::Just | Language::Php);
    let allows_html_comments = matches!(lang, Language::Svelte | Language::Markdown);

    let mut header_comments = String::new();
    let mut bytes_seen = 0usize;
    let mut in_block_comment = false;
    let mut in_html_comment = false;
    let mut in_yaml_frontmatter = false;
    let mut saw_non_empty = false;

    for (idx, raw_line) in src.lines().take(GENERATED_HEADER_MAX_LINES).enumerate() {
        if bytes_seen >= GENERATED_HEADER_MAX_BYTES {
            break;
        }
        let line = if idx == 0 {
            raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        let remaining = GENERATED_HEADER_MAX_BYTES - bytes_seen;
        let slice = if line.len() <= remaining {
            line
        } else {
            let mut end = remaining;
            while end > 0 && !line.is_char_boundary(end) {
                end -= 1;
            }
            &line[..end]
        };
        bytes_seen += slice.len().saturating_add(1);

        let trimmed = slice.trim();
        if trimmed.is_empty() || (!saw_non_empty && lang == Language::Php && trimmed == "<?php") {
            continue;
        }
        if in_yaml_frontmatter {
            if trimmed == "---" || trimmed == "..." {
                in_yaml_frontmatter = false;
            }
            continue;
        }
        if !saw_non_empty && lang == Language::Markdown && trimmed == "---" {
            in_yaml_frontmatter = true;
            saw_non_empty = true;
            continue;
        }
        saw_non_empty = true;

        let comment_text: Option<&str> = if in_block_comment {
            if let Some(end) = trimmed.find("*/") {
                in_block_comment = false;
                Some(&trimmed[..end])
            } else {
                Some(trimmed)
            }
        } else if in_html_comment {
            if let Some(end) = trimmed.find("-->") {
                in_html_comment = false;
                Some(&trimmed[..end])
            } else {
                Some(trimmed)
            }
        } else if allows_c_comments && let Some(rest) = trimmed.strip_prefix("//") {
            Some(rest)
        } else if idx == 0 && trimmed.starts_with("#!") {
            continue;
        } else if allows_hash_comments && let Some(rest) = trimmed.strip_prefix('#') {
            Some(rest)
        } else if allows_c_comments && let Some(rest) = trimmed.strip_prefix("/*") {
            if let Some(end) = rest.find("*/") {
                Some(&rest[..end])
            } else {
                in_block_comment = true;
                Some(rest)
            }
        } else if allows_html_comments && let Some(rest) = trimmed.strip_prefix("<!--") {
            if let Some(end) = rest.find("-->") {
                Some(&rest[..end])
            } else {
                in_html_comment = true;
                Some(rest)
            }
        } else {
            // Stop at the first non-comment, non-blank source line so comment-like lines
            // inside multiline raw strings, template literals, or Markdown headings are ignored.
            break;
        };

        if let Some(text) = comment_text {
            header_comments.push_str(&text.to_ascii_lowercase());
            header_comments.push('\n');
        }
    }

    if header_comments.is_empty() {
        return false;
    }

    if contains_at_generated_token(&header_comments)
        || (lang == Language::Rust
            && header_comments.lines().any(|l| {
                l.trim()
                    .starts_with("automatically generated by rust-bindgen")
            }))
        || header_comments.contains("this file is auto-generated")
        || header_comments.contains("this file was auto-generated")
        || header_comments.contains("this file is autogenerated")
        || header_comments.contains("this file was autogenerated")
        || header_comments.contains("this file is automatically generated")
        || header_comments.contains("this file was automatically generated")
    {
        return true;
    }

    let has_do_not_edit = header_comments.contains("do not edit")
        || header_comments.contains("don't edit")
        || header_comments.contains("do not modify");
    let has_generated_phrase = header_comments.contains("code generated")
        || header_comments.contains("generated by")
        || header_comments.contains("generated from")
        || header_comments.contains("generated code")
        || header_comments.contains("auto-generated")
        || header_comments.contains("autogenerated")
        || header_comments.contains("automatically generated")
        || header_comments.contains("file is generated")
        || header_comments.contains("file was generated");

    has_do_not_edit && has_generated_phrase
}

fn contains_at_generated_token(haystack: &str) -> bool {
    const NEEDLE: &str = "@generated";
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(NEEDLE) {
        let pos = start + rel;
        let before_ok =
            pos == 0 || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_');
        let after = pos + NEEDLE.len();
        let after_ok =
            after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
        if before_ok && after_ok {
            return true;
        }
        start = pos + NEEDLE.len();
    }
    false
}

pub fn make_symbol_id(file: &str, qualified_name: &str, start_line: usize) -> String {
    format!("{}::{}@{}", file, qualified_name, start_line)
}

pub fn node_text<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

pub fn node_span(node: Node<'_>, line_offset: usize) -> Span {
    let start = node.start_position();
    let end = node.end_position();
    let end_row = if end.column == 0 && end.row > start.row {
        end.row - 1
    } else {
        end.row
    };
    Span {
        start_line: start.row + 1 + line_offset,
        end_line: end_row + 1 + line_offset,
    }
}

pub fn map_binop(op: &str) -> OpClass {
    match op.trim() {
        "+" => OpClass::Add,
        "-" => OpClass::Sub,
        "*" => OpClass::Mul,
        "/" => OpClass::Div,
        "%" => OpClass::Mod,
        "==" | "===" => OpClass::Eq,
        "!=" | "!==" => OpClass::Neq,
        "<" => OpClass::Lt,
        "<=" => OpClass::Le,
        ">" => OpClass::Gt,
        ">=" => OpClass::Ge,
        "&&" => OpClass::And,
        "||" => OpClass::Or,
        "&" => OpClass::BitAnd,
        "|" => OpClass::BitOr,
        "^" => OpClass::BitXor,
        "<<" => OpClass::Shl,
        ">>" => OpClass::Shr,
        _ => OpClass::Other,
    }
}

pub fn map_unop(op: &str) -> UnOpClass {
    match op.trim() {
        "!" | "not" => UnOpClass::Not,
        "-" => UnOpClass::Neg,
        "*" => UnOpClass::Deref,
        "&" => UnOpClass::Ref,
        _ => UnOpClass::Other,
    }
}

/// Treat a static string as one value. When a string contains executable
/// expressions, visit the children and preserve just the literal segments.
fn text_literal(n: Node<'_>) -> bool {
    if !n.is_named() {
        return false;
    }
    match n.kind() {
        "string_literal"
        | "interpreted_string_literal"
        | "raw_string"
        | "ansi_c_string"
        | "raw_string_literal_expression" => true,
        "line_string_literal" | "multi_line_string_literal" | "raw_string_literal" => {
            n.child_by_field_name("interpolation").is_none()
        }
        "template_string" | "string" | "encapsed_string" | "heredoc_body" => {
            let mut cursor = n.walk();
            n.named_children(&mut cursor).all(|child| {
                matches!(
                    child.kind(),
                    "string_fragment" | "string_content" | "escape_sequence" | "heredoc_content"
                )
            })
        }
        "string_fragment"
        | "string_content"
        | "heredoc_content"
        | "line_str_text"
        | "multi_line_str_text"
        | "raw_str_part"
        | "raw_str_end_part" => true,
        _ => false,
    }
}

pub fn literal_node(raw: &str) -> IrNode {
    IrNode::Lit(LitClass::Exact(raw.trim().to_string()))
}

/// Detect wire/JSON-RPC method literals like "turn/completed", "thread/start", "item/fileChange/..."
pub fn looks_like_wire_method(s: &str) -> bool {
    let inner = s
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_matches('`');
    if inner.len() < 4 || inner.len() > 80 {
        return false;
    }
    if inner.contains(' ')
        || inner.contains("://")
        || inner.starts_with('/')
        || inner.starts_with('.')
    {
        return false;
    }
    // Must contain '/' separating alphanumeric/camelCase segments, e.g. "turn/completed" or "account/login/start"
    let parts: Vec<&str> = inner.split('/').collect();
    if parts.len() < 2 || parts.len() > 4 {
        return false;
    }
    // Exclude common MIME types / file paths with extensions
    if parts.last().is_some_and(|p| p.contains('.')) {
        return false;
    }
    let first = parts[0];
    if matches!(
        first,
        "application"
            | "text"
            | "image"
            | "audio"
            | "video"
            | "multipart"
            | "font"
            | "usr"
            | "etc"
            | "var"
            | "tmp"
            | "bin"
            | "dev"
            | "home"
            | "proc"
            | "sys"
    ) {
        return false;
    }
    parts.iter().all(|p| {
        !p.is_empty()
            && p.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

pub fn strip_quotes(s: &str) -> String {
    s.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_matches('`')
        .to_string()
}

fn extract_json_schema(rel_path: &str, src: &str, blake3_hex: String) -> Result<FileExtract> {
    let total_lines = src.lines().count().max(1);
    let (sym_start, sym_end) = {
        let mut first = None;
        let mut last = None;
        for (idx, line) in src.lines().enumerate() {
            if !line.trim().is_empty() {
                let ln = idx + 1;
                if first.is_none() {
                    first = Some(ln);
                }
                last = Some(ln);
            }
        }
        match (first, last) {
            (Some(s), Some(e)) => (s, e),
            _ => (1, 1),
        }
    };
    let mut symbols = Vec::new();
    let mut bridges = Vec::new();
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(src)
        && let Some(title) = val.get("title").and_then(|v| v.as_str())
    {
        let sym_id = make_symbol_id(rel_path, title, sym_start);
        symbols.push(Symbol {
            id: sym_id.clone(),
            name: title.to_string(),
            qualified_name: title.to_string(),
            kind: SymbolKind::WireContract,
            lang: Language::JsonSchema,
            file: rel_path.to_string(),
            span: Span {
                start_line: sym_start,
                end_line: sym_end,
            },
            visibility: Visibility::Public,
            is_test: false,
            is_entrypoint: true,
            is_dynamic_candidate: false,
            is_generated: false,
            package_or_module: "schema".to_string(),
        });
        bridges.push(BridgeHint {
            from_symbol_id: sym_id.clone(),
            bridge_kind: BridgeKind::WireContract,
            key: format!("type:{}", title),
            role: BridgeRole::Producer,
            line: sym_start,
            confidence: Confidence::Resolved,
        });
        // Collect any const method strings in JSON schema
        collect_json_wire_methods(&val, &sym_id, &mut bridges);
    }
    Ok(FileExtract {
        file: rel_path.to_string(),
        lang: Language::JsonSchema,
        blake3: blake3_hex,
        package_or_module: "schema".to_string(),
        is_test_file: false,
        is_generated: false,
        imports: Vec::new(),
        symbols,
        refs: Vec::new(),
        bridges,
        ir_funcs: Vec::new(),
        interface_methods: std::collections::HashMap::new(),
        embedded_types: std::collections::HashMap::new(),
        struct_fields: std::collections::HashMap::new(),
        func_return_types: std::collections::HashMap::new(),
        trait_impls: Vec::new(),
        impl_macros: Vec::new(),
        cfg_gated_symbols: std::collections::HashMap::new(),
        go_build_tags: Vec::new(),
        go_blank_var_assertions: Vec::new(),
        go_method_signatures: Default::default(),
        type_aliases: std::collections::HashMap::new(),
        rust_uses: Vec::new(),
        rust_mod_paths: Vec::new(),
        rust_macro_defs: std::collections::HashMap::new(),
        rust_top_level_macros: Vec::new(),
        symbol_mod_scopes: std::collections::HashMap::new(),
        func_callback_params: std::collections::HashMap::new(),
        ts_star_reexports: Vec::new(),
        wails_binds: Vec::new(),
        total_lines,
        doc_refs: Vec::new(),
        doc_units: Vec::new(),
        md_imports: Vec::new(),
    })
}

pub(crate) fn is_markdown_path(s: &str) -> bool {
    let clean = s.split(['?', '#']).next().unwrap_or(s);
    let lower = clean.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn find_enclosing_or_next_symbol(symbols: &[Symbol], line: usize) -> Option<String> {
    let enclosing = symbols
        .iter()
        .filter(|s| s.span.start_line <= line && line <= s.span.end_line)
        .min_by_key(|s| s.span.end_line.saturating_sub(s.span.start_line));
    if let Some(s) = enclosing {
        return Some(s.id.clone());
    }
    symbols
        .iter()
        .filter(|s| s.span.start_line >= line)
        .min_by_key(|s| s.span.start_line)
        .map(|s| s.id.clone())
}

pub(crate) fn extract_go_md_imports(src: &str, symbols: &[Symbol]) -> Vec<MarkdownImportRef> {
    let mut out = Vec::new();
    for (idx, line) in src.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("//go:embed") {
            // Go requires whitespace immediately after //go:embed
            if !rest.starts_with([' ', '\t']) {
                continue;
            }
            let line_num = idx + 1;
            for pat in parse_go_embed_patterns(rest) {
                if !pat.is_empty() {
                    out.push(MarkdownImportRef {
                        from_symbol_id: find_enclosing_or_next_symbol(symbols, line_num),
                        raw_path: pat,
                        line: line_num,
                        confidence: Confidence::Exact,
                    });
                }
            }
        }
    }
    out
}

/// Tokenize a `//go:embed` directive argument list, respecting Go double-quoted (`"..."`)
/// and raw backtick-quoted (`` `...` ``) patterns that may contain spaces.
fn parse_go_embed_patterns(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = rest.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut buf = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(esc) = chars.next() {
                        match esc {
                            'n' => buf.push('\n'),
                            't' => buf.push('\t'),
                            'r' => buf.push('\r'),
                            '\\' => buf.push('\\'),
                            '"' => buf.push('"'),
                            other => {
                                buf.push('\\');
                                buf.push(other);
                            }
                        }
                    }
                } else if c == '"' {
                    closed = true;
                    break;
                } else {
                    buf.push(c);
                }
            }
            if closed && !buf.is_empty() {
                out.push(buf);
            }
        } else if ch == '`' {
            chars.next();
            let mut buf = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '`' {
                    closed = true;
                    break;
                }
                buf.push(c);
            }
            if closed && !buf.is_empty() {
                out.push(buf);
            }
        } else {
            let mut buf = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                buf.push(c);
                chars.next();
            }
            if !buf.is_empty() {
                out.push(buf);
            }
        }
    }
    out
}

pub(crate) fn extract_ts_md_imports(
    imports: &[String],
    src: &str,
    line_offset: usize,
    owner_symbol_id: Option<&str>,
) -> Vec<MarkdownImportRef> {
    let mut out = Vec::new();
    for imp in imports {
        let clean = imp.split(['?', '#']).next().unwrap_or(imp);
        if !is_markdown_path(clean) {
            continue;
        }
        let line = src
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(imp.as_str()) || l.contains(clean))
            .map(|(i, _)| i + 1 + line_offset)
            .unwrap_or(1 + line_offset);
        out.push(MarkdownImportRef {
            from_symbol_id: owner_symbol_id.map(str::to_string),
            raw_path: clean.to_string(),
            line,
            confidence: Confidence::Exact,
        });
    }
    out
}

fn collect_json_wire_methods(val: &serde_json::Value, sym_id: &str, out: &mut Vec<BridgeHint>) {
    match val {
        serde_json::Value::String(s) => {
            if looks_like_wire_method(s) {
                out.push(BridgeHint {
                    from_symbol_id: sym_id.to_string(),
                    bridge_kind: BridgeKind::WireContract,
                    key: format!("rpc:{}", s),
                    role: BridgeRole::Producer,
                    line: 1,
                    confidence: Confidence::Resolved,
                });
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_json_wire_methods(item, sym_id, out);
            }
        }
        serde_json::Value::Object(map) => {
            for v in map.values() {
                collect_json_wire_methods(v, sym_id, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_path_conventions() {
        assert!(is_test_path("src/foo_test.go"));
        assert!(is_test_path("tests/integration.rs"));
        assert!(is_test_path("app/src/lib/a.test.ts"));
        assert!(!is_test_path("codex-rs/core/src/lib.rs"));
        assert!(is_test_path("runtime/foo.test.mjs"));
        assert!(is_test_path("runtime/foo.spec.mjs"));
        assert!(is_test_path("pkg/bar.test.cjs"));
        assert!(is_test_path("pkg/bar.spec.cjs"));
        assert!(is_test_path("server/testdata/fixture.json"));
        assert!(is_test_path("testdata/input.txt"));
        assert!(is_test_path("web/src/__snapshots__/app.snap"));
        assert!(is_test_path("crates/core/snapshots/foo.txt"));
        assert!(is_test_path("crates/core/foo.snap"));
        assert!(!is_test_path("crates/core/src/snapshot_manager.rs"));
        assert!(!is_test_path("src/contests.rs"));
        assert!(!is_test_path("src/fixtures.rs"));
        assert!(!is_test_path("src/routes/tests/+page.ts"));
        assert!(is_test_path("tests/routes/+page.ts"));
    }

    #[test]
    fn node_span_trims_exclusive_column_zero_end_row() {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_bash::LANGUAGE.into())
            .unwrap();
        let src = "echo hello\n";
        let tree = parser.parse(src, None).unwrap();
        let root = tree.root_node();
        assert_eq!(root.start_position().row, 0);
        assert_eq!(root.end_position().row, 1);
        assert_eq!(root.end_position().column, 0);
        assert_eq!(
            node_span(root, 0),
            Span {
                start_line: 1,
                end_line: 1
            }
        );
        assert_eq!(
            node_span(root, 10),
            Span {
                start_line: 11,
                end_line: 11
            }
        );

        let multi_src = "echo one\necho two\n";
        let multi_tree = parser.parse(multi_src, None).unwrap();
        let multi_root = multi_tree.root_node();
        assert_eq!(multi_root.end_position().row, 2);
        assert_eq!(multi_root.end_position().column, 0);
        assert_eq!(
            node_span(multi_root, 0),
            Span {
                start_line: 1,
                end_line: 2
            }
        );
    }

    #[test]
    fn extract_json_schema_ignores_leading_and_trailing_blank_lines() {
        let one_line = "{\"title\":\"Order\",\"type\":\"object\"}\n\n";
        let ext = extract_json_schema("order.schema.json", one_line, String::new()).unwrap();
        assert_eq!(ext.total_lines, 2);
        assert_eq!(ext.symbols.len(), 1);
        assert_eq!(
            ext.symbols[0].span,
            Span {
                start_line: 1,
                end_line: 1
            }
        );

        let padded = "\n{\n  \"title\": \"User\",\n  \"type\": \"object\"\n}\n\n";
        let ext2 = extract_json_schema("user.schema.json", padded, String::new()).unwrap();
        assert_eq!(ext2.total_lines, 6);
        assert_eq!(
            ext2.symbols[0].span,
            Span {
                start_line: 2,
                end_line: 5
            }
        );
    }

    #[test]
    fn is_generated_source_detects_standard_headers_and_avoids_false_positives() {
        assert!(is_generated_source(
            "internal/web/uc/types/foo.go",
            Language::Go,
            "// Code generated by protoc-gen-go. DO NOT EDIT.\npackage types\n"
        ));
        assert!(is_generated_source(
            "internal/web/config/constants.go",
            Language::Go,
            "// Generated by tools/gen-constants. DO NOT EDIT.\npackage config\n"
        ));
        assert!(is_generated_source(
            "tools/frsip_server/pkg/types/server_info.go",
            Language::Go,
            "// Code generated by schema-gen\n// DO NOT EDIT\npackage types\n"
        ));
        assert!(is_generated_source(
            "src/api.ts",
            Language::TypeScript,
            "/*\n * Auto-generated by openapi.\n * Do not edit.\n */\nexport const x = 1;\n"
        ));
        assert!(is_generated_source(
            "src/bindings.rs",
            Language::Rust,
            "// @generated\npub fn generated() {}\n"
        ));
        assert!(is_generated_source(
            "proto/api.pb.go",
            Language::Go,
            "package proto\n"
        ));
        assert!(is_generated_source(
            "scripts/gen.sh",
            Language::Bash,
            "#!/usr/bin/env bash\n# Generated by build. DO NOT EDIT.\necho hi\n"
        ));
        assert!(is_generated_source(
            "docs/api.md",
            Language::Markdown,
            "<!-- Code generated by docgen. DO NOT EDIT. -->\n# API\n"
        ));

        // Negative cases: hand-written files must not be misclassified
        assert!(!is_generated_source(
            "src/types_gen.go",
            Language::Go,
            "// Package gen creates types.\npackage gen\n"
        ));
        assert!(!is_generated_source(
            "src/ids.go",
            Language::Go,
            "// Package ids handles auto-generated IDs.\npackage ids\n"
        ));
        assert!(!is_generated_source(
            "src/wrapper.go",
            Language::Go,
            "// Package wrapper wraps APIs auto-generated by protoc.\npackage wrapper\n"
        ));
        assert!(!is_generated_source(
            "src/detector.go",
            Language::Go,
            "package detector\nconst marker = \"// Code generated by foo. DO NOT EDIT.\"\n"
        ));
        assert!(!is_generated_source(
            "src/generator.go",
            Language::Go,
            "package gen\nconst tmpl = `\n// Code generated by gen. DO NOT EDIT.\npackage out\n`\n"
        ));
        assert!(!is_generated_source(
            "docs/notes.md",
            Language::Markdown,
            "# Code generated by foo. DO NOT EDIT.\nHandwritten doc.\n"
        ));
        assert!(!is_generated_source(
            "src/late_comment.go",
            Language::Go,
            "package main\n\n\n\n\n\n\n\n\n\n\n// Code generated by foo. DO NOT EDIT.\n"
        ));
    }
}

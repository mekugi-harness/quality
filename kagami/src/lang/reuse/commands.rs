//! Recipe and shell dependencies already have command sites in the extract.
//! Do not mistake a quoted argument, a comment or a help string for a call.
use super::{Helper, build_line_starts};
use crate::model::{EdgeKind, FileExtract, Language, SymbolKind};
use rustc_hash::FxHashMap;

pub(super) fn helpers<'a>(ext: &'a FileExtract, src: &str, uses: &[String]) -> Vec<Helper<'a>> {
    let starts = build_line_starts(src);
    let mut calls = FxHashMap::default();
    for r in &ext.refs {
        if matches!(r.kind, EdgeKind::Calls | EdgeKind::RecipeDep) {
            calls
                .entry(&r.from_symbol_id)
                .or_insert_with(Vec::new)
                .push(r);
        }
    }
    ext.symbols
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Recipe))
        .filter_map(|s| {
            let sites = calls.get(&s.id)?;
            if uses
                .iter()
                .any(|op| !sites.iter().any(|r| r.target_name == *op))
            {
                return None;
            }
            let line = sites
                .iter()
                .find(|r| uses.first().is_none_or(|op| *op == r.target_name))?
                .line;
            let start = *starts.get(s.span.start_line - 1)?;
            let end = starts.get(s.span.end_line).copied().unwrap_or(src.len());
            let source = src.get(start..end)?.trim_end();
            let header = source.lines().next()?.trim_start();
            let signature = if ext.lang == Language::Just {
                if header.starts_with("alias ") {
                    return None;
                }
                header
            } else {
                header
                    .split_once('{')
                    .map_or(header, |(head, _)| head.trim_end())
            };
            // No type declarations. Require identical parameters, dependency
            // lists, command arguments, expansions and effects, not a high IR score.
            let declaration = source.trim_start();
            let declaration = match ext.lang {
                Language::Bash => declaration
                    .strip_prefix("function ")
                    .unwrap_or(declaration)
                    .trim_start(),
                _ => declaration.trim_start_matches('@'),
            };
            let body = declaration.strip_prefix(&s.name)?;
            if uses.is_empty() && sites.len() == 1 && !body.contains('$') && !body.contains("{{") {
                return None;
            }
            let local = ext.lang == Language::Bash
                && ext.symbols.iter().any(|outer| {
                    outer.kind == SymbolKind::Function
                        && outer.span.start_line < s.span.start_line
                        && s.span.start_line <= outer.span.end_line
                });
            let key = *blake3::hash(body.as_bytes()).as_bytes();
            Some(Helper {
                owner: Some(s),
                name: s.name.clone(),
                signature: signature.to_string(),
                span: s.span,
                typed: false,
                nominal: Vec::new(),
                local,
                default_export: false,
                instance: false,
                calls: sites.iter().map(|r| r.target_name.clone()).collect(),
                line,
                snippet: src
                    .get(*starts.get(line - 1)?..)?
                    .lines()
                    .next()?
                    .trim()
                    .chars()
                    .take(160)
                    .collect(),
                contract: key,
                body: key,
                body_bytes: start..end,
                body_line: s.span.start_line,
            })
        })
        .collect()
}

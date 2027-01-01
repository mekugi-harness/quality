use crate::model::{
    BridgeKind, BridgeRole, Confidence, Edge, EdgeKind, FileExtract, Language, Symbol, SymbolKind,
};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct Member<'a> {
    id: &'a str,
    lang: Language,
    file: &'a str,
    role: BridgeRole,
    line: usize,
    confidence: Confidence,
}

pub fn materialize_bridges(
    extracts: &[FileExtract],
    symbols: &HashMap<String, Symbol>,
    edges: &mut Vec<Edge>,
) {
    materialize(extracts, symbols, edges, None)
}

pub(super) fn materialize(
    extracts: &[FileExtract],
    symbols: &HashMap<String, Symbol>,
    edges: &mut Vec<Edge>,
    mut sites: Option<&mut crate::cache::SiteIndex>,
) {
    // Group bridge hints by (BridgeKind, normalized key)
    let mut groups: HashMap<_, Vec<Member<'_>>> = HashMap::new();

    for ext in extracts {
        for hint in &ext.bridges {
            if !symbols.contains_key(&hint.from_symbol_id) {
                continue;
            }
            let norm_key = normalize_bridge_key(hint.bridge_kind, &hint.key);
            if norm_key.is_empty() {
                continue;
            }
            groups
                .entry((hint.bridge_kind, norm_key))
                .or_default()
                .push(Member {
                    id: &hint.from_symbol_id,
                    lang: ext.lang,
                    file: &ext.file,
                    role: hint.role,
                    line: hint.line,
                    confidence: hint.confidence,
                });
        }
    }

    // Also auto-register Go/Rust binary entrypoints (main functions) as ExecTarget producers
    for sym in symbols.values() {
        if sym.is_entry_root()
            && sym.name == "main"
            && let Some((dir, _)) = sym.file.rsplit_once('/')
        {
            let producer = Member {
                id: &sym.id,
                lang: sym.lang,
                file: &sym.file,
                role: BridgeRole::Producer,
                line: sym.span.start_line,
                confidence: Confidence::Resolved,
            };
            groups
                .entry((BridgeKind::ExecTarget, dir.to_owned()))
                .or_default()
                .push(producer);
            if let Some(leaf) = dir.rsplit('/').next()
                && !matches!(leaf, "src" | "bin" | "cmd")
            {
                groups
                    .entry((BridgeKind::ExecTarget, leaf.to_owned()))
                    .or_default()
                    .push(Member {
                        confidence: Confidence::Heuristic,
                        ..producer
                    });
            }
        }
    }

    let mut links = Vec::new();
    for ((kind, key), members) in &mut groups {
        // Count non-Markdown (code) members separately so heavy documentation mentions
        // never push a bridge group past the cutoff and suppress code-to-code edges.
        let code_members = members
            .iter()
            .filter(|member| member.lang != Language::Markdown)
            .count();
        if code_members > 64 {
            continue;
        }
        // Drop capped Markdown consumers BEFORE the nested pair loop to avoid O(M^2) scans.
        if members.len() - code_members > 64 {
            members.retain(|member| member.lang != Language::Markdown);
        }
        if members.len() < 2 {
            continue;
        }
        // Wire and environment bridges are cross-language; exec targets may share a language.
        // Several declarations for a key can identify the same endpoint.
        // Keep the strongest evidence per use site of this contract.
        members.sort_by_key(|m| Reverse(m.confidence));
        let mut seen = HashSet::new();
        for from in members.iter().filter(|m| m.role != BridgeRole::Producer) {
            for to in members.iter().filter(|m| m.role != BridgeRole::Consumer) {
                let cross_lang = from.lang != to.lang;
                if from.id != to.id
                    && (cross_lang || *kind == BridgeKind::ExecTarget)
                    && seen.insert((from.id, to.id, from.line))
                {
                    links.push((
                        Reverse(from.confidence.min(to.confidence)),
                        from.file,
                        from.line,
                        from.id,
                        to.id,
                        *kind,
                        key.as_str(),
                        cross_lang,
                    ));
                }
            }
        }
    }
    // Traversal and live proofs use the first edge. Don't let hash order
    // choose the contract or the path: strongest, then first source site.
    links.sort_unstable();
    let mut first = HashMap::new();
    for (Reverse(confidence), file, line, from, to, kind, key, cross_lang) in links {
        let index = *first.entry((from, to, kind)).or_insert(edges.len());
        if index != edges.len() {
            if let Some(sites) = sites.as_deref_mut() {
                sites.extra_bridges.entry(index as u32).or_default().push((
                    line as u32,
                    confidence,
                    format!("{kind:?}:{key}"),
                ));
            }
            continue;
        }
        edges.push(Edge {
            from: from.to_owned(),
            to: to.to_owned(),
            kind: match kind {
                BridgeKind::WireContract => EdgeKind::WireRpc,
                BridgeKind::ExecTarget => EdgeKind::CliExec,
                BridgeKind::EnvKey => EdgeKind::EnvRef,
            },
            confidence,
            file: file.to_owned(),
            line,
            cross_lang,
            via_bridge: Some(format!("{kind:?}:{key}")),
        });
    }
}

fn normalize_bridge_key(kind: BridgeKind, raw: &str) -> String {
    let t = raw.trim();
    match kind {
        BridgeKind::WireContract => t.to_string(),
        BridgeKind::ExecTarget => t.trim_start_matches("./").to_string(),
        BridgeKind::EnvKey => t.to_string(),
    }
}

pub fn is_virtual_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::WireContract | SymbolKind::ExecTarget | SymbolKind::EnvKey
    )
}

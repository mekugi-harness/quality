//! Actionable source evidence layered on the existing traversal. Caller
//! locations are use sites; a file anchor is never a symbol reference.
use super::blast::{BlastOptions, BlastRadiusReport, Direction, Trace, Traversal};
use crate::cache::{QuerySnapshot, UnresolvedMember};
use crate::lang::site::{SiteLookup, Use};
use crate::model::{Confidence, EdgeKind, Language, Symbol, SymbolKind};
use anyhow::Result;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Location {
    pub file: String,
    pub line: usize,
    pub symbol: String,
}

impl From<&Symbol> for Location {
    fn from(s: &Symbol) -> Self {
        Self {
            file: s.file.clone(),
            line: s.span.start_line,
            symbol: s.qualified_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    Production,
    Test,
    Documentation,
    Generated,
}

impl From<&Symbol> for Audience {
    fn from(s: &Symbol) -> Self {
        if s.lang == Language::Markdown {
            Self::Documentation
        } else if s.is_generated {
            Self::Generated
        } else if s.is_test {
            Self::Test
        } else {
            Self::Production
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Consumer {
    pub owner: Location,
    pub target: String,
    pub lines: Vec<u32>,
    pub audience: Audience,
    pub relation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_bridge: Option<String>,
    pub confidence: Confidence,
}

#[derive(Debug, Serialize)]
pub struct Sibling {
    #[serde(flatten)]
    pub location: Location,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct Indirect {
    pub owner: Location,
    pub via: Location,
    pub first_hop: Location,
    /// Weakest edge in the path, not just the last edge visited.
    pub confidence: Confidence,
}

#[derive(Debug, Serialize)]
pub struct Impact {
    #[serde(flatten)]
    pub report: BlastRadiusReport,
    pub consumers: Vec<Consumer>,
    pub siblings: Vec<Sibling>,
    pub indirect: Vec<Indirect>,
    pub unresolved: Vec<Location>,
    #[serde(flatten)]
    pub gaps: crate::cache::SourceGaps,
}

impl QuerySnapshot {
    pub fn source_gaps(&self) -> &crate::cache::SourceGaps {
        &self.sites.gaps
    }

    fn edge_sites(&self, edge: usize) -> impl Iterator<Item = (u32, Confidence, Option<&str>)> {
        let start = self
            .sites
            .repeats
            .partition_point(|&(e, _, _)| (e as usize) < edge);
        self.uses_at(edge, &self.sites.repeats[start..])
    }

    // Random access for a single impact query, or a moving cursor over
    // all graph edges for a whole-snapshot scan.
    pub(super) fn uses_at<'a>(
        &'a self,
        edge: usize,
        repeats: &'a [(u32, u32, Confidence)],
    ) -> impl Iterator<Item = (u32, Confidence, Option<&'a str>)> {
        let first = &self.graph.edges[edge];
        let bridge = first
            .via_bridge
            .map(|i| self.graph.bridges[i as usize].as_str());
        let contracts = bridge.and_then(|_| self.sites.extra_bridges.get(&(edge as u32)));
        std::iter::once((first.line, first.confidence, bridge))
            .chain(
                repeats
                    .iter()
                    .take_while(move |&&(e, _, _)| e as usize == edge)
                    .map(move |&(_, line, confidence)| (line, confidence, bridge)),
            )
            .chain(
                contracts
                    .into_iter()
                    .flatten()
                    .map(|(line, confidence, key)| (*line, *confidence, Some(key.as_str()))),
            )
    }
}

/// Source text belongs to the caller. Only load files with a direct use
/// requiring syntactic disambiguation, once per batch.
pub struct ImpactIndex<'a, F> {
    opts: &'a BlastOptions,
    traversal: Traversal<'a>,
    unresolved: FxHashMap<(Language, &'a str, &'a str), Vec<&'a UnresolvedMember>>,
    uses: UseEvidence<'a, F>,
}

struct UseEvidence<'a, F> {
    snap: &'a QuerySnapshot,
    read: F,
    syntax: FxHashMap<String, Option<SiteLookup>>,
    arities: FxHashMap<u32, Option<usize>>,
    skipped: BTreeSet<String>,
    excluded: FxHashSet<(usize, u32)>,
}

impl<F: Fn(&str) -> Option<String>> UseEvidence<'_, F> {
    fn lookup(&mut self, owner: &Symbol) -> Option<&SiteLookup> {
        if matches!(
            owner.lang,
            Language::Just | Language::Markdown | Language::JsonSchema
        ) {
            return None;
        }
        let path = &owner.file;
        let lookup = self
            .syntax
            .entry(path.clone())
            .or_insert_with(|| SiteLookup::parse(owner, self.snap.read_code(&self.read, path)?));
        if lookup.is_none() {
            self.skipped.insert(path.clone());
        }
        lookup.as_ref()
    }

    fn roles(&mut self, owner: &Symbol, target: &Symbol, edge: usize, line: u32) -> Vec<Use> {
        let snap = self.snap;
        let bindings = snap.sites.bindings(edge as u32, line);
        self.lookup(owner)
            .map(|tree| tree.uses(owner, target, line as usize, bindings))
            .unwrap_or_default()
    }

    // Check both directions before queuing indirect paths. A resolved
    // call with stale arguments is still a consumer, unlike a guess
    // based solely on a matching method name.
    fn first_step(&mut self, index: usize) -> Option<Confidence> {
        let snap = self.snap;
        let edge = &snap.graph.edges[index];
        if edge.kind != EdgeKind::Calls {
            return snap.edge_sites(index).map(|(_, level, _)| level).max();
        }
        let target = &snap.graph.symbols[edge.to as usize];
        let caller = &snap.graph.symbols[edge.from as usize];
        let mut best = None;
        for (line, confidence, _) in snap.edge_sites(index) {
            if confidence == Confidence::Heuristic
                && target.lang == Language::Rust
                && target.kind == SymbolKind::Method
            {
                let arity = match self.arities.get(&edge.to) {
                    Some(value) => *value,
                    None => {
                        if let Some(syntax) = self.lookup(target) {
                            let value = syntax.rust_method_arity(target);
                            self.arities.insert(edge.to, value);
                            value
                        } else {
                            None
                        }
                    }
                };
                if let Some(arity) = arity
                    && self
                        .lookup(caller)
                        .is_some_and(|s| s.excludes_rust_call(&target.name, line as usize, arity))
                {
                    self.excluded.insert((index, line));
                    continue;
                }
            }
            best = best.max(Some(confidence));
        }
        best
    }
}

impl<'a, F: Fn(&str) -> Option<String>> ImpactIndex<'a, F> {
    pub fn new(snap: &'a QuerySnapshot, opts: &'a BlastOptions, source: F) -> Self {
        let mut unresolved = FxHashMap::default();
        if opts.direction != Direction::Callees {
            for call in &snap.sites.unresolved {
                if opts.include_tests || !call.test {
                    let key = (call.lang, call.package.as_str(), call.name.as_str());
                    unresolved.entry(key).or_insert_with(Vec::new).push(call);
                }
            }
        }
        Self {
            opts,
            unresolved,
            traversal: Traversal::new(&snap.graph, &snap.field_groups, opts),
            uses: UseEvidence {
                snap,
                read: source,
                syntax: FxHashMap::default(),
                arities: FxHashMap::default(),
                skipped: BTreeSet::new(),
                excluded: FxHashSet::default(),
            },
        }
    }

    pub fn analyze(&mut self, file: &str, symbol: &str) -> Result<Impact> {
        let snap = self.uses.snap;
        let graph = &snap.graph;
        let sym = |i: u32| &graph.symbols[i as usize];
        self.uses.skipped.clear();
        let mut trace = Trace::default();
        let report = self
            .traversal
            .query(file, symbol, Some(&mut trace), |index| {
                self.uses.first_step(index)
            })?;
        let target = &report.target;
        let mut peers = BTreeMap::new();
        let mut sites = BTreeMap::new();
        let mut registrations = BTreeMap::<u32, FxHashSet<String>>::new();
        for (owner, subject, index) in trace.direct {
            let edge = &graph.edges[index];
            let (caller, used) = (sym(owner), sym(subject));
            for (line, confidence, bridge) in snap.edge_sites(index) {
                if self.uses.excluded.contains(&(index, line)) {
                    continue;
                }
                let mut add = |relation| {
                    sites
                        .entry((
                            Location::from(caller),
                            used.qualified_name.clone(),
                            Audience::from(caller),
                            relation,
                            confidence,
                            bridge,
                        ))
                        .or_insert_with(Vec::new)
                        .push(line);
                };
                if edge.kind == EdgeKind::Calls {
                    if matches!(used.kind, SymbolKind::Trait | SymbolKind::Interface) {
                        add("dispatch");
                        continue;
                    }
                    if caller.kind == SymbolKind::Script
                        && !caller.name.starts_with('<')
                        && matches!(
                            caller.lang,
                            Language::TypeScript | Language::JavaScript | Language::Svelte
                        )
                    {
                        add("re-export");
                        continue;
                    }
                    let roles = self.uses.roles(caller, used, index, line);
                    if roles.is_empty() {
                        add("reference");
                    }
                    for role in roles {
                        add(match role {
                            Use::Call => "call",
                            Use::Callback => "callback",
                            Use::Registration(key) => {
                                if confidence != Confidence::Heuristic && target.name != "<file>" {
                                    registrations.entry(owner).or_default().insert(key);
                                }
                                "registration"
                            }
                            Use::Lookup => "string lookup",
                            Use::Reference => "reference",
                        });
                    }
                } else {
                    add(match edge.kind {
                        EdgeKind::VariantConstruct => "construction",
                        EdgeKind::FieldRead => "field read",
                        EdgeKind::Implements => "implementation",
                        EdgeKind::InterfaceCall => "dispatch",
                        EdgeKind::Imports => "import",
                        EdgeKind::WireRpc => "wire contract",
                        EdgeKind::CliExec => "command",
                        EdgeKind::EnvRef => "environment",
                        EdgeKind::TypeRef if used.kind == SymbolKind::Variant => "pattern",
                        EdgeKind::TypeRef
                            if matches!(used.kind, SymbolKind::Const | SymbolKind::Var) =>
                        {
                            "reference"
                        }
                        EdgeKind::TypeRef => "type",
                        EdgeKind::RecipeDep => "recipe",
                        EdgeKind::TemplateRef => "template",
                        EdgeKind::DocLink => "link",
                        EdgeKind::DocRef => "reference",
                        _ => "reference",
                    });
                }
            }
        }
        if self.opts.direction != Direction::Callees {
            if !trace.file_owners.is_empty() {
                for anchor in &graph.file_doc_refs {
                    if graph.files[anchor.target_file_idx as usize] != target.file
                        || !trace.file_owners.contains(&anchor.from)
                    {
                        continue;
                    }
                    let owner = sym(anchor.from);
                    sites
                        .entry((
                            Location::from(owner),
                            target.file.clone(),
                            Audience::from(owner),
                            "file link",
                            anchor.confidence,
                            None,
                        ))
                        .or_default()
                        .push(anchor.line);
                }
            }
            siblings(
                snap,
                &self.traversal,
                target,
                self.opts,
                &mut peers,
                |owner, ty, result| {
                    self.uses
                        .lookup(owner)
                        .is_some_and(|tree| tree.signature_type(owner, ty, result))
                },
            );
        }
        // A registry is identified by the owner *and* the registration
        // expression. Merely being passed to the same function is not enough.
        for (owner, keys) in registrations {
            for &i in self.traversal.outgoing(owner) {
                let e = &graph.edges[i];
                if e.kind != EdgeKind::Calls || !eligible(sym(e.to), target, self.opts) {
                    continue;
                }
                for (line, confidence, _) in snap.edge_sites(i) {
                    if confidence == Confidence::Heuristic {
                        continue;
                    }
                    for role in self.uses.roles(sym(e.from), sym(e.to), i, line) {
                        if let Use::Registration(key) = role
                            && keys.contains(&key)
                        {
                            peers.insert(
                                Location::from(sym(e.to)),
                                format!("{} in {}", key, sym(e.from).qualified_name),
                            );
                        }
                    }
                }
            }
        }
        let mut consumers: Vec<_> = sites
            .into_iter()
            .map(
                |((owner, target, audience, relation, confidence, bridge), mut lines)| {
                    lines.sort_unstable();
                    lines.dedup();
                    Consumer {
                        owner,
                        target,
                        lines,
                        audience,
                        relation,
                        confidence,
                        via_bridge: bridge.map(str::to_owned),
                    }
                },
            )
            .collect();
        consumers.sort_by_key(|s| {
            (
                s.confidence == Confidence::Heuristic,
                s.audience,
                s.relation == "file link",
            )
        });
        let mut paths = FxHashMap::default();
        let mut indirect = Vec::new();
        for (id, parent, step) in trace.parents {
            if let Some(parent) = parent {
                let (first, prior) = paths[&parent];
                let confidence = step.min(prior);
                paths.insert(id, (first, confidence));
                indirect.push(Indirect {
                    owner: sym(id).into(),
                    via: sym(parent).into(),
                    first_hop: sym(first).into(),
                    confidence,
                });
            } else {
                paths.insert(id, (id, step));
            }
        }
        let mut unresolved: Vec<_> = self
            .unresolved
            .get(&(
                target.lang,
                target.package_or_module.as_str(),
                target.name.as_str(),
            ))
            .into_iter()
            .flatten()
            .filter(|call| match call.kind {
                EdgeKind::Calls => target.kind == SymbolKind::Method,
                EdgeKind::FieldRead => {
                    target.kind == SymbolKind::Field
                        && target.is_entrypoint
                        && (!target.is_test || call.test)
                }
                _ => false,
            })
            .map(|s| Location {
                file: s.file.clone(),
                line: s.line as usize,
                symbol: s.name.clone(),
            })
            .collect();
        unresolved.sort_unstable();
        unresolved.dedup();
        let mut siblings: Vec<_> = peers
            .into_iter()
            .map(|(location, reason)| Sibling { location, reason })
            .collect();
        siblings.sort_by_key(|peer| peer.location.file != target.file);
        let mut gaps = snap.source_gaps().clone();
        gaps.skipped.extend(std::mem::take(&mut self.uses.skipped));
        Ok(Impact {
            report,
            consumers,
            siblings,
            indirect,
            unresolved,
            gaps,
        })
    }
}

fn eligible(sym: &Symbol, target: &Symbol, opts: &BlastOptions) -> bool {
    sym.id != target.id
        && (opts.include_tests || !sym.is_test)
        && (opts.include_docs || sym.lang != Language::Markdown)
        && (opts.cross_lang || sym.lang == target.lang)
}

fn siblings(
    snap: &QuerySnapshot,
    traversal: &Traversal<'_>,
    target: &Symbol,
    opts: &BlastOptions,
    peers: &mut BTreeMap<Location, String>,
    mut signature_type: impl FnMut(&Symbol, &Symbol, bool) -> bool,
) {
    let graph = &snap.graph;
    let mut add = |s: &Symbol, reason: String| {
        if eligible(s, target, opts) {
            peers.insert(s.into(), reason);
        }
    };
    if target.kind == SymbolKind::Variant
        && let Some((owner, _)) = target.qualified_name.rsplit_once("::")
    {
        for s in &graph.symbols {
            if s.kind == SymbolKind::Variant
                && s.file == target.file
                && s.qualified_name
                    .rsplit_once("::")
                    .is_some_and(|(p, _)| p == owner)
            {
                add(s, format!("variant of {owner}"));
            }
        }
    }
    let Ok(idx) = graph.symbols.binary_search_by(|s| s.id.cmp(&target.id)) else {
        return;
    };
    let idx = idx as u32;
    if target.kind == SymbolKind::Method {
        let interfaces: FxHashSet<_> = graph
            .interface_impls
            .iter()
            .filter(|i| i.method_indices.contains(&idx))
            .map(|i| i.interface_idx)
            .collect();
        for imp in &graph.interface_impls {
            if interfaces.contains(&imp.interface_idx) {
                let interface = &graph.symbols[imp.interface_idx as usize];
                if !matches!(interface.kind, SymbolKind::Interface | SymbolKind::Trait) {
                    continue;
                }
                for &method in &imp.method_indices {
                    let s = &graph.symbols[method as usize];
                    if s.name == target.name {
                        add(s, format!("implements {}", interface.qualified_name));
                    }
                }
            }
        }
    }
    if !matches!(target.kind, SymbolKind::Function | SymbolKind::Method) {
        return;
    }
    let Some((other, decodes)) = [
        ("encode", "decode"),
        ("Encode", "Decode"),
        ("serialize", "deserialize"),
        ("Serialize", "Deserialize"),
        ("marshal", "unmarshal"),
        ("Marshal", "Unmarshal"),
    ]
    .into_iter()
    .find_map(|(encode, decode)| {
        target
            .name
            .strip_prefix(encode)
            .map(|suffix| (format!("{decode}{suffix}"), false))
            .or_else(|| {
                target
                    .name
                    .strip_prefix(decode)
                    .map(|suffix| (format!("{encode}{suffix}"), true))
            })
    }) else {
        return;
    };
    let types: FxHashSet<_> = traversal
        .outgoing(idx)
        .iter()
        .map(|&i| &graph.edges[i])
        .filter(|e| {
            e.kind == EdgeKind::TypeRef
                && e.confidence != Confidence::Heuristic
                && signature_type(target, &graph.symbols[e.to as usize], decodes)
        })
        .map(|e| e.to)
        .collect();
    for i in types.into_iter().flat_map(|ty| traversal.incoming(ty)) {
        let edge = &graph.edges[*i];
        if edge.kind == EdgeKind::TypeRef && edge.confidence != Confidence::Heuristic {
            let s = &graph.symbols[edge.from as usize];
            if s.name == other
                && matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
                && signature_type(s, &graph.symbols[edge.to as usize], !decodes)
            {
                add(
                    s,
                    format!(
                        "paired codec for {}",
                        graph.symbols[edge.to as usize].qualified_name
                    ),
                );
            }
        }
    }
}

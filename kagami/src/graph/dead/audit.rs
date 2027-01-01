//! Supplement the published symbol report without changing the graph's
//! root rules, filters, counts or the meaning of legacy confidence values.
use super::{
    Cause, DeadExplanation, DeadOptions, DeadReport, DeadScope, ExplanationStatus, Reachability,
    dead_reason, eligible_finding, follow_edges, mark_snapshot, snapshot_report,
};
use crate::cache::{GraphSnapshot, QuerySnapshot};
use crate::graph::impact::Location;
use crate::lang::guards::{Guard, guards};
use crate::model::{Confidence, EdgeKind, Language, SymbolKind, Visibility};
use anyhow::Result;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::collections::{BTreeSet, VecDeque};

#[derive(Debug, Serialize)]
pub struct Audit {
    #[serde(flatten)]
    pub report: DeadReport,
    pub scope: DeadScope,
    pub cycles: Vec<Cycle>,
    pub details: Vec<Detail>,
    pub orphan_files: Vec<String>,
    pub branches: Vec<Branch>,
    #[serde(flatten)]
    pub gaps: crate::cache::SourceGaps,
}

#[derive(Debug, Serialize)]
pub struct Explained {
    #[serde(flatten)]
    pub report: DeadExplanation,
    pub detail: Option<Detail>,
    #[serde(flatten)]
    pub gaps: crate::cache::SourceGaps,
}

#[derive(Debug, Serialize)]
pub struct Detail {
    pub target: Location,
    pub public: bool,
    pub exposure: Option<Exposure>,
    /// Sites from a test root up to the target. Audits may elide a middle
    /// section after the root. Single-target explanations keep every hop.
    pub test_path: Vec<Location>,
    pub test_path_omitted: usize,
}

#[derive(Debug, Serialize)]
pub struct Exposure {
    pub source: Location,
    pub reason: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Cycle {
    pub members: Vec<Location>,
    pub edges: Vec<InternalEdge>,
}

#[derive(Debug, Serialize)]
pub struct InternalEdge {
    /// Indices into the members of this cycle.
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
    pub line: u32,
}

#[derive(Debug, Serialize)]
pub struct Branch {
    pub owner: Location,
    #[serde(flatten)]
    pub guard: Guard,
}

impl QuerySnapshot {
    pub fn audit(&self, opts: &DeadOptions, read: impl Fn(&str) -> Option<String>) -> Audit {
        self.audit_with_liveness(opts, read).0
    }

    /// Keep the reachability decision for every symbol, including roots and
    /// excluded items. Absence from the dead report alone is not proof of life.
    pub fn audit_with_liveness(
        &self,
        opts: &DeadOptions,
        read: impl Fn(&str) -> Option<String>,
    ) -> (Audit, Vec<bool>) {
        let graph = &self.graph;
        let reach = mark_snapshot(graph, &self.field_groups, opts, None);
        let report = snapshot_report(graph, &self.field_groups, opts, &reach);
        let selected = |i: usize| {
            !reach.live[i]
                && eligible_finding(&graph.symbols[i], opts, reach.uncertain[i]).is_ok()
                && dead_reason(reach.caller_counts[i], opts).is_ok()
        };
        let mut candidates: BTreeSet<_> = self
            .sites
            .orphan_candidates
            .iter()
            .filter(|f| opts.matches_path(f))
            .map(String::as_str)
            .collect();
        // An import or registration may originate outside the result filter.
        for edge in &graph.edges {
            if let Some(target) = graph.symbols.get(edge.to as usize)
                && graph.symbols[edge.from as usize].file != target.file
                && graph.symbols[edge.from as usize].lang != Language::Markdown
            {
                candidates.remove(target.file.as_str());
            }
        }
        let mut details = Vec::new();
        let context = Context::new(self, opts, &reach);
        let mut eligible_files = FxHashSet::default();
        for (i, s) in graph.symbols.iter().enumerate() {
            if reach.live[i]
                || s.is_test
                || s.is_generated
                || s.is_dynamic_candidate
                || context.test_from[i].is_some()
            {
                candidates.remove(s.file.as_str());
            }
            if selected(i) {
                eligible_files.insert(s.file.as_str());
                if let Some(detail) = context.detail(graph, i, false) {
                    details.push(detail);
                }
            }
        }
        let orphan_files = candidates
            .into_iter()
            .filter(|f| opts.min_confidence == Confidence::Heuristic && eligible_files.contains(f))
            .map(str::to_owned)
            .collect();
        let cycles = if opts.include_clusters && report.unreachable_clusters != 0 {
            cycles(graph, &reach, opts, selected)
        } else {
            Vec::new()
        };
        let mut gaps = self.source_gaps().clone();
        let branches = self.inspect_guards(opts, &reach, read, &mut gaps.skipped);
        let audit = Audit {
            report,
            scope: opts.scope,
            cycles,
            details,
            orphan_files,
            branches,
            gaps,
        };
        let mut live = reach.live;
        live.truncate(graph.symbols.len());
        (audit, live)
    }

    fn inspect_guards(
        &self,
        opts: &DeadOptions,
        reach: &Reachability<'_>,
        read: impl Fn(&str) -> Option<String>,
        skipped: &mut Vec<String>,
    ) -> Vec<Branch> {
        if opts.min_confidence > Confidence::Heuristic || !opts.kinds.matches(SymbolKind::Function)
        {
            return Vec::new();
        }
        let mut files: FxHashMap<&str, Vec<_>> = self
            .sites
            .guard_files
            .iter()
            .filter(|f| opts.matches_path(f))
            .map(|f| (f.as_str(), vec![]))
            .collect();
        if files.is_empty() {
            return Vec::new();
        }
        for (i, s) in self.graph.symbols.iter().enumerate() {
            if matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
                && opts.langs.as_ref().is_none_or(|ls| ls.contains(&s.lang))
                && let Some(list) = files.get_mut(s.file.as_str())
            {
                list.push((i, s));
            }
        }
        let mut out = vec![];
        for file in &self.sites.guard_files {
            let Some(owners) = files.get(file.as_str()) else {
                continue;
            };
            if !owners.iter().any(|(i, _)| reach.live[*i]) {
                continue;
            }
            let Some(local) = self
                .read_code(&read, file)
                .and_then(|text| guards(file, text))
            else {
                skipped.push(file.clone());
                continue;
            };
            for guard in local {
                if let Some(&(i, owner)) = owners
                    .iter()
                    .filter(|(_, s)| (s.span.start_line..=s.span.end_line).contains(&guard.line))
                    .min_by_key(|(_, s)| s.span.end_line - s.span.start_line)
                    && reach.live[i]
                    && (opts.scope == DeadScope::All || !owner.is_test)
                {
                    out.push(Branch {
                        owner: owner.into(),
                        guard,
                    });
                }
            }
        }
        out
    }

    pub fn explain_audit(&self, file: &str, symbol: &str, opts: &DeadOptions) -> Result<Explained> {
        let (report, idx, reach) = super::explain::explain_with_reach(
            &self.graph,
            &self.field_groups,
            file,
            symbol,
            opts,
        )?;
        let detail = matches!(report.status, ExplanationStatus::Dead { .. })
            .then(|| Context::new(self, opts, &reach).detail(&self.graph, idx, true))
            .flatten();
        Ok(Explained {
            report,
            detail,
            gaps: self.source_gaps().clone(),
        })
    }
}

// The full test trace is built once, not once per reported symbol.
// A production-dead implementation needs at least one prerequisite
// supplied by tests. Keep that side of the proof as its example path.
#[derive(Clone, Copy)]
struct TestRoute {
    via: (usize, usize),
    first: (usize, usize),
    depth: usize,
}

struct Context {
    test_from: Vec<Option<TestRoute>>,
    exposure: Vec<Option<(usize, &'static str)>>,
}

impl Context {
    fn new(snapshot: &QuerySnapshot, opts: &DeadOptions, prod: &Reachability<'_>) -> Self {
        let graph = &snapshot.graph;
        let symbols = &graph.symbols;
        let mut test_from: Vec<Option<TestRoute>> = vec![None; symbols.len()];
        if opts.scope == DeadScope::Prod && symbols.iter().any(|s| s.is_test) {
            let mut trace = vec![];
            let all = DeadOptions {
                scope: DeadScope::All,
                ..opts.clone()
            };
            mark_snapshot(graph, &snapshot.field_groups, &all, Some(&mut trace));
            for (idx, cause) in trace {
                if prod.live[idx] || symbols[idx].is_test {
                    continue;
                }
                let source = |from: usize| (from, symbols[from].span.start_line);
                let via = match cause {
                    Cause::Root(_) => continue,
                    Cause::Edge(i) => {
                        let e = &graph.edges[i];
                        (e.from as usize, e.line as usize)
                    }
                    Cause::GoBuildSibling(from) | Cause::Markdown(from) => source(from),
                    Cause::Implementation {
                        receiver,
                        interface,
                    } => source(if prod.live[receiver] {
                        interface
                    } else {
                        receiver
                    }),
                };
                // The trace records each caller before its callees.
                let prefix = test_from[via.0];
                test_from[idx] = Some(TestRoute {
                    via,
                    first: prefix.map_or(via, |p| p.first),
                    depth: prefix.map_or(1, |p| p.depth + 1),
                });
            }
        }
        // Qualify dependencies even when the public/dynamic source is outside
        // the display filter. Never use these assumptions as liveness roots.
        let unresolved: FxHashSet<_> = snapshot
            .sites
            .unresolved
            .iter()
            .filter(|c| c.kind == EdgeKind::Calls && (!c.test || opts.scope == DeadScope::All))
            .map(|c| (c.lang, c.package.as_str(), c.name.as_str()))
            .collect();
        let mut seen = prod.live.clone();
        let mut queue = VecDeque::new();
        let mut exposure = vec![None; symbols.len()];
        for (i, s) in symbols.iter().enumerate() {
            if s.is_test || s.lang == Language::Markdown {
                seen[i] = true;
            }
            if seen[i] {
                continue;
            }
            let reason = if s.kind == SymbolKind::Method
                && unresolved.contains(&(s.lang, s.package_or_module.as_str(), s.name.as_str()))
            {
                "unresolved receiver"
            } else if s.is_dynamic_candidate {
                "possible dynamic entry"
            } else if s.visibility == Visibility::Public {
                "public API"
            } else {
                continue;
            };
            seen[i] = true;
            exposure[i] = Some((i, reason));
            queue.push_back(i);
        }
        while let Some(from) = queue.pop_front() {
            follow_edges(
                graph,
                &snapshot.field_groups,
                &prod.outgoing[from],
                &mut seen,
                |to, _| {
                    exposure[to] = exposure[from];
                    queue.push_back(to);
                },
            );
        }
        Self {
            test_from,
            exposure,
        }
    }

    fn detail(&self, graph: &GraphSnapshot, i: usize, explain: bool) -> Option<Detail> {
        let target = &graph.symbols[i];
        let public = target.visibility == Visibility::Public && target.lang != Language::Markdown;
        if !public && self.test_from[i].is_none() && self.exposure[i].is_none() {
            return None;
        }
        let mut test_path = vec![];
        let mut test_path_omitted = 0;
        let mut idx = i;
        while let Some(step) = self.test_from[idx] {
            // Copying every prefix for an audit is quadratic, even with
            // --limit 1. Jump to the root after three nearby callers.
            let (from, line) = if !explain && test_path.len() == 3 {
                test_path_omitted = step.depth - 1;
                step.first
            } else {
                step.via
            };
            let mut site: Location = (&graph.symbols[from]).into();
            site.line = line;
            test_path.push(site);
            idx = from;
        }
        test_path.reverse();
        let exposure = self.exposure[i].map(|(src, reason)| Exposure {
            source: (&graph.symbols[src]).into(),
            reason,
        });
        Some(Detail {
            target: target.into(),
            public,
            exposure,
            test_path,
            test_path_omitted,
        })
    }
}

// Iterative Kosaraju: deep generated call chains must not use the Rust
// call stack. A chain feeding a cycle is not itself part of the cycle.
// Compute components before applying display filters.
fn cycles(
    graph: &GraphSnapshot,
    reach: &Reachability<'_>,
    opts: &DeadOptions,
    selected: impl Fn(usize) -> bool,
) -> Vec<Cycle> {
    let n = graph.symbols.len();
    let eligible = |i: usize| {
        i < n
            && !reach.live[i]
            && (opts.scope == DeadScope::All || !graph.symbols[i].is_test)
            && graph.symbols[i].lang != Language::Markdown
    };
    let next = |i: usize| {
        reach.outgoing[i].iter().copied().filter_map(|e| {
            let to = graph.edges[e].to as usize;
            eligible(to).then_some((e, to))
        })
    };
    let mut incoming = vec![Vec::new(); n];
    let mut order = Vec::new();
    let mut seen = vec![false; n];
    let mut stack = Vec::new();
    for i in 0..n {
        if !eligible(i) || seen[i] {
            continue;
        }
        seen[i] = true;
        stack.push((i, next(i)));
        while let Some((from, edges)) = stack.last_mut() {
            if let Some((_, to)) = edges.next() {
                incoming[to].push(*from);
                if !seen[to] {
                    seen[to] = true;
                    stack.push((to, next(to)));
                }
            } else {
                order.push(*from);
                stack.pop();
            }
        }
    }
    let mut result = Vec::new();
    let mut members = vec![];
    let mut indices = vec![0; n];
    for i in order.into_iter().rev() {
        if !seen[i] {
            continue;
        }
        members.clear();
        members.push(i);
        seen[i] = false;
        let mut pos = 0;
        while pos < members.len() {
            for &from in &incoming[members[pos]] {
                if seen[from] {
                    seen[from] = false;
                    members.push(from);
                }
            }
            pos += 1;
        }
        if members.len() < 2 || !members.iter().any(|&i| selected(i)) {
            continue;
        }
        members.sort_unstable();
        for (j, &i) in members.iter().enumerate() {
            indices[i] = j + 1;
        }
        let mut edges = vec![];
        for (from, &i) in members.iter().enumerate() {
            for (e, j) in next(i) {
                if indices[j] != 0 {
                    edges.push(InternalEdge {
                        from,
                        to: indices[j] - 1,
                        kind: graph.edges[e].kind,
                        line: graph.edges[e].line,
                    });
                }
            }
        }
        edges.sort_unstable_by_key(|e| (e.from, e.line, e.to, e.kind as u8));
        for &i in &members {
            indices[i] = 0;
        }
        result.push(Cycle {
            members: members
                .iter()
                .map(|&i| Location::from(&graph.symbols[i]))
                .collect(),
            edges,
        });
    }
    result
}

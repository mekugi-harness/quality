//! CLI projection only: never narrow the search to the display focus.
use anyhow::Result;
use kagami::config::ResolvedPathFilter;
use kagami::graph::QueryGraph;
use kagami::graph::blast::{BlastOptions, ImpactItem};
use kagami::graph::impact::{Audience, Impact, ImpactIndex};
use kagami::model::Confidence;
use kagami::output::{Format, format_location};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

#[derive(Serialize)]
struct View {
    #[serde(flatten)]
    impact: Impact,
    outside_focus: usize,
    consumers_outside_focus: usize,
    siblings_outside_focus: usize,
    unresolved_outside_focus: usize,
}

fn file_link(target: &str, row: &ImpactItem) -> bool {
    target != "<file>"
        && row
            .via_bridge
            .as_deref()
            .is_some_and(|b| b.starts_with("FileRef:"))
}

impl View {
    fn new(mut impact: Impact, focus: &ResolvedPathFilter) -> Self {
        let mut consumers = 0;
        let mut hidden = 0;
        let siblings = impact.siblings.len();
        let unresolved = impact.unresolved.len();
        let target = &impact.report.target.name;
        if !focus.is_empty() {
            impact.report.impacts.retain(|row| {
                if focus.matches(&row.file) {
                    return true;
                }
                hidden += 1;
                consumers += usize::from(
                    row.direction == "caller" && row.hop == 1 && !file_link(target, row),
                );
                false
            });
            impact.consumers.retain(|c| focus.matches(&c.owner.file));
            impact.indirect.retain(|c| focus.matches(&c.owner.file));
            impact.siblings.retain(|s| focus.matches(&s.location.file));
            impact.unresolved.retain(|s| focus.matches(&s.file));
        }
        Self {
            siblings_outside_focus: siblings - impact.siblings.len(),
            unresolved_outside_focus: unresolved - impact.unresolved.len(),
            impact,
            outside_focus: hidden,
            consumers_outside_focus: consumers,
        }
    }

    fn markdown(&self, limit: usize, scope: &[String]) -> (String, bool) {
        let impact = &self.impact;
        let report = &impact.report;
        let t = &report.target;
        let mut out = kagami::output::blast_heading(report);
        if !scope.is_empty() {
            writeln!(
                out,
                "**Restricted index**: `{}`. Consumers outside --path were not checked.\n",
                scope.join("`, `")
            )
            .unwrap();
        }
        let filtered =
            self.outside_focus + self.siblings_outside_focus + self.unresolved_outside_focus > 0;
        if self.outside_focus > 0 {
            writeln!(
                out,
                "Outside --focus · direct consumers: {} · total impacts: {}",
                self.consumers_outside_focus, self.outside_focus
            )
            .unwrap();
        }
        if self.siblings_outside_focus > 0 {
            writeln!(
                out,
                "Outside --focus · siblings: {}",
                self.siblings_outside_focus
            )
            .unwrap();
        }
        if self.unresolved_outside_focus > 0 {
            writeln!(
                out,
                "Partial: unresolved receiver sites outside --focus: {}.",
                self.unresolved_outside_focus
            )
            .unwrap();
        }
        out.push_str(&crate::source_coverage(&impact.gaps, limit == 0));
        let mut direct = BTreeMap::new();
        for site in &impact.consumers {
            direct
                .entry((&site.owner.file, &site.owner.symbol, site.owner.line))
                .or_insert_with(Vec::new)
                .push(site);
        }
        let mut indirect = BTreeMap::new();
        for path in &impact.indirect {
            indirect.insert(
                (&path.owner.file, &path.owner.symbol, path.owner.line),
                path,
            );
        }
        let mut counts = [0; 6];
        let mut rows = Vec::new();
        let mut omitted_evidence = 0;
        for item in &report.impacts {
            let key = (&item.file, &item.symbol, item.span.start_line);
            let mut evidence = String::new();
            let mut rank: usize = 8;
            if item.direction == "caller" && item.hop == 1 {
                rank = 5;
                if let Some(sites) = direct.get(&key) {
                    for (i, site) in sites.iter().enumerate() {
                        if limit != 0 && i >= 3 {
                            omitted_evidence += sites.len() - i;
                            write!(evidence, "; +{} relationships", sites.len() - i).unwrap();
                            break;
                        }
                        let uncertain = site.confidence == Confidence::Heuristic;
                        let audience = match site.audience {
                            Audience::Production => (0, ""),
                            Audience::Test => (2, "test "),
                            Audience::Generated => (3, "generated "),
                            Audience::Documentation => (4, "docs "),
                        };
                        rank = rank.min(if uncertain { 5 } else { audience.0 });
                        let selected = if limit == 0 {
                            site.lines.len()
                        } else {
                            site.lines.len().min(3)
                        };
                        let lines = site.lines[..selected]
                            .iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(",");
                        if !evidence.is_empty() {
                            evidence.push_str("; ");
                        }
                        if uncertain {
                            evidence.push_str("possible ");
                        }
                        write!(
                            evidence,
                            "{}{} `{}:{}`",
                            audience.1, site.relation, item.file, lines
                        )
                        .unwrap();
                        if site.target != t.qualified_name && site.relation != "file link" {
                            write!(evidence, " → `{}`", site.target).unwrap();
                        }
                        if let Some(bridge) = &site.via_bridge {
                            write!(evidence, " · {bridge}").unwrap();
                        }
                        if selected < site.lines.len() {
                            omitted_evidence += site.lines.len() - selected;
                            write!(evidence, " +{}", site.lines.len() - selected).unwrap();
                        }
                    }
                }
                if file_link(&t.name, item) {
                    // A link to this file is not evidence for this symbol.
                    // Even an uncertain receiver is more useful to inspect.
                    rank = 6;
                }
                counts[rank.saturating_sub(1)] += 1;
            } else if item.direction == "caller" {
                rank = 7;
                if let Some(path) = indirect.get(&key) {
                    if path.confidence == Confidence::Heuristic {
                        evidence.push_str("possible ");
                    }
                    write!(evidence, "via `{}`", path.via.symbol).unwrap();
                    if path.via != path.first_hop {
                        if item.hop > 3 {
                            evidence.push_str(" → …");
                        }
                        write!(evidence, " → `{}`", path.first_hop.symbol).unwrap();
                    }
                }
            }
            if evidence.is_empty() {
                write!(evidence, "{:?}", item.edge_kind).unwrap();
            }
            if let Some(bridge) = &item.via_bridge
                && rank != 6
                && !(item.direction == "caller" && item.hop == 1 && direct.contains_key(&key))
            {
                write!(evidence, " · {bridge}").unwrap();
            }
            rows.push((rank, Some(item), evidence));
        }
        let mut siblings = BTreeMap::<_, Vec<_>>::new();
        for peer in &impact.siblings {
            siblings
                .entry((&peer.reason, &peer.location.file))
                .or_default()
                .push((&peer.location.symbol, peer.location.line));
        }
        for ((why, file), peers) in siblings {
            let keep = if limit == 0 {
                peers.len()
            } else {
                peers.len().min(4)
            };
            let mut names = peers[..keep]
                .iter()
                .map(|(name, line)| format!("`{name}`:{line}"))
                .collect::<Vec<_>>()
                .join(", ");
            if peers.len() > keep {
                omitted_evidence += peers.len() - keep;
                write!(names, ", +{}", peers.len() - keep).unwrap();
            }
            // Stable sorting keeps test callers ahead of peers. A
            // registry with many members must not bury direct uses.
            rows.push((2, None, format!("Siblings · {why} · `{file}` · {names}")));
        }
        for gap in &impact.unresolved {
            rows.push((
                5,
                None,
                format!(
                    "Unresolved receiver for `{}` · `{}:{}`",
                    gap.symbol, gap.file, gap.line
                ),
            ));
        }
        rows.sort_by_key(|(rank, _, _)| *rank);
        write!(out, "Total impacted: **{}**", report.total_impacted).unwrap();
        let resolved: usize = counts[..4].iter().sum();
        if counts.iter().any(|&n| n > 0) {
            write!(out, " · Direct (resolved): {resolved}").unwrap();
        }
        for (n, group) in counts.into_iter().chain([impact.siblings.len()]).zip([
            "production",
            "test",
            "generated",
            "docs",
            "possible callers",
            "file links",
            "siblings",
        ]) {
            if n > 0 {
                write!(out, " · {group}: {n}").unwrap();
            }
        }
        out.push('\n');
        if !impact.unresolved.is_empty() {
            writeln!(
                out,
                "Partial: unresolved receiver sites: {} (not counted as consumers).",
                impact.unresolved.len()
            )
            .unwrap();
        }
        if rows.is_empty() {
            out.push_str("\n_No relationships found in the displayed scope._\n");
            return (out, filtered);
        }
        out.push_str("\n| Use or path | Hop | Dir | Lang | Symbol | Definition | Confidence |\n| --- | --- | --- | --- | --- | --- | --- |\n");
        let mut shown = 0;
        let mut possible = 0;
        for (rank, item, evidence) in &rows {
            if limit > 0 && shown == limit {
                break;
            }
            // A common method name can have hundreds of speculative sites.
            // Leave space for paths with stronger evidence.
            if *rank == 5 && limit > 0 {
                if possible == 3 {
                    continue;
                }
                possible += 1;
            }
            shown += 1;
            let evidence = evidence.replace('|', "\\|").replace(['\n', '\r'], " ");
            match item {
                Some(item) => {
                    let key = (&item.file, &item.symbol, item.span.start_line);
                    let confidence = if item.direction == "caller" && item.hop > 1 {
                        indirect.get(&key).map_or(item.confidence, |p| p.confidence)
                    } else {
                        item.confidence
                    };
                    writeln!(
                        out,
                        "| {evidence} | {} | {} | {} | `{}` | `{}` | {confidence:?} |",
                        item.hop,
                        item.direction,
                        item.lang.as_str(),
                        item.symbol,
                        format_location(&item.file, item.span)
                    )
                    .unwrap();
                }
                None => writeln!(out, "| {evidence} | | | | | | |").unwrap(),
            }
        }
        if shown < rows.len() {
            writeln!(out, "\nShowing {shown} of {} rows.", rows.len()).unwrap();
        }
        if omitted_evidence > 0 {
            writeln!(out, "Additional sites or peers: {omitted_evidence}.").unwrap();
        }
        (out, filtered || shown < rows.len() || omitted_evidence > 0)
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Report(Box<View>),
    Error {
        file: String,
        symbol: String,
        error: String,
    },
}

pub(super) struct Display<'a> {
    pub root: &'a Path,
    pub format: Format,
    pub focus: &'a ResolvedPathFilter,
    pub scope: &'a [String],
    pub expand: &'a str,
    pub limit: usize,
    pub batch: bool,
}

impl Display<'_> {
    pub fn run(
        &self,
        graph: QueryGraph,
        opts: &BlastOptions,
        queries: Vec<(String, String)>,
    ) -> Result<bool> {
        let snap = graph.into_snapshot()?;
        let mut index = ImpactIndex::new(&snap, opts, |file| {
            std::fs::read_to_string(self.root.join(file)).ok()
        });
        let mut ok = true;
        let results: Vec<_> = queries
            .into_iter()
            .map(|(file, symbol)| match index.analyze(&file, &symbol) {
                Ok(report) => Entry::Report(Box::new(View::new(report, self.focus))),
                Err(error) => {
                    ok = false;
                    Entry::Error {
                        file,
                        symbol,
                        error: error.to_string(),
                    }
                }
            })
            .collect();
        if !self.batch
            && let Entry::Error { error, .. } = &results[0]
        {
            eprintln!("Error: {error}");
            return Ok(false);
        }
        match self.format {
            Format::Json => {
                if !self.scope.is_empty() {
                    eprintln!(
                        "Restricted index: --path {}. Other consumers not checked.",
                        self.scope.join(" ")
                    );
                }
                if self.batch {
                    println!("{}", serde_json::to_string_pretty(&results)?);
                } else {
                    println!("{}", serde_json::to_string_pretty(&results[0])?);
                }
            }
            Format::Md => {
                let mut expand = false;
                for entry in results {
                    match entry {
                        Entry::Report(view) => {
                            let (body, clipped) = view.markdown(self.limit, self.scope);
                            print!("{body}");
                            expand |= clipped;
                        }
                        Entry::Error { error, .. } => println!("**Error**: {error}\n"),
                    }
                }
                if expand {
                    println!("\nExpand: `{}`", self.expand);
                }
            }
        }
        Ok(ok)
    }
}

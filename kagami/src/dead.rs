//! First view: separate an absent edge from a disconnected group, a
//! test-only route, or a possible false positive at the project boundary.
use anyhow::Result;
use kagami::graph::dead::{Audit, DeadScope, Detail, Explained};
use kagami::graph::impact::Location;
use kagami::output::{Format, format_location, render_dead_explanation};
use std::collections::BTreeMap;
use std::fmt::Write;

fn detail(out: &mut String, evidence: &Detail, full: bool) -> Result<()> {
    // In the audit the row already identifies the file and target. Keep
    // each hop's symbol and line without repeating a long path per edge.
    let site = |out: &mut String, s: &Location| {
        if !full && s.file == evidence.target.file {
            write!(out, "`{}` L{}", s.symbol, s.line)
        } else {
            write!(out, "`{}` at `{}:{}`", s.symbol, s.file, s.line)
        }
    };
    let mut qualification = evidence.exposure.as_ref();
    if !evidence.test_path.is_empty() {
        write!(out, " · tests only: ")?;
        for (i, step) in evidence.test_path.iter().enumerate() {
            if i == 1 && evidence.test_path_omitted > 0 {
                write!(
                    out,
                    " → ({} omitted; `--explain`)",
                    evidence.test_path_omitted
                )?;
            }
            if i > 0 {
                write!(out, " → ")?;
            }
            site(out, step)?;
            if !full
                && let Some(exposure) = qualification
                && &exposure.source == step
            {
                write!(out, " ({})", exposure.reason)?;
                qualification = None;
            }
        }
        if full {
            write!(out, " → `{}`", evidence.target.symbol)?;
        }
    }
    if evidence.public {
        write!(out, " · public API")?;
    }
    if let Some(exposure) = qualification {
        let origin = &exposure.source;
        if origin != &evidence.target {
            write!(out, " · via {} ", exposure.reason)?;
            site(out, origin)?;
        } else if exposure.reason != "public API" {
            write!(out, " · {}", exposure.reason)?;
        }
    }
    Ok(())
}

pub fn explanation(report: &Explained, fmt: Format) -> Result<String> {
    if fmt == Format::Json {
        return Ok(serde_json::to_string_pretty(report)?);
    }
    let mut out = render_dead_explanation(&report.report, fmt)?;
    if let Some(extra) = &report.detail {
        write!(out, "\nReview")?;
        detail(&mut out, extra, true)?;
        writeln!(out)?;
    }
    out.push_str(&crate::source_coverage(&report.gaps, true));
    Ok(out)
}

pub fn render(audit: &Audit, fmt: Format, limit: usize, expand: &str) -> Result<String> {
    if fmt == Format::Json {
        return Ok(serde_json::to_string_pretty(audit)?);
    }
    let report = &audit.report;
    let scope = match audit.scope {
        DeadScope::Prod => "production",
        DeadScope::All => "production + test roots",
    };
    let mut out = format!(
        "## Dead Symbols: **{}** · {scope} · {} indexed\n\n",
        report.total_dead, report.total_symbols,
    );
    out.push_str(&crate::source_coverage(&audit.gaps, limit == 0));
    let mut cycles = BTreeMap::new();
    for (i, c) in audit.cycles.iter().enumerate() {
        for s in &c.members {
            cycles.insert(s, i);
        }
    }
    let details: BTreeMap<_, _> = audit.details.iter().map(|d| (&d.target, d)).collect();
    let mut shown = vec![false; audit.cycles.len()];
    let mut count = 0;
    let mut show = || {
        count += 1;
        limit == 0 || count <= limit
    };
    if report.total_dead != 0 {
        writeln!(
            out,
            "Review candidates. External callers and framework discovery may not be indexed."
        )?;
    }
    let mut in_table = false;
    for s in &report.symbols {
        let key = Location {
            file: s.file.clone(),
            line: s.span.start_line,
            symbol: s.symbol.clone(),
        };
        if let Some(&idx) = cycles.get(&key) {
            if std::mem::replace(&mut shown[idx], true) || !show() {
                continue;
            }
            let cycle = &audit.cycles[idx];
            in_table = false;
            writeln!(out)?;
            let mut edges = cycle.edges.iter().peekable();
            writeln!(
                out,
                "- **Unreachable cycle** ({} symbols)",
                cycle.members.len()
            )?;
            for (i, site) in cycle.members.iter().enumerate() {
                write!(
                    out,
                    "  - `{}` at `{}:{}`",
                    site.symbol, site.file, site.line
                )?;
                while let Some(edge) = edges.next_if(|edge| edge.from == i) {
                    write!(
                        out,
                        " · {:?} → `{}` (line {})",
                        edge.kind, cycle.members[edge.to].symbol, edge.line
                    )?;
                }
                if let Some(d) = details.get(site) {
                    detail(&mut out, d, limit == 0)?;
                }
                writeln!(out)?;
            }
            continue;
        }
        if !show() {
            continue;
        }
        if !in_table {
            writeln!(
                out,
                "\n| Lang | Symbol | Kind | Location | Evidence | Confidence |"
            )?;
            writeln!(out, "| --- | --- | --- | --- | --- | --- |")?;
            in_table = true;
        }
        let evidence = details.get(&key);
        let reason = match s.reason.as_str() {
            "unreferenced" if evidence.is_some_and(|d| !d.test_path.is_empty()) => {
                "no production caller"
            }
            "unreferenced" => "no incoming reference",
            "unreachable_cluster" if evidence.is_some_and(|d| !d.test_path.is_empty()) => {
                "no production path"
            }
            "unreachable_cluster" => "no path from a root",
            reason => reason,
        };
        write!(
            out,
            "| {} | `{}` | {:?} | `{}` | {}",
            s.lang.as_str(),
            s.symbol,
            s.kind,
            format_location(&s.file, s.span),
            reason
        )?;
        if let Some(d) = evidence {
            detail(&mut out, d, limit == 0)?;
        }
        writeln!(out, " | {:?} |", s.confidence)?;
    }
    if in_table && !(audit.orphan_files.is_empty() && audit.branches.is_empty()) {
        writeln!(out)?;
    }
    for path in &audit.orphan_files {
        if show() {
            writeln!(
                out,
                "- Possible orphan file · `{path}` · no live definition or file owner found"
            )?;
        }
    }
    for branch in &audit.branches {
        if show() {
            let g = &branch.guard;
            write!(
                out,
                "- Possibly unreachable branch · `{}:{}` · `if {}`",
                branch.owner.file,
                g.line,
                g.condition.replace('\n', " ")
            )?;
            if let Some(prev) = g.returned_at {
                writeln!(out, " · same guard exits at line {prev}")?;
            } else {
                writeln!(out, " · constant false condition")?;
            }
        }
    }
    if count == 0 {
        writeln!(out, "_No findings in the analyzed scope._")?;
    } else if limit > 0 && count > limit {
        writeln!(
            out,
            "\n_Showing {limit} of {count} findings. Expand: `{expand}`._"
        )?;
    }
    Ok(out)
}

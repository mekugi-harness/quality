use crate::CheckArgs;
use crate::model::Page;
use crate::snapshot::State;
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;
use togi_report::{Coverage, Finding, Report};

pub fn coverage(states: &[State]) -> Coverage {
    let mut coverage = Coverage::default();
    for state in states {
        match state.status.as_str() {
            "rendered" => coverage.rendered += 1,
            "play-failed" | "timeout" | "script-error" => coverage.partial.push(
                format!("{} ({}) {}", state.id, state.status, state.note)
                    .trim()
                    .into(),
            ),
            _ => coverage
                .failed
                .push(format!("{} {}", state.id, state.note).trim().into()),
        }
    }
    coverage
}

pub fn print(args: &CheckArgs, report: &Report) -> Result<()> {
    if args.format == "json" {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    let Report {
        coverage,
        findings,
        accepted,
    } = report;
    let mut by_rule: BTreeMap<&str, Vec<&Finding>> = BTreeMap::new();
    for finding in findings {
        by_rule.entry(&finding.rule).or_default().push(finding);
    }
    for (rule, mut group) in by_rule {
        group.sort_by_key(|f| std::cmp::Reverse(f.count));
        println!("{rule} ({})", group.len());
        for f in group {
            let place = f.source.as_deref().unwrap_or(&f.story_file);
            println!(
                "  {place}\n    {}\n    {} [{} @{}px, seen {}x]",
                f.message, f.element, f.state, f.width, f.count
            );
        }
        println!();
    }
    println!(
        "{} finding{}; {} states rendered, {} partly, {} blank, {} failed",
        findings.len(),
        if findings.len() == 1 { "" } else { "s" },
        coverage.rendered,
        coverage.partial.len(),
        coverage.blank.len(),
        coverage.failed.len()
    );
    if coverage.story_markup > 0 {
        println!(
            "  {} more in markup that exists only in stories",
            coverage.story_markup
        );
    }
    for entry in accepted {
        let note = if entry.count == 0 {
            " (matches nothing now; remove it)"
        } else {
            ""
        };
        println!(
            "  accepted {} x{} on `{}`: {}{note}",
            entry.rule, entry.count, entry.element, entry.reason
        );
    }
    for state in &coverage.partial {
        println!("  partly rendered: {state}");
    }
    for state in &coverage.blank {
        println!("  blank, not checked: {state}");
    }
    for state in &coverage.failed {
        println!("  not checked: {state}");
    }
    Ok(())
}

pub fn dump(dir: &Path, state: &State, document: &str, page: &Page) {
    let rows: Vec<serde_json::Value> = page
        .els
        .iter()
        .filter(|el| el.tag != "::pseudo")
        .map(|el| {
            serde_json::json!({
                "tag": el.tag, "class": el.class, "shown": el.shown(),
                "rect": [el.rect.x, el.rect.y, el.rect.w, el.rect.h],
                "surface": el.is_surface(), "borders": el.border_sides(),
            })
        })
        .collect();
    let name = format!("{}@{}.json", state.id.replace('/', "_"), state.width);
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(
        dir.join(&name),
        serde_json::to_vec(&rows).unwrap_or_default(),
    );
    let _ = std::fs::write(dir.join(name).with_extension("html"), document);
}

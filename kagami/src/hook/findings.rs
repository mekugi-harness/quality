//! The hook consumes the same public reports as standalone CLI users.
use super::Range;
use kagami::graph::dead::DeadReport;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

pub(super) struct Finding {
    pub key: String,
    pub sites: Vec<(String, Option<Range>)>,
    category: &'static str,
    detail: String,
}

pub(super) fn output(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).ok())?
}

fn span(item: &Value) -> Option<Range> {
    let lo = item["start_line"].as_u64()? as usize;
    Some((lo, item["end_line"].as_u64().map_or(lo, |v| v as usize)))
}

fn location(file: &str, lines: Option<Range>) -> String {
    match lines {
        Some((a, b)) if a != b => format!("{file}:{a}-{b}"),
        Some((a, _)) => format!("{file}:{a}"),
        None => file.to_owned(),
    }
}

pub(super) fn code(bin: &Path, root: &Path, shared: Option<DeadReport>) -> Option<Vec<Finding>> {
    let report = |args: &[&str]| -> Option<Value> {
        let data = output(
            Command::new(bin)
                .current_dir(root)
                .args(args)
                .args(["--format", "json", "--limit", "0"]),
        )?;
        serde_json::from_str(&data).ok()
    };
    let mut results = Vec::new();
    let dead = match shared {
        Some(report) => serde_json::to_value(report).ok()?,
        None => report(&["dead"])?,
    };
    for item in dead["symbols"].as_array()? {
        let name = item["symbol"].as_str()?;
        let file = item["file"].as_str()?;
        let lang = item["lang"].as_str()?;
        let kind = item["kind"].as_str()?;
        let lines = span(&item["span"]);
        let meta = ["kind", "reason", "confidence"]
            .iter()
            .filter_map(|key| item[key].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        results.push(Finding {
            key: format!("dead:{file}\0{lang}\0{kind}\0{name}"),
            category: "dead symbols (Kagami)",
            sites: vec![(file.to_owned(), lines)],
            detail: format!("{} `{name}` ({meta})", location(file, lines)),
        });
    }
    for item in report(&["similar", "--no-tests"])?.as_array()? {
        let mut keys = Vec::new();
        let mut sites = Vec::new();
        let mut labels = Vec::new();
        for side in ["a", "b"] {
            let name = item[format!("symbol_{side}")].as_str()?;
            let file = item[format!("file_{side}")].as_str()?;
            let lang = item[format!("lang_{side}")].as_str()?;
            let lines = span(&item[format!("span_{side}")]);
            keys.push(format!("{file}\0{lang}\0{name}"));
            sites.push((file.to_owned(), lines));
            labels.push(format!("{} `{name}`", location(file, lines)));
        }
        keys.sort();
        results.push(Finding {
            key: format!("similar:{}", keys.join("\0\0")),
            category: "similar pairs (Kagami)",
            sites,
            detail: format!(
                "{:.2} ({}): {}",
                item["score"].as_f64()?,
                item["match_kind"].as_str()?,
                labels.join(" <-> ")
            ),
        });
    }
    Some(results)
}

pub(super) fn visual(bin: &Path, root: &Path, build: &str) -> Option<Vec<Finding>> {
    let mut cmd = Command::new("timeout");
    cmd.current_dir(root)
        .args(["-k", "5", "180"])
        .arg(bin)
        .args(["check", build, "--format", "json", "--report-only"]);
    if root.join("src").exists() {
        cmd.args(["--source", "src"]);
    }
    let report: Value = serde_json::from_str(&output(&mut cmd)?).ok()?;
    let coverage = &report["coverage"];
    if coverage["rendered"].as_u64()? == 0
        && coverage["partial"].as_array().is_none_or(Vec::is_empty)
    {
        return None;
    }
    report["findings"]
        .as_array()?
        .iter()
        .map(|item| {
            let rule = item["rule"].as_str()?;
            let element = item["element"].as_str()?;
            let state = item["state"].as_str()?;
            let message = item["message"].as_str()?;
            let file = item["source"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!("src/{s}"))
                .or_else(|| {
                    item["story_file"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                });
            Some(Finding {
                key: serde_json::to_string(&[rule, element, state]).ok()?,
                category: "visual defects (Togi)",
                detail: format!(
                    "{}{state} [{rule}] {element}: {message}",
                    file.as_ref().map_or(String::new(), |f| format!("{f} "))
                ),
                sites: file
                    .into_iter()
                    .map(|f| {
                        // Togi displays path:line, optionally followed by a match count.
                        let path = f
                            .rsplit_once(':')
                            .filter(|(_, n)| {
                                n.split_whitespace()
                                    .next()
                                    .is_some_and(|s| s.parse::<usize>().is_ok())
                            })
                            .map_or(f.as_str(), |(p, _)| p);
                        (path.to_owned(), None)
                    })
                    .collect(),
            })
        })
        .collect()
}

pub(super) fn reason(root: &Path, findings: Vec<Finding>) -> String {
    let mut groups = BTreeMap::new();
    for item in findings {
        groups
            .entry(item.category)
            .or_insert_with(Vec::new)
            .push(item.detail);
    }
    let mut lines = vec![format!(
        "{}:\nNew findings since the last baseline (baseline refreshed):",
        root.display()
    )];
    for (category, items) in groups {
        lines.push(format!("New {category} ({}):", items.len()));
        lines.extend(items.iter().take(25).map(|s| format!("- {s}")));
        if items.len() > 25 {
            lines.push(format!("- ... and {} more", items.len() - 25));
        }
    }
    lines.push(
        "Fix unintended findings. If intentional, you may stop again without editing.".into(),
    );
    lines.join("\n")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn visual_matches_git_paths_but_displays_togi_line_locations() {
        let tmp = tempfile::tempdir().unwrap();
        let tool = tmp.path().join("togi");
        fs::write(&tool,r#"#!/bin/sh
echo '{"coverage":{"rendered":1},"findings":[
  {"source":"Header.tsx:42 (+2 more)","rule":"overlap","state":"default","element":"nav","message":"overlap"},
  {"source":"page.css:9","rule":"overflow","state":"default","element":"form","message":"overflow"}
]}'
"#).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let items = visual(&tool, tmp.path(), "dist").unwrap();
        assert_eq!(items[0].sites[0].0, "src/Header.tsx");
        assert!(items[0].detail.contains("Header.tsx:42 (+2 more)"));
        assert_eq!(items[1].sites[0].0, "src/page.css");
    }
}

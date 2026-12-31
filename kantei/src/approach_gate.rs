use crate::git::{self, ChangedFile};
use crate::kagami::FileStructure;
use crate::types::{ApproachGateDecision, ApproachGateMetrics, ApproachMode};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Serialize)]
pub struct FileGateSummary {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: String,
    pub added: usize,
    pub deleted: usize,
    pub branch_density: f64,
    pub new_state_types: Vec<String>,
    pub triggered_signals: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GateEvaluation {
    pub decision: ApproachGateDecision,
    pub file_summaries: Vec<FileGateSummary>,
    pub manifest_changes: Vec<String>,
    pub growth_focus: Option<String>,
}

pub fn is_manifest(path: &str) -> bool {
    matches!(
        path.rsplit('/').next(),
        Some("Cargo.toml" | "package.json" | "go.mod" | "pyproject.toml")
    )
}

pub fn is_vendored(path: &str) -> bool {
    path.split('/')
        .any(|part| matches!(part, "vendor" | "node_modules" | ".venv"))
}

// Ignore pure reindentation and line wrapping without normalizing away
// the token boundaries of a real change.
fn formatting_only(diff: &str) -> bool {
    let body = diff.lines().skip_while(|line| !line.starts_with("@@ "));
    let tokens = |side| {
        body.clone()
            .filter_map(move |line| line.strip_prefix(side))
            .flat_map(str::split_whitespace)
    };
    tokens('+').eq(tokens('-'))
}

pub fn evaluate_gate_for_diff(
    mode: ApproachMode,
    files: &[ChangedFile],
    diffs: &git::PinnedDiff,
    generated: &HashSet<String>,
    structure: &HashMap<String, FileStructure>,
    growth_focus: Option<String>,
) -> GateEvaluation {
    if mode == ApproachMode::Off {
        return GateEvaluation {
            decision: ApproachGateDecision {
                triggered: false,
                override_mode: mode,
                reasons: Vec::new(),
                metrics: ApproachGateMetrics::default(),
            },
            file_summaries: Vec::new(),
            manifest_changes: Vec::new(),
            growth_focus,
        };
    }

    let mut manifest_changes = Vec::new();
    let mut prod_files = Vec::new();
    for f in files {
        if f.is_test || f.status == "R100" || generated.contains(&f.path) || is_vendored(&f.path) {
            continue;
        }
        // Include dependency changes in a triggered packet, not in growth.
        if is_manifest(&f.path) {
            manifest_changes.push(f.path.clone());
            continue;
        }
        let name = f
            .path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name == "license"
            || [
                ".md", ".mdx", ".rst", ".txt", ".snap", ".pb.rs", ".json", ".toml", ".yaml",
                ".yml", ".ini", ".cfg",
            ]
            .iter()
            .any(|ext| name.ends_with(ext))
            || (f.added > 0 && diffs.get(&f.path).is_some_and(formatting_only))
        {
            continue;
        }
        prod_files.push(f);
    }
    let prod_added_loc: usize = prod_files.iter().map(|f| f.added).sum();
    let prod_deleted_loc: usize = prod_files.iter().map(|f| f.deleted).sum();
    let prod_net_loc: isize = prod_added_loc as isize - prod_deleted_loc as isize;
    let max_file_added_loc: usize = prod_files.iter().map(|f| f.added).max().unwrap_or(0);

    let mut reasons_set = BTreeSet::new();
    let mut max_branch_density: f64 = 0.0;
    let mut structural_mechanism_hits: usize = 0;
    let mut surface = HashMap::new();
    let mut file_summaries: Vec<FileGateSummary> = Vec::new();

    if prod_added_loc >= 500 {
        reasons_set.insert("volume_concentration");
    }

    for f in &prod_files {
        let facts = structure.get(&f.path);
        let mut file_signals: Vec<String> = Vec::new();

        // Signal 1: Single-file net-new subsystem concentration
        let ratio = f.added as f64 / f.deleted.max(1) as f64;
        if f.added >= 250 && ratio >= 2.0 {
            reasons_set.insert("volume_concentration");
            file_signals.push("volume_concentration".to_string());
        }

        // Signal 2: High branch density OR stateful enum (>=6 variants) + match/switch loop
        let branch_tokens = facts.map_or_else(
            || diffs.added_lines(&f.path).map(git::count_branches).sum(),
            |s| s.branches,
        );
        let density = if f.added > 0 {
            branch_tokens as f64 / f.added as f64
        } else {
            0.0
        };
        if density > max_branch_density {
            max_branch_density = density;
        }
        let has_state_machine_enum = facts.is_some_and(|s| s.large_enum && s.dispatch);
        let new_state_types = facts.map(|s| s.state_types.clone()).unwrap_or_default();
        if (f.added >= 150 && density >= 0.14) || has_state_machine_enum {
            reasons_set.insert("branch_density");
            file_signals.push("branch_density".to_string());
        }

        // Medium-sized mechanisms need structural evidence, not domain names.
        if f.added >= 80 && facts.is_some_and(|s| structural_mechanism(s, density)) {
            structural_mechanism_hits += 1;
            reasons_set.insert("structural_mechanism");
            file_signals.push("structural_mechanism".to_string());
        }

        if f.status == "A"
            && let Some(facts) = facts.filter(|s| s.state_heavy())
        {
            surface.insert(f.path.as_str(), facts);
        }

        file_summaries.push(FileGateSummary {
            path: f.path.clone(),
            old_path: f.old_path.clone(),
            status: f.status.clone(),
            added: f.added,
            deleted: f.deleted,
            branch_density: (density * 1000.0).round() / 1000.0,
            new_state_types,
            triggered_signals: file_signals,
        });
    }

    let surface_expansion_files = if narrow_surface(&prod_files, &surface) {
        reasons_set.insert("surface_expansion");
        for summary in &mut file_summaries {
            if surface.contains_key(summary.path.as_str()) {
                summary
                    .triggered_signals
                    .push("surface_expansion".to_string());
            }
        }
        surface.len()
    } else {
        0
    };

    let mut reasons: Vec<String> = reasons_set.into_iter().map(str::to_string).collect();

    let metrics = ApproachGateMetrics {
        prod_added_loc,
        prod_deleted_loc,
        prod_net_loc,
        max_file_added_loc,
        max_branch_density: (max_branch_density * 1000.0).round() / 1000.0,
        structural_mechanism_hits,
        surface_expansion_files,
    };

    if growth_focus.is_some() {
        reasons.push("fix_growth".to_string());
    }

    let triggered = match mode {
        ApproachMode::Off => false,
        ApproachMode::Always => {
            if reasons.is_empty() {
                reasons.push("forced".to_string());
            }
            true
        }
        // The entire patch may shrink while the latest fix expands.
        ApproachMode::Auto if growth_focus.is_some() => true,
        ApproachMode::Auto => {
            if prod_added_loc == 0 || (prod_net_loc < 0 && structural_mechanism_hits == 0) {
                reasons.clear();
                false
            } else {
                !reasons.is_empty()
            }
        }
    };

    file_summaries.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.path.cmp(&b.path)));

    GateEvaluation {
        decision: ApproachGateDecision {
            triggered,
            override_mode: mode,
            reasons,
            metrics,
        },
        file_summaries,
        manifest_changes,
        growth_focus,
    }
}

fn narrow_surface(files: &[&ChangedFile], surface: &HashMap<&str, &FileStructure>) -> bool {
    if surface.is_empty() {
        return false;
    }
    // Even without graph coverage, the remaining files are an upper bound.
    if files.len() - surface.len() <= 2 {
        return true;
    }
    let external: HashSet<_> = files
        .iter()
        .map(|f| f.path.as_str())
        .filter(|path| !surface.contains_key(path))
        .collect();
    let mut callers = HashSet::new();
    for facts in surface.values() {
        let Some(paths) = &facts.changed_callers else {
            return false;
        };
        for path in paths {
            if external.contains(path.as_str()) && callers.insert(path) && callers.len() > 2 {
                return false;
            }
        }
    }
    true
}

fn structural_mechanism(s: &FileStructure, density: f64) -> bool {
    let has_state = !s.state_types.is_empty();
    (density >= 0.14 || s.nested_branches >= 3)
        && (!s.low_level.is_empty()
            || (s.loops && (s.dispatch || s.jump || has_state))
            || (has_state && s.dispatch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kagami::parse_changed_file_lines;

    fn evaluate_gate(
        mode: ApproachMode,
        files: &[ChangedFile],
        added: &HashMap<String, Vec<String>>,
    ) -> ApproachGateDecision {
        let generated = files
            .iter()
            .filter(|f| git::is_generated_or_artifact(&f.path, &[]))
            .map(|f| f.path.clone())
            .collect();
        let mut patch = String::new();
        for (path, lines) in added {
            patch.push_str(&format!(
                "diff --git a/{path} b/{path}\n@@ -0,0 +1,{} @@\n",
                lines.len()
            ));
            for line in lines {
                patch.push_str(&format!("+{line}\n"));
            }
        }
        let diff = git::PinnedDiff::parse(patch);
        let sources: Vec<_> = added
            .iter()
            .map(|(path, lines)| (path, lines.join("\n")))
            .collect();
        let (_, structure) = kagami::graph::CodeGraph::build_from_sources_with_syntax(
            &sources,
            &Default::default(),
            |path, syntax| {
                FileStructure::inspect(syntax, &parse_changed_file_lines(diff.get(path)?))
            },
        )
        .unwrap();
        evaluate_gate_for_diff(mode, files, &diff, &generated, &structure, None).decision
    }

    fn prod_file(path: &str, status: &str, added: usize, deleted: usize) -> ChangedFile {
        ChangedFile {
            path: path.to_string(),
            old_path: None,
            status: status.to_string(),
            is_test: ::kagami::lang::is_test_path(path),
            added,
            deleted,
        }
    }

    #[test]
    fn test_clean_and_test_only_short_circuit() {
        let files = vec![
            prod_file("tests/foo_test.rs", "A", 800, 0),
            prod_file("README.md", "M", 600, 10),
            prod_file("Cargo.lock", "M", 1200, 50),
            prod_file("src/dist/runtime.mjs", "M", 900, 0),
        ];
        let decision = evaluate_gate(ApproachMode::Auto, &files, &HashMap::new());
        assert!(!decision.triggered);
        assert_eq!(decision.metrics.prod_added_loc, 0);
        assert!(decision.reasons.is_empty());
    }

    #[test]
    fn test_r100_pure_rename_excluded_vs_edited_rename_kept() {
        let pure_rename = vec![prod_file("src/moved.rs", "R100", 600, 600)];
        let d1 = evaluate_gate(ApproachMode::Auto, &pure_rename, &HashMap::new());
        assert!(!d1.triggered);
        assert_eq!(d1.metrics.prod_added_loc, 0);

        let edited_rename = vec![prod_file("src/moved_and_grown.rs", "R085", 520, 100)];
        let d2 = evaluate_gate(ApproachMode::Auto, &edited_rename, &HashMap::new());
        assert!(d2.triggered);
        assert!(d2.reasons.contains(&"volume_concentration".to_string()));
    }

    #[test]
    fn test_signal_1_volume_concentration_single_file_ratio() {
        let files = vec![prod_file("src/new_engine.rs", "A", 260, 10)];
        let d = evaluate_gate(ApproachMode::Auto, &files, &HashMap::new());
        assert!(d.triggered);
        assert!(d.reasons.contains(&"volume_concentration".to_string()));

        // Mechanical rewrite (260 added, 200 deleted -> ratio 1.3 < 2.0, total < 500) should NOT trigger Signal 1
        let rewrite = vec![prod_file("src/refactor.rs", "M", 260, 200)];
        let d2 = evaluate_gate(ApproachMode::Auto, &rewrite, &HashMap::new());
        assert!(!d2.triggered);
    }

    #[test]
    fn test_signal_2_branch_density_and_state_machine_enum() {
        let mut added = HashMap::new();
        let mut lines = Vec::new();
        for _ in 0..30 {
            lines.push("if a && b { do_x(); }".to_string());
        }
        for _ in 0..130 {
            lines.push("let x = 1;".to_string());
        }
        added.insert("src/branchy.rs".to_string(), lines);
        let files = vec![prod_file("src/branchy.rs", "M", 160, 10)];
        let d = evaluate_gate(ApproachMode::Auto, &files, &added);
        assert!(d.triggered);
        assert!(d.reasons.contains(&"branch_density".to_string()));

        // Enum with >= 6 variants + match over State
        let mut enum_added = HashMap::new();
        enum_added.insert(
            "src/fsm.rs".to_string(),
            vec![
                "enum LexerState {".to_string(),
                "    Init,".to_string(),
                "    SingleQuote,".to_string(),
                "    DoubleQuote,".to_string(),
                "    HeredocHeader,".to_string(),
                "    HeredocBody,".to_string(),
                "    Escape,".to_string(),
                "}".to_string(),
                "match state { _ => {} }".to_string(),
            ],
        );
        let files2 = vec![prod_file("src/fsm.rs", "A", 40, 0)];
        let d2 = evaluate_gate(ApproachMode::Auto, &files2, &enum_added);
        assert!(d2.triggered);
        assert!(d2.reasons.contains(&"branch_density".to_string()));
    }

    #[test]
    fn medium_mechanisms_need_dense_control_flow_and_structure() {
        let path = "src/engine.rs";
        let evaluate = |signature: &str, n: usize, branch: &str| {
            let mut lines = vec![signature.to_owned()];
            lines.extend(vec![branch.to_owned(); 12]);
            lines.resize(n, "work();".to_owned());
            let files = [prod_file(path, "M", n, 120)];
            evaluate_gate(
                ApproachMode::Auto,
                &files,
                &HashMap::from([(path.to_owned(), lines)]),
            )
        };
        // The structural signal also applies to a net reduction.
        let dense = "if next { emit(); }";
        for signature in [
            "while alive { match input { _ => {} } }",
            "unsafe { foreign(); }",
        ] {
            let gate = evaluate(signature, 80, dense);
            assert_eq!(gate.reasons, ["structural_mechanism"]);
            assert!(gate.triggered);
            assert!(!evaluate(signature, 79, dense).triggered);
            assert!(!evaluate(signature, 80, "emit();").triggered);
        }
        assert!(!evaluate("let mut escaped = input.as_bytes();", 80, dense).triggered);
    }

    #[test]
    fn unsupported_syntax_keeps_density_without_inventing_structure() {
        let path = "src/example.py";
        let decide = |n| {
            let files = [prod_file(path, "A", n, 0)];
            let lines = vec!["if ready: print('unsafe')".to_owned(); n];
            evaluate_gate(
                ApproachMode::Auto,
                &files,
                &HashMap::from([(path.to_owned(), lines)]),
            )
        };
        assert!(!decide(100).triggered);
        assert_eq!(decide(150).reasons, ["branch_density"]);
    }

    #[test]
    fn configuration_and_rewrapped_code_do_not_count_toward_growth() {
        let files = [
            prod_file("Cargo.toml", "M", 600, 0),
            prod_file("config.yaml", "A", 600, 0),
            prod_file("src/wrap.rs", "M", 600, 300),
        ];
        let diff = git::PinnedDiff::parse(format!(
            "diff --git a/src/wrap.rs b/src/wrap.rs\n@@ -1,300 +1,600 @@\n{}",
            "-let item = value;\n+let item =\n+   value;\n".repeat(300),
        ));
        let gate = evaluate_gate_for_diff(
            ApproachMode::Auto,
            &files,
            &diff,
            &HashSet::new(),
            &HashMap::new(),
            None,
        );
        assert!(!gate.decision.triggered);
        assert_eq!(gate.decision.metrics.prod_added_loc, 0);
    }

    #[test]
    fn test_signal_4_surface_expansion() {
        let mut added = HashMap::new();
        added.insert(
            "src/shell_edit_stream.rs".to_string(),
            vec![
                "pub struct Projector { a: u8, b: u8, c: u8 }".to_string(),
                "struct InnerA {".to_string(),
                "    f1: usize,".to_string(),
                "    f2: usize,".to_string(),
                "    f3: usize,".to_string(),
                "}".to_string(),
                "struct InnerB {".to_string(),
                "    x: String,".to_string(),
                "    y: String,".to_string(),
                "    z: String,".to_string(),
                "}".to_string(),
                "enum ModeKind {".to_string(),
                "    One,".to_string(),
                "    Two,".to_string(),
                "    Three,".to_string(),
                "}".to_string(),
            ],
        );
        let files = vec![
            prod_file("src/shell_edit_stream.rs", "A", 80, 0),
            prod_file("src/handler.rs", "M", 10, 2),
        ];
        let d = evaluate_gate(ApproachMode::Auto, &files, &added);
        assert!(d.triggered);
        assert!(d.reasons.contains(&"surface_expansion".to_string()));
        assert_eq!(d.metrics.surface_expansion_files, 1);
    }

    #[test]
    fn test_override_modes() {
        let small = vec![prod_file("src/lib.rs", "M", 5, 1)];
        let on = evaluate_gate(ApproachMode::Always, &small, &HashMap::new());
        assert!(on.triggered);
        assert_eq!(on.override_mode, ApproachMode::Always);
        assert_eq!(on.reasons, ["forced"]);

        let big = vec![prod_file("src/big.rs", "A", 1000, 0)];
        let off = evaluate_gate(ApproachMode::Off, &big, &HashMap::new());
        assert!(!off.triggered);
        assert_eq!(off.override_mode, ApproachMode::Off);
    }

    #[test]
    fn test_diff_header_with_spaces_and_quotes() {
        let raw = "diff --git a/src/Preview Engine.ts b/src/Preview Engine.ts\n\
+++ b/src/Preview Engine.ts\t\n\
@@ -1 +1,3 @@\n\
 unchanged\n\
+const bytes = input.as_bytes();\n\
+const in_quote = false;\n\
diff --git \"a/src/dir\\tquoted.rs\" \"b/src/dir\\tquoted.rs\"\n\
+++ \"b/src/dir\\tquoted.rs\"\n\
@@ -0,0 +1,1 @@\n\
+let x = 1;\n";
        let diffs = git::PinnedDiff::parse(raw.into());
        assert_eq!(
            diffs
                .added_lines("src/Preview Engine.ts")
                .collect::<Vec<_>>(),
            ["const bytes = input.as_bytes();", "const in_quote = false;",]
        );
        assert_eq!(
            diffs.added_lines("src/dir\tquoted.rs").collect::<Vec<_>>(),
            ["let x = 1;"]
        );
    }

    #[test]
    fn test_compact_single_line_types_trigger_surface_expansion() {
        let mut added = HashMap::new();
        added.insert(
            "src/compact.ts".to_string(),
            vec![
                "enum A { One, Two, Three }".to_string(),
                "enum B { Alpha, Beta, Gamma }".to_string(),
                "enum C { X = 1, Y = 2, Z = 3 }".to_string(),
            ],
        );
        let files = vec![
            prod_file("src/compact.ts", "A", 30, 0),
            prod_file("src/caller.ts", "M", 5, 1),
        ];
        let d = evaluate_gate(ApproachMode::Auto, &files, &added);
        assert!(d.triggered);
        assert!(d.reasons.contains(&"surface_expansion".to_string()));
        assert_eq!(d.metrics.surface_expansion_files, 1);
    }
}

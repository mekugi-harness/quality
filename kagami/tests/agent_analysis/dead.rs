use super::*;

#[test]
fn distinguishes_unreferenced_cycles_and_test_only_paths_without_filtering_roots() {
    let dir = project(&[
        (
            "main.rs",
            r#"fn main() { ping(); register(callback); }
fn register(f: fn()) { f() }
fn callback() { active(); }
fn active() {}
fn ping() { pong(); }
fn pong() { ping(); }
fn feeder() { a(); }
fn a() { b(); }
fn b() { a(); }
fn special() { internal(); }
fn internal() {}
pub fn tested() { help(); }
fn help() {}
#[test]
fn smoke() { tested(); }
"#,
        ),
        (".deadcode-allowlist", "special\n"),
    ]);
    let report = json(dir.path(), &["dead", "--limit", "1"]);
    assert_eq!(report["total_dead"], 5, "{report}");
    let group = &report["cycles"][0];
    assert_eq!(group["members"][0]["symbol"], "a");
    assert_eq!(group["members"][1]["symbol"], "b");
    assert_eq!(group["edges"][0]["line"], 8);
    assert_eq!(group["edges"][1]["line"], 9);
    let tested = json(dir.path(), &["dead", "--explain", "main.rs", "tested"]);
    assert_eq!(tested["detail"]["test_path"][0]["symbol"], "smoke");
    assert_eq!(tested["detail"]["public"], true);
    let dep = json(dir.path(), &["dead", "--explain", "main.rs", "help"]);
    assert_eq!(dep["detail"]["test_path"][0]["line"], 15);
    assert_eq!(dep["detail"]["test_path"][1]["line"], 12);
    assert_eq!(dep["detail"]["exposure"]["source"]["symbol"], "tested");
    let audit = run(dir.path(), &["dead"]);
    assert!(
        audit.contains("tests only: `smoke` L15 → `tested` L12 (public API)"),
        "{audit}"
    );
    let why = run(dir.path(), &["dead", "--explain", "main.rs", "help"]);
    assert!(
        why.contains("`smoke` at `main.rs:15` → `tested` at `main.rs:12` → `help`"),
        "{why}"
    );
    let md = run(dir.path(), &["dead", "--scope", "all"]);
    assert_eq!(md.matches("Unreachable cycle").count(), 1, "{md}");
    assert!(md.contains("feeder") && !md.contains("tested"), "{md}");
    let limited = run(dir.path(), &["dead", "--limit", "1"]);
    assert!(limited.contains("dead --limit 0"), "{limited}");
    let all = json(dir.path(), &["dead", "--scope", "all", "--no-clusters"]);
    assert_eq!(all["total_dead"], 1);
    assert_eq!(all["symbols"][0]["symbol"], "feeder");
}

#[test]
fn deep_test_paths_keep_both_ends_and_expand_one_proof_at_a_time() {
    let dir = project(&[(
        "lib.rs",
        r#"#[test]
fn smoke() { a(); }
fn a() { b(); }
fn b() { c(); }
fn c() { d(); }
fn d() { e(); }
fn e() { f(); }
fn f() { g(); }
fn g() { last(); }
fn last() {}
"#,
    )]);
    let report = json(dir.path(), &["dead"]);
    let details = report["details"].as_array().unwrap();
    let last = details
        .iter()
        .find(|d| d["target"]["symbol"] == "last")
        .unwrap();
    let names = |d: &Value| {
        d["test_path"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["symbol"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(last), ["smoke", "e", "f", "g"]);
    assert_eq!(last["test_path_omitted"], 4);
    assert_eq!(last["test_path"][0]["line"], 2);
    assert_eq!(last["test_path"][3]["line"], 9);
    let md = run(dir.path(), &["dead", "--limit", "0"]);
    assert!(md.contains("4 omitted") && md.contains("--explain"), "{md}");

    let explain = json(dir.path(), &["dead", "--explain", "lib.rs", "last"]);
    assert_eq!(
        names(&explain["detail"]),
        ["smoke", "a", "b", "c", "d", "e", "f", "g"]
    );
    assert_eq!(explain["detail"]["test_path_omitted"], 0);
}

#[test]
fn file_ownership_checks_side_effects_modules_embeds_and_liveness() {
    let dir = project(&[
        ("app.ts", "import './loaded.js';\nimport('./lazy');\n"),
        ("loaded.ts", "function local() {}\n"),
        ("lazy.ts", "function helper() {}\n"),
        (
            "app.js",
            "const ops = require(/* plugin */ './ops');\n\
             ops[process.argv[2]]();\n\
             loader.require('./lost');\n\
             function read(require) { return require('./lost'); }\n\
             read(path => path);\n",
        ),
        ("ops.js", "export function clean() { return 'ok'; }\n"),
        ("lost.ts", "function stray() {}\n"),
        (
            "main.rs",
            "mod loaded;\nfn main() { include_str!(\"data.rs\"); }\n",
        ),
        ("loaded.rs", "fn unused() {}\n"),
        ("data.rs", "fn data() {}\n"),
        ("old.rs", "fn lost() {}\n"),
        (
            "main.go",
            "package main\nimport _ \"embed\"\n//go:embed assets/*.ts\nvar data string\nfunc main() {}\n",
        ),
        ("assets/embed.ts", "function embedded() {}\n"),
    ]);
    let cold = json(dir.path(), &["dead"]);
    assert_eq!(
        cold["orphan_files"],
        serde_json::json!(["lost.ts", "old.rs"]),
        "{cold}"
    );
    let warm = json(dir.path(), &["dead"]);
    assert_eq!(warm, cold);
    let scoped = json(dir.path(), &["dead", "--path", "loaded.ts"]);
    assert_eq!(scoped["orphan_files"], serde_json::json!([]));
    assert_eq!(scoped["total_dead"], 1);
}

#[test]
fn check_live_guards_with_local_evidence_not_caller_counts_or_impure_tests() {
    let dir = project(&[
        (
            "main.rs",
            r#"fn main() { check(true); }
fn check(flag: bool) {
    if flag { return; }
    if flag { println!("never"); }
    if false { println!("off"); }
    if read() { return; }
    if read() { println!("retry"); }
}
fn read() -> bool { false }
fn unused(x: bool) {
    if x { return; }
    if x { println!("not in a live function"); }
}
"#,
        ),
        (
            "cmd/main.go",
            r#"package main
func main() {
    x := 2
    if x == 1 { return }
    if x == 1 { println("never") }
    if x == 2 { return }
    x++
    if x == 2 { println("different") }
}
"#,
        ),
    ]);
    let report = json(dir.path(), &["dead"]);
    let b = report["branches"].as_array().unwrap();
    assert_eq!(b.len(), 3, "{report}");
    assert_eq!(b[0]["condition"], "x == 1");
    assert_eq!(b[0]["returned_at"], 4);
    assert_eq!(b[1]["line"], 4);
    assert_eq!(b[1]["returned_at"], 3);
    assert_eq!(b[2]["condition"], "false");
    assert!(
        json(dir.path(), &["dead", "--kinds", "types"])["branches"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn guard_evidence_belongs_to_the_indexed_function() {
    use kagami::graph::CodeGraph;
    let text = "fn main() {\n    if false { return; }\n}";
    let dir = project(&[("main.rs", text)]);
    let root = dir.path();
    let files = kagami::walker::discover_files(root, &globset::GlobSet::empty(), None).unwrap();
    let snap = CodeGraph::build_for_query(root, &files, false, false, &Default::default())
        .unwrap()
        .into_snapshot()
        .unwrap();
    let query = || {
        snap.audit(&Default::default(), |file| {
            fs::read_to_string(root.join(file)).ok()
        })
    };
    let original = query();
    assert_eq!(original.branches.len(), 1, "{original:?}");
    assert!(original.gaps.skipped.is_empty());
    fs::write(root.join("main.rs"), text.replace("main", "next")).unwrap();
    let stale = query();
    assert!(stale.branches.is_empty(), "{stale:?}");
    assert_eq!(stale.gaps.skipped, ["main.rs"]);
}

#[test]
fn skipped_source_qualifies_an_empty_report_and_explanation() {
    let dir = project(&[("main.rs", "fn main() {}")]);
    fs::write(dir.path().join("lost.rs"), [0xff, 0, 0xff]).unwrap();
    let md = run(dir.path(), &["dead"]);
    assert!(md.contains("Partial") && md.contains("lost.rs"), "{md}");
    let report = json(dir.path(), &["dead", "--explain", "main.rs", "main"]);
    assert_eq!(report["skipped"][0], "lost.rs");
    assert_eq!(report["status"], "live");
}

#[test]
fn parser_recovery_qualifies_dead_and_explain_even_outside_the_result_filter() {
    let dir = project(&[
        ("lib.ts", "export function status() { return 0; }"),
        (
            "main.ts",
            "import {status} from './lib';\nexport function load( {return status( ; }\n",
        ),
    ]);
    for args in [
        &["dead", "--path", "lib.ts"][..],
        &["dead", "--explain", "lib.ts", "status"],
    ] {
        let text = run(dir.path(), args);
        assert!(
            text.contains("Partial") && text.contains("main.ts:2"),
            "{text}"
        );
        let report = json(dir.path(), args);
        assert_eq!(report["recovered"]["main.ts"], 2, "{report}");
    }
}

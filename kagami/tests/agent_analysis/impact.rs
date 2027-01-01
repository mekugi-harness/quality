use super::*;

#[test]
fn batch_retains_results_and_ambiguous_names_do_not_fall_back() {
    let dir = project(&[(
        "lib.rs",
        "struct A;\nimpl A { fn new() -> Self { A } }\nstruct B;\nimpl B { fn new() -> Self { B } }\nfn renew() {}\nfn start(){ A::new(); B::new(); }\n",
    )]);
    let output = cli(dir.path())
        .args([
            "blast-radius",
            "--format",
            "json",
            "--target",
            "lib.rs",
            "new",
            "--target",
            "lib.rs",
            "A::new",
            "--target",
            "lib.rs",
            "new@4",
            "--target",
            "lib.rs",
            "ren",
            "--target",
            "lib.rs",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let results: Value = serde_json::from_slice(&output.stdout).unwrap();
    let diag = results[0]["error"].as_str().unwrap();
    assert!(
        diag.contains("lib.rs:2")
            && diag.contains("lib.rs:4")
            && diag.contains("A::new@2")
            && diag.contains("B::new@4"),
        "{diag}"
    );
    for (idx, expected) in [(1, "A::new"), (2, "B::new")] {
        assert_eq!(results[idx]["target"]["qualified_name"], expected);
        assert_eq!(results[idx]["consumers"][0]["owner"]["symbol"], "start");
    }
    assert!(results[3]["error"].as_str().unwrap().contains("renew"));
    assert_eq!(results[4]["target"]["name"], "<file>");
    let dead = cli(dir.path())
        .args(["dead", "--explain", "lib.rs", "new"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&dead.stderr).contains(diag));
}

#[test]
fn show_actual_uses_including_unregistered_strings_and_distinguish_callbacks() {
    let dir = project(&[
        (
            "commands.ts",
            "export function exportCsv() {return 2;}\nexport function other() {}\n",
        ),
        (
            "menu.ts",
            r#"import * as commands from "./commands";
export function menu(){
  commands["exportCsv"]();
  commands.exportCsv();
  commands.exportCsv();
  [1].map(commands.exportCsv);
}
function shadow(commands: any) { commands["exportCsv"](); }
export function start(){ menu(); }"#,
        ),
        (
            "tests/test.ts",
            "import { exportCsv } from '../commands';\nexportCsv();",
        ),
        ("README.md", "See [commands](commands.ts)."),
    ]);
    let root = dir.path();
    let args = [
        "blast-radius",
        "commands.ts",
        "exportCsv",
        "--direction",
        "callers",
    ];
    let view = json(root, &args);
    let sites = view["consumers"].as_array().unwrap();
    for (rel, lines) in [
        ("call", vec![4, 5]),
        ("callback", vec![6]),
        ("string lookup", vec![3]),
    ] {
        assert!(
            sites.iter().any(|s| s["relation"] == rel
                && s["lines"] == serde_json::json!(lines)
                && s["owner"]["symbol"] == "menu"),
            "{view}"
        );
    }
    assert!(sites.iter().all(|s| s["owner"]["symbol"] != "shadow"));
    assert!(sites.iter().any(|s| s["audience"] == "test"), "{view}");
    assert!(sites.iter().any(|s| s["relation"] == "file link"));
    assert_eq!(view["indirect"][0]["first_hop"]["symbol"], "menu");
    assert!(view["siblings"].as_array().unwrap().is_empty());
    assert_eq!(view, json(root, &args));
    assert_eq!(view, json(root, &[&args[..], &["--no-cache"]].concat()));
    let md = run(root, &[&args[..], &["--limit", "1"]].concat());
    assert!(
        md.contains("menu.ts:4,5") && md.contains("--limit 0"),
        "{md}"
    );
    let focused = json(root, &[&args[..], &["--focus", "tests"]].concat());
    // One production caller, one indirect caller and a README link.
    assert_eq!(focused["outside_focus"], 3);
    assert_eq!(focused["consumers_outside_focus"], 1);
    let md = run(
        root,
        &[&args[..], &["--focus", "tests", "README.md", "--path", "."]].concat(),
    );
    let (_, expand) = md.split_once("Expand: ").unwrap();
    assert!(
        expand.contains("--limit 0") && expand.contains("--path") && !expand.contains("--focus"),
        "{md}"
    );
    assert_eq!(focused["consumers"].as_array().unwrap().len(), 1);
    let filtered = run(
        root,
        &[&args[..], &["--path", "tests", "commands.ts"]].concat(),
    );
    assert!(filtered.contains("Restricted index") && !filtered.contains("menu.ts"));
}

#[test]
fn typed_field_uses_take_priority_over_unresolved_receivers() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Audit { code: u32 }
struct Trace { code: u32 }
#[derive(Serialize)]
struct Record { code: u32 }
fn read(x: T, a: Audit) {
    let _ = x.code;
    let _ = x.code;
    let _ = a.code;
}
fn save() { read(); }
fn display(r: Record) -> u32 {
    r
        .code
}
"#,
    )]);
    let report = json(dir.path(), &["blast-radius", "lib.rs", "Record::code"]);
    let sites = report["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 1, "{report}");
    assert_eq!(sites[0]["owner"]["symbol"], "display");
    assert_eq!(sites[0]["lines"], serde_json::json!([13]));
    assert_eq!(report["unresolved"][0]["line"], 6);
    assert_eq!(report["unresolved"][1]["line"], 7);
    assert_eq!(report["indirect"], serde_json::json!([]));

    let r = json(dir.path(), &["blast-radius", "lib.rs", "Audit::code"]);
    assert_eq!(r["consumers"][0]["lines"], serde_json::json!([8]));
    assert_eq!(r["consumers"][0]["confidence"], "resolved");
    assert_eq!(r["consumers"][1]["lines"], serde_json::json!([6, 7]));
    assert_eq!(r["consumers"][1]["confidence"], "heuristic");
    assert_eq!(r["impacts"][0]["confidence"], "resolved");
    assert_eq!(r["indirect"][0]["confidence"], "resolved");
    assert_eq!(r["unresolved"], serde_json::json!([]));
}

#[test]
fn attribute_covered_members_are_targets_not_executable_roots() {
    let dir = project(&[
        (
            "src/main.rs",
            r#"#[cfg(test)]
mod fixtures;
#[derive(Serialize)]
struct Span { start: u32, end: u32 }
struct Config {
    #[allow(dead_code)]
    id: u32,
}
fn show(s: Span) -> u32 { s.start }
fn main() { show(Span { start: 0, end: 1 }); }"#,
        ),
        (
            "src/fixtures.rs",
            r#"use super::Span;
#[derive(Deserialize)]
enum Mode { One, Two }
#[derive(PartialEq)]
struct Key { main: usize }
fn check(s: Span) -> u32 { s.start + s.end }"#,
        ),
    ]);
    let r = json(dir.path(), &["blast-radius", "src/main.rs", "Span::start"]);
    let sites = r["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 2, "{r}");
    for (site, name, audience) in [
        (&sites[0], "show", "production"),
        (&sites[1], "check", "test"),
    ] {
        assert_eq!(site["owner"]["symbol"], name);
        assert_eq!(site["audience"], audience);
        assert_eq!(site["confidence"], "resolved");
    }
    let why = |name: &str| json(dir.path(), &["dead", "--explain", "src/main.rs", name]);
    let read = why("Span::start");
    assert_eq!(read["status"], "live");
    assert_eq!(read["steps"][1]["symbol"]["name"], "show");
    for name in ["Span::end", "Config::id"] {
        let result = why(name);
        assert_eq!(result["status"], "excluded", "{result}");
        let md = run(dir.path(), &["dead", "--explain", "src/main.rs", name]);
        assert!(md.contains("attribute"), "{md}");
    }
}

#[test]
fn variants_interfaces_and_registrations_are_peers_not_all_nearby_symbols() {
    let dir = project(&[(
        "lib.rs",
        r#"#[derive(Deserialize)]
enum Choice { Csv, Json }
enum Other { Csv, Yaml }
trait Print { fn render(&self); }
struct Page;
struct Menu;
impl Print for Page { fn render(&self) {} }
impl Print for Menu { fn render(&self) {} }
fn register(s:&str, f:fn()) {}
fn save() {}
fn undo() {}
fn unrelated() {}
fn setup() {
    register("save",save);
    register("undo",undo);
    unrelated();
}
fn second() { register("other", unrelated); }
fn run() { let x = Choice::Csv; }
"#,
    )]);
    for (q, want) in [
        ("Choice::Csv", "Choice::Json"),
        ("Page::render", "Menu::render"),
        ("save", "undo"),
    ] {
        let r = json(dir.path(), &["blast-radius", "lib.rs", q]);
        let peers = r["siblings"].as_array().unwrap();
        assert_eq!(peers.len(), 1, "{q}: {r}");
        assert_eq!(peers[0]["symbol"], want);
        if q == "Choice::Csv" {
            assert!(
                r["consumers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["relation"] == "construction")
            );
        }
    }
}

#[test]
fn wire_sites_keep_each_contract_without_multiplying_callers() {
    let dir = project(&[
        (
            "main.rs",
            "fn main() {\n    send();\n}\nfn send() {\n    let a = \"turn/started\";\n    let b = \"turn/completed\";\n    let c = \"turn/started\";\n}\n",
        ),
        (
            "handlers.go",
            "package handlers\nfunc rpc() {\n println(\"turn/completed\")\n println(\"turn/started\")\n}\n",
        ),
    ]);
    let args = [
        "blast-radius",
        "handlers.go",
        "rpc",
        "--direction",
        "callers",
    ];
    let report = json(dir.path(), &args);
    let uses = report["consumers"].as_array().unwrap();
    assert_eq!(uses.len(), 2, "{report}");
    for (key, lines) in [
        ("WireContract:rpc:turn/started", vec![5, 7]),
        ("WireContract:rpc:turn/completed", vec![6]),
    ] {
        let site = uses.iter().find(|s| s["via_bridge"] == key).unwrap();
        assert_eq!(site["owner"]["symbol"], "send");
        assert_eq!(site["lines"], serde_json::json!(lines));
    }
    assert_eq!(report["total_impacted"], 2);
    assert_eq!(
        report["impacts"][0]["via_bridge"],
        "WireContract:rpc:turn/started"
    );
    assert_eq!(report["indirect"][0]["via"]["symbol"], "send");
    assert_eq!(json(dir.path(), &args), report);
    assert_eq!(
        json(dir.path(), &[&args[..], &["--no-cache"]].concat()),
        report
    );
    let md = run(dir.path(), &args);
    for text in ["turn/started", "turn/completed", "main.rs:5,7", "main.rs:6"] {
        assert_eq!(md.matches(text).count(), 1, "{md}");
    }
}

#[test]
fn paired_codecs_need_a_shared_payload_not_shared_options() {
    let dir = project(&[
        (
            "lib.rs",
            r#"struct Config;
struct Wire;
struct Other;
fn encode_item(c: Config, w: &Wire) -> Vec<u8> { vec![] }
fn decode_item(c: Config, b: &[u8]) -> Wire { Wire }
fn encode_value(c: Config, w: Wire) -> Vec<u8> { vec![] }
fn decode_value(c: Config, b: &[u8]) -> Other { let _ = Wire; Other }
"#,
        ),
        (
            "lib.go",
            r#"package data
type Record struct { X string }
func EncodeItem(w Record) []byte { return []byte(w.X) }
func DecodeItem(buf []byte) (Record, error) { return Record{X:string(buf)}, nil }
"#,
        ),
        (
            "lib.ts",
            "export interface Row { x: string }\nexport function serializeItem(w: Row): string { return w.x }\nexport function deserializeItem(s: string): Row { return {x:s} }\n",
        ),
    ]);
    for (file, encoder, decoder, ty) in [
        ("lib.rs", "encode_item", "decode_item", "Wire"),
        ("lib.go", "EncodeItem", "DecodeItem", "Record"),
        ("lib.ts", "serializeItem", "deserializeItem", "Row"),
    ] {
        for (name, other) in [(encoder, decoder), (decoder, encoder)] {
            let view = json(dir.path(), &["blast-radius", file, name]);
            let peers = view["siblings"].as_array().unwrap();
            assert_eq!(peers.len(), 1, "{view}");
            assert_eq!(peers[0]["symbol"], other);
            assert_eq!(peers[0]["reason"], format!("paired codec for {ty}"));
        }
    }
    for name in ["encode_value", "decode_value"] {
        let view = json(dir.path(), &["blast-radius", "lib.rs", name]);
        assert!(view["siblings"].as_array().unwrap().is_empty(), "{view}");
    }
}

#[test]
fn a_pattern_is_an_impact_but_not_proof_a_variant_is_ever_built() {
    let dir = project(&[(
        "main.rs",
        r#"enum Mode { Fast, Slow }
fn show(mode:Mode) {
    match mode {
        Mode::Fast => (),
        Mode::Slow => (),
    }
}
fn main(){show(Mode::Fast);}
"#,
    )]);
    let root = dir.path();
    let impact = json(root, &["blast-radius", "main.rs", "Mode::Slow"]);
    assert_eq!(impact["consumers"][0]["relation"], "pattern", "{impact}");
    assert_eq!(impact["consumers"][0]["lines"], serde_json::json!([5]));
    let dead = json(root, &["dead", "--explain", "main.rs", "Mode::Slow"]);
    assert_eq!(dead["reason"], "unreferenced");
}

#[test]
fn a_struct_pattern_is_a_consumer_of_the_named_type_not_a_homonym() {
    let dir = project(&[
        (
            "src/lib.rs",
            "pub struct Record { pub id: u32 }\nmod nested;\nfn take() { let self::Record { id } = make(); }",
        ),
        (
            "src/nested.rs",
            "struct Record { id: u32 }\nfn get() { let crate::Record { id } = make(); }\nfn local() { let self::Record { id } = build(); }",
        ),
    ]);
    let report = json(dir.path(), &["blast-radius", "src/lib.rs", "Record"]);
    let consumers = report["consumers"].as_array().unwrap();
    assert_eq!(consumers.len(), 2, "{report}");
    for (name, line) in [("take", 3), ("get", 2)] {
        assert!(
            consumers.iter().any(|s| s["owner"]["symbol"] == name
                && s["relation"] == "type"
                && s["lines"][0] == line),
            "{report}"
        );
    }
}

#[test]
fn deleting_a_skipped_file_restores_warm_and_cold_coverage_together() {
    let dir = project(&[("lib.rs", "fn read() {}")]);
    let lost = dir.path().join("lost.rs");
    let commands = [&["blast-radius", "lib.rs", "read"][..], &["similar"]];
    fs::write(&lost, [0xff]).unwrap();
    for args in commands {
        let partial = run(dir.path(), args);
        assert!(partial.contains("lost.rs"), "{partial}");
    }
    fs::remove_file(lost).unwrap();
    for args in commands {
        let warm = run(dir.path(), args);
        let cold = run(dir.path(), &[args, &["--no-cache"]].concat());
        assert_eq!(warm, cold);
        assert!(!warm.contains("lost.rs"), "{warm}");
    }
}

#[test]
fn query_snapshots_with_calls_through_imports_round_trip_through_json() {
    use kagami::cache::QuerySnapshot;
    use kagami::graph::CodeGraph;
    use kagami::graph::blast::{BlastOptions, Direction};
    use kagami::graph::impact::ImpactIndex;
    let menu = "import * as api from './api';\napi['save']();";
    let dir = project(&[("api.ts", "export function save() {}"), ("menu.ts", menu)]);
    let root = dir.path();
    let files = kagami::walker::discover_files(root, &globset::GlobSet::empty(), None).unwrap();
    let snap = CodeGraph::build_for_query(root, &files, false, false, &Default::default())
        .unwrap()
        .into_snapshot()
        .unwrap();
    let json = serde_json::to_vec(&snap).unwrap();
    let restored: QuerySnapshot = serde_json::from_slice(&json).unwrap();
    let options = BlastOptions {
        depth: 1,
        direction: Direction::Callers,
        cross_lang: true,
        include_env: false,
        include_tests: false,
        include_docs: false,
    };
    let mut index = ImpactIndex::new(&restored, &options, |path| {
        fs::read_to_string(root.join(path)).ok()
    });
    let result = index.analyze("api.ts", "save").unwrap();
    assert_eq!(result.consumers[0].lines, [2]);
    assert_eq!(result.consumers[0].relation, "string lookup");
}

#[test]
fn distinct_typed_receivers_keep_their_sites_and_untyped_calls_are_not_proofs() {
    let dir = project(&[(
        "main.rs",
        r#"struct A;
struct B;
impl A {fn work(&self) {}}
impl B {fn work(&self) {}}
fn run(a:A,b:B){
    a.work();
    a
        .work();
    b.work();
}
fn unknown(v:Unknown) {v.work();}
"#,
    )]);
    let r = json(dir.path(), &["blast-radius", "main.rs", "A::work"]);
    let sites = r["consumers"].as_array().unwrap();
    assert!(
        sites
            .iter()
            .any(|s| s["owner"]["symbol"] == "run" && s["lines"] == serde_json::json!([6, 8])),
        "{r}"
    );
    assert!(
        !sites
            .iter()
            .any(|s| s["owner"]["symbol"] == "unknown" && s["confidence"] != "heuristic"),
        "{r}"
    );
}

#[test]
fn registration_uses_the_shared_builder_not_a_name_prefix() {
    let dir = project(&[(
        "lib.rs",
        r#"fn install(b:&mut Vec<i32>) {}
fn install_plugins(b:&mut Vec<i32>) {}
fn install_other(b:&mut Vec<i32>) {}
fn setup() {
    let mut builder = vec![];
    let mut alternate = vec![];
    install(&mut builder);
    install_plugins(&mut builder);
    install_other(&mut alternate);
}
#[test] fn smoke() { install(&mut vec![]); }
"#,
    )]);
    let r = json(dir.path(), &["blast-radius", "lib.rs", "install"]);
    assert_eq!(r["siblings"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["siblings"][0]["symbol"], "install_plugins");
    assert!(
        r["siblings"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("builder")
    );
    let md = run(
        dir.path(),
        &["blast-radius", "lib.rs", "install", "--limit", "2"],
    );
    assert!(
        md.contains("`setup`") && md.contains("`smoke`") && md.contains("siblings: 1"),
        "{md}"
    );
}

#[test]
fn nested_checkout_cannot_supply_an_unrelated_caller() {
    let dir = project(&[
        ("lib.rs", "pub fn load() {}"),
        ("nested/.git", "gitdir: elsewhere"),
        ("nested/main.rs", "fn main() {load();}"),
    ]);
    let r = json(dir.path(), &["blast-radius", "lib.rs", "load"]);
    assert_eq!(r["total_impacted"], 0);
    let err = cli(dir.path())
        .args([
            "blast-radius",
            "--target",
            "lib.rs",
            "--target",
            "nested/main.rs",
        ])
        .output()
        .unwrap();
    assert!(!err.status.success());
    assert!(String::from_utf8_lossy(&err.stderr).contains("multiple Git roots"));
}

#[test]
fn external_bindings_and_same_named_locals_are_not_consumers() {
    let dir = project(&[
        (
            "src/main.rs",
            r#"use std::fs;
use std::fs::read;
mod receipts;
fn main() {
    let read = receipts::read(); if let Some(read) = receipts::read() {}
    let _ = fs::read("config");
    unknown.read(true);
}
fn load() { read("file"); }
"#,
        ),
        (
            "src/receipts.rs",
            "pub(super) fn read() -> Option<u8> { Some(1) }\n",
        ),
        ("src/fs.rs", "pub fn read() {}\n"),
    ]);
    let report = json(
        dir.path(),
        &[
            "blast-radius",
            "src/receipts.rs",
            "read",
            "--direction",
            "callers",
        ],
    );
    let sites = report["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 1, "{report}");
    assert_eq!(sites[0]["relation"], "call");
    assert_eq!(sites[0]["lines"], serde_json::json!([5]));
    let other = json(
        dir.path(),
        &[
            "blast-radius",
            "src/fs.rs",
            "read",
            "--direction",
            "callers",
        ],
    );
    assert_eq!(other["total_impacted"], 0, "{other}");
}

#[test]
fn a_link_to_the_whole_file_never_displaces_a_possible_symbol_caller() {
    let dir = project(&[
        (
            "lib.rs",
            "struct Target; impl Target {fn handle(&self) {}}\nfn run(x:T) { x.handle(); }",
        ),
        ("README.md", "See [source](lib.rs)."),
    ]);
    let md = run(
        dir.path(),
        &["blast-radius", "lib.rs", "Target::handle", "--limit", "1"],
    );
    assert!(
        md.contains("possible call `lib.rs:2`")
            && md.contains("file links: 1")
            && md.contains("Direct (resolved): 0")
            && md.contains("Showing 1 of"),
        "{md}"
    );
}

#[test]
fn rust_sites_distinguish_the_callee_from_same_named_arguments_and_fields() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Entry { role: usize }
impl Entry {
    fn new(n: usize) -> Self { Self { role: n } }
    fn field(&self, value: usize) -> usize { value }
}
const VALUES: &[usize] = &[1, 2];
fn role(n: usize) -> usize { n }
fn start(new: usize, e: &Entry) {
    Entry::new(new);
    let t = Entry { role: role(new) };
    let field = 2;
    e.field(field);
    VALUES.contains(&t.role);
    role(new); accept(role);
    accept(Entry::new);
}"#,
    )]);
    let query = |name: &str| {
        let r = json(
            dir.path(),
            &["blast-radius", "lib.rs", name, "--direction", "callers"],
        );
        r["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["relation"].as_str().unwrap().to_owned(),
                    s["lines"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        query("Entry::new"),
        vec![
            ("call".into(), serde_json::json!([9])),
            ("callback".into(), serde_json::json!([15])),
        ]
    );
    assert_eq!(
        query("role@7"),
        vec![
            ("call".into(), serde_json::json!([10, 14])),
            ("callback".into(), serde_json::json!([14])),
        ]
    );
    assert_eq!(
        query("Entry::field"),
        vec![("call".into(), serde_json::json!([12]))]
    );
    assert_eq!(
        query("VALUES"),
        vec![("reference".into(), serde_json::json!([13]))]
    );
}

#[test]
fn rust_dot_calls_cannot_target_an_associated_function_without_self() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Changes;
impl Changes { fn collect() -> Self { Self } }
struct Buffer;
impl Buffer { fn collect(self: Box<Self>) -> Self { *self } }
fn build() { Changes::collect(); }
fn repeat() { let _: Vec<_> = (1..4).collect(); Changes::collect(); }
fn instance(b: Box<Buffer>) { b.collect(); }
fn generic(changes: T) { changes.collect(); }
fn chained(x: T) { x.iter().map(convert).collect(); }
fn in_macro(x: T) { send!(x.collect()); }
fn qualified() { Buffer::collect(make()); }
"#,
    )]);
    let args = [
        "blast-radius",
        "--target",
        "lib.rs",
        "Changes::collect",
        "--target",
        "lib.rs",
        "Buffer::collect",
        "--direction",
        "callers",
    ];
    let report = json(dir.path(), &args);
    let owners = |index: usize| {
        let mut owners = report[index]["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["owner"]["symbol"].as_str().unwrap())
            .collect::<Vec<_>>();
        owners.sort_unstable();
        owners
    };
    assert_eq!(owners(0), vec!["build", "repeat"], "{report}");
    assert_eq!(report[0]["unresolved"], serde_json::json!([]));
    assert!(
        owners(1).contains(&"qualified") && owners(1).contains(&"instance"),
        "{report}"
    );
    let md = run(dir.path(), &[&args[..], &["--limit", "1"]].concat());
    assert_eq!(md.matches("Showing 1 of ").count(), 2, "{md}");
    assert_eq!(md.matches("Expand: ").count(), 1, "{md}");
    assert_eq!(md.matches("--limit 0").count(), 1, "{md}");
}

#[test]
fn method_guesses_respect_argument_counts_and_strongest_surviving_use() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Index;
impl Index { fn lines(&self, q: &str, n: usize) {} }
fn unrelated(x: T) { x.lines(); x.lines::<u8>(); }
fn not_via() { unrelated(); }
fn same(x: T) { x.lines(); x.lines("ok", 2); }
fn generic(x: T) { x.lines::<u8>(/* q */ "q", 2); }
fn mixed(x: T, index: Index) {
    x.lines();
    index.lines("ok", 3);
}
fn via() { mixed(); }
fn repeated(x: T) {
    x.lines();
    x.lines("ok", 3);
}
fn callback() { use_it(Index::lines); }
fn conditional(x: T) { x.lines(#[cfg(test)] "ok"); }
fn edited(index: &Index) { index.lines(); }
fn qualified(x: T) { log!(x.lines("ok", 5)); }
fn no_arguments(x: T) { assert!(x.lines().next()); }
fn together(x: T, index: Index) { x.lines(); index.lines("yes", 2); }
fn both(x: T, index: Index) {
    x.lines("maybe", 1);
    index.lines("yes", 2);
}
"#,
    )]);
    let view = json(dir.path(), &["blast-radius", "lib.rs", "Index::lines"]);
    let sites = view["consumers"].as_array().unwrap();
    let caller = |name: &str| {
        sites
            .iter()
            .find(|c| c["owner"]["symbol"] == name)
            .unwrap_or_else(|| panic!("missing {name}: {view}"))
    };
    for name in ["same", "generic", "repeated", "conditional", "qualified"] {
        assert_eq!(caller(name)["confidence"], "heuristic");
    }
    assert_eq!(caller("repeated")["lines"], serde_json::json!([14]));
    assert_eq!(caller("mixed")["lines"], serde_json::json!([9]));
    assert_eq!(caller("mixed")["confidence"], "resolved");
    assert_eq!(caller("edited")["confidence"], "resolved");
    assert_eq!(caller("callback")["relation"], "callback");
    assert_eq!(caller("together")["confidence"], "resolved");
    let levels: Vec<_> = sites
        .iter()
        .filter(|c| c["owner"]["symbol"] == "both")
        .map(|c| c["confidence"].as_str().unwrap())
        .collect();
    assert_eq!(levels, ["resolved", "heuristic"]);
    assert_eq!(sites.len(), 11, "{view}");
    let paths = view["indirect"].as_array().unwrap();
    assert_eq!(paths.len(), 1, "{view}");
    assert_eq!(paths[0]["owner"]["symbol"], "via");
    assert_eq!(paths[0]["confidence"], "resolved");
    let opposite = json(
        dir.path(),
        &[
            "blast-radius",
            "lib.rs",
            "unrelated",
            "--direction",
            "callees",
        ],
    );
    assert!(
        !opposite["impacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["symbol"] == "Index::lines"),
        "{opposite}"
    );
}

#[test]
fn conditional_parameters_do_not_rule_out_calls_or_upgrade_a_receiver_guess() {
    let dir = project(&[
        (
            "lib.rs",
            "mod lookup;\nfn f<T>(lookup:T) { lookup.find(); }",
        ),
        (
            "lookup.rs",
            "pub struct Lookup;\nimpl Lookup { pub fn find(&self, #[cfg(test)] q:&str) {} }",
        ),
    ]);
    let view = json(dir.path(), &["blast-radius", "lookup.rs", "Lookup::find"]);
    assert_eq!(view["consumers"][0]["owner"]["symbol"], "f", "{view}");
    assert_eq!(view["consumers"][0]["confidence"], "heuristic", "{view}");
}

#[test]
fn known_external_receivers_are_not_guesses_and_unknowns_do_not_flood_the_report() {
    let dir = project(&[(
        "lib.rs",
        r#"use std::collections::BTreeMap as Map;
struct Target;
impl Target { fn entry(&self) {} }
fn real(t: Target) {
    t.entry();
    t.entry();
    t.entry();
    t.entry();
}
fn external() {
    let mut map = Map::new();
    map.entry(1);
}
fn typed(map: &mut Map<u32,u32>) {map.entry(1);}
fn a(x: T) {x.entry();}
fn b(x: T) {x.entry();}
fn c(x: T) {x.entry();}
fn d(x: T) {x.entry();}
"#,
    )]);
    let args = [
        "blast-radius",
        "lib.rs",
        "Target::entry",
        "--direction",
        "callers",
    ];
    let full = run(dir.path(), &[&args[..], &["--limit", "0"]].concat());
    assert_eq!(full.matches("possible call `").count(), 4, "{full}");
    assert!(
        !full.contains("`external`") && !full.contains("`typed`"),
        "{full}"
    );
    let md = run(dir.path(), &args);
    assert!(
        md.contains("Direct (resolved): 1") && md.contains("possible callers: 4"),
        "{md}"
    );
    assert_eq!(md.matches("possible call `").count(), 3);
    assert!(
        md.contains("Showing 4 of 5 rows") && md.contains("--limit 0"),
        "{md}"
    );
    let repeated = project(&[("a.rs", "fn f(){}\nfn g(){f();\nf();\nf();\nf();\n}")]);
    let note = run(repeated.path(), &["blast-radius", "a.rs", "f"]);
    assert!(
        !note.contains("Showing 1 of 1") && note.contains("Additional sites or peers: 1."),
        "{note}"
    );
}

#[test]
fn typed_standard_receivers_exclude_unrelated_methods_but_keep_extensions() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Buffer;
impl Buffer { fn len(&self) -> usize { 0 } }
fn borrowed(text: &str) { text.len(); }
fn owned(text: String) { text.len(); }
fn bytes(data: Vec<u8>) { data.len(); }
fn slice(data: &[u8]) { data.len(); }
fn actual(b: Buffer) { b.len(); }
fn unknown<T>(other: T) { other.len(); }
trait Extra { fn size(&self); }
impl Extra for String { fn size(&self) {} }
fn uses_ext(text: &String) { text.size(); }"#,
    )]);
    let view = json(dir.path(), &["blast-radius", "lib.rs", "Buffer::len"]);
    let sites = view["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 2, "{view}");
    assert_eq!(sites[0]["owner"]["symbol"], "actual");
    assert_eq!(sites[1]["owner"]["symbol"], "unknown");
    assert_eq!(sites[1]["confidence"], "heuristic");
    let route = json(dir.path(), &["blast-radius", "lib.rs", "Extra"]);
    assert_eq!(route["consumers"][0]["owner"]["symbol"], "uses_ext");
    assert_eq!(route["consumers"][0]["relation"], "dispatch");
    assert_eq!(route["consumers"][0]["confidence"], "heuristic");
    let ext = json(dir.path(), &["blast-radius", "lib.rs", "String::size"]);
    assert!(
        ext["impacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["symbol"] == "uses_ext"),
        "{ext}"
    );
}

#[test]
fn file_queries_keep_all_selected_candidates_for_one_ambiguous_read() {
    let dir = project(&[
        ("src/lib.rs", "mod models; mod read; mod extra;"),
        (
            "src/models.rs",
            "pub struct First { pub data: usize }\npub struct Second { pub data: usize }",
        ),
        ("src/extra.rs", "pub struct Outside { pub data: usize }"),
        (
            "src/read.rs",
            r#"fn read<X>(x: X) {
    let a = x.data;
    let b = x.data;
}
fn checked(x: crate::models::First) { let _ = x.data; }"#,
        ),
    ]);
    let args = ["blast-radius", "src/models.rs", "--direction", "callers"];
    let report = json(dir.path(), &args);
    let reads: Vec<_> = report["consumers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|site| site["relation"] == "field read")
        .collect();
    assert_eq!(reads.len(), 3, "{report}");
    assert_eq!(reads[0]["target"], "First::data");
    assert_eq!(reads[0]["confidence"], "resolved");
    assert_eq!(reads[0]["lines"], serde_json::json!([5]));
    for (site, target) in reads[1..].iter().zip(["First::data", "Second::data"]) {
        assert_eq!(site["target"], target);
        assert_eq!(site["confidence"], "heuristic");
        assert_eq!(site["lines"], serde_json::json!([2, 3]));
    }
    let md = run(dir.path(), &args);
    assert!(
        md.contains("possible field read")
            && md.contains("Second::data")
            && !md.contains("Outside::data"),
        "{md}"
    );
    let one = json(
        dir.path(),
        &["blast-radius", "src/models.rs", "Second::data"],
    );
    assert_eq!(one["consumers"].as_array().unwrap().len(), 1, "{one}");
}

#[test]
fn ranges_do_not_keep_same_named_fields_live() {
    let dir = project(&[(
        "main.rs",
        r#"struct Window { start: u32, end: u32 }
fn read(r: std::ops::Range<u32>, w: Window) -> u32 { r.start + r.end + w.start }
fn main() { read(0..1, Window { start: 0, end: 1 }); }"#,
    )]);
    let seen = json(dir.path(), &["blast-radius", "main.rs", "Window::start"]);
    assert_eq!(seen["consumers"][0]["confidence"], "resolved");
    let not_seen = json(dir.path(), &["blast-radius", "main.rs", "Window::end"]);
    assert_eq!(not_seen["consumers"], serde_json::json!([]));
    let detail = json(dir.path(), &["dead", "--explain", "main.rs", "Window::end"]);
    assert_eq!(detail["status"], "dead");
}

#[test]
fn enumerating_a_pair_resolves_both_entries_not_the_index() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Key;
struct Value;
impl Key { fn to_string(&self) -> String { todo!() } }
impl Value { fn to_string(&self) -> String { todo!() } }
fn collect(pairs: Vec<(Key, Value)>) {
    for (i, (key, value)) in pairs.iter().enumerate() {
        i.to_string();
        key.to_string();
        value.to_string();
    }
}"#,
    )]);
    for (target, line) in [("Key::to_string", 8), ("Value::to_string", 9)] {
        let view = json(dir.path(), &["blast-radius", "lib.rs", target]);
        let sites = view["consumers"].as_array().unwrap();
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!(sites[0]["lines"], serde_json::json!([line]), "{sites:?}");
        assert_eq!(sites[0]["confidence"], "resolved");
    }
}

#[test]
fn chained_receivers_keep_the_declared_type_at_each_step() {
    let dir = project(&[
        (
            "src/lib.rs",
            r#"mod data;
use crate::data::{Info, Label};
struct Page { info: Info }
impl Page {
    fn title(&self) -> &String { &self.info.title }
    fn local(&self) -> &Label { &self.info.label }
    fn strings(&self) {
        self.info.title.as_str();
        self.title().as_str();
        self.info.titles.first().unwrap().as_str();
        let text = Label::default().0;
        text.as_str();
    }
    fn labels(&self) {
        self.info.label.as_str();
        self.local().as_str();
        self.info.labels.first().unwrap().as_str();
    }
}
fn unknown<T>(item: T) { item.as_str(); }"#,
        ),
        (
            "src/data.rs",
            r#"#[derive(Default)]
pub struct Label(pub String);
impl Label { pub fn as_str(&self) -> &str { &self.0 } }
pub struct Info {
    pub title: String,
    pub titles: Vec<String>,
    pub label: Label,
    pub labels: Vec<Label>,
}"#,
        ),
    ]);
    let view = json(
        dir.path(),
        &["blast-radius", "src/data.rs", "Label::as_str"],
    );
    let sites = view["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 2, "{sites:?}");
    assert_eq!(sites[0]["owner"]["symbol"], "Page::labels");
    assert_eq!(sites[0]["confidence"], "resolved");
    assert_eq!(sites[0]["lines"], serde_json::json!([15, 16, 17]));
    assert_eq!(sites[1]["owner"]["symbol"], "unknown");
    assert_eq!(sites[1]["confidence"], "heuristic");
}

#[test]
fn external_return_types_are_not_callers_but_unknown_results_remain_possible() {
    let dir = project(&[(
        "src/lib.rs",
        r#"use std::path::PathBuf;
pub struct Local;
impl Local { pub fn ancestors(&self) {} }
fn folder() -> Result<PathBuf> { todo!() }
fn choose() -> Local { Local }
fn known() { let root = folder()?; root.ancestors(); }
fn real() { choose().ancestors(); }
fn other() { unknown().ancestors(); }"#,
    )]);
    let view = json(
        dir.path(),
        &["blast-radius", "src/lib.rs", "Local::ancestors"],
    );
    let sites = view["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 2, "{view}");
    for (name, level) in [("real", "resolved"), ("other", "heuristic")] {
        assert!(
            sites
                .iter()
                .any(|s| s["owner"]["symbol"] == name && s["confidence"] == level),
            "{view}"
        );
    }
}

#[test]
fn associated_constants_resolve_through_self_and_alias_not_bare_names() {
    let dir = project(&[(
        "src/main.rs",
        r#"mod provider {
    pub struct Batch;
    impl Batch {
        pub const WIDTH: usize = 10;
        pub const SIZE: usize = Self::WIDTH;
        pub fn size() -> usize { Self::SIZE }
    }
    const SIZE: usize = 2;
    pub fn free() -> usize { SIZE }
}
mod other {
    pub struct Batch;
    impl Batch { pub const SIZE: usize = 15; }
}
use provider::Batch as Job;
fn main() {
    let _ = std::hint::black_box(Job::SIZE) + Job::size() + provider::free();
}
"#,
    )]);
    let reports = json(
        dir.path(),
        &[
            "blast-radius",
            "--target",
            "src/main.rs",
            "Batch::SIZE@5",
            "--target",
            "src/main.rs",
            "Batch::WIDTH",
            "--target",
            "src/main.rs",
            "Batch::SIZE@13",
            "--target",
            "src/main.rs",
            "SIZE@8",
        ],
    );
    let reads = |index: usize| {
        let mut lines = Vec::new();
        for site in reports[index]["consumers"].as_array().unwrap() {
            assert_eq!(site["relation"], "reference", "{site}");
            assert_eq!(site["confidence"], "resolved", "{site}");
            lines.extend(
                site["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_u64().unwrap()),
            );
        }
        lines.sort_unstable();
        lines
    };
    assert_eq!(reads(0), [6, 17]);
    assert_eq!(reads(1), [5]);
    assert!(reads(2).is_empty());
    assert_eq!(reads(3), [9]);
    let dead = json(dir.path(), &["dead"]);
    let constants: Vec<_> = dead["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "const")
        .map(|s| s["span"]["start_line"].as_u64().unwrap())
        .collect();
    assert_eq!(constants, [13], "{dead}");
}

#[test]
fn cfg_reexports_and_inline_trait_impls_keep_their_owners() {
    let dir = project(&[
        (
            "src/main.rs",
            r#"mod backend;
mod worker;
fn main() {
    worker::run(); backend::local();
    let _guard = platform::Guard::create();
}
#[cfg(unix)]
mod platform {
    pub struct Guard;
    impl Guard { pub fn create() -> Self { Self } }
    impl Drop for Guard { fn drop(&mut self) {} }
}
#[cfg(not(unix))]
mod platform {
    pub struct Guard;
    impl Guard { pub fn create() -> Self { Self } }
}
mod other {
    pub struct Guard;
    impl Drop for Guard { fn drop(&mut self) {} }
}
"#,
        ),
        (
            "src/backend.rs",
            r#"#[cfg(unix)]
mod active;
#[cfg(unix)]
pub(crate) use active::Driver;
#[cfg(not(unix))]
pub(crate) struct Driver;
#[cfg(not(unix))]
impl Driver { pub(crate) fn boot() {} }
pub(crate) fn local() { Driver::boot(); }
"#,
        ),
        (
            "src/backend/active.rs",
            "pub(crate) struct Driver;\nimpl Driver { pub(crate) fn boot() {} }\nfn exclusive() { Driver::boot(); }",
        ),
        (
            "src/worker.rs",
            "use crate::backend::Driver;\npub(crate) fn run() { Driver::boot(); }",
        ),
    ]);
    for (path, expected) in [
        ("src/backend/active.rs", &["exclusive", "local", "run"][..]),
        ("src/backend.rs", &["local", "run"][..]),
    ] {
        let impact = json(dir.path(), &["blast-radius", path, "Driver::boot"]);
        let mut callers = impact["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|site| site["owner"]["symbol"].as_str().unwrap())
            .collect::<Vec<_>>();
        callers.sort_unstable();
        assert_eq!(callers, expected, "{impact}");
    }
    for (line, owner) in [(11, 9), (20, 19)] {
        let impact = json(
            dir.path(),
            &[
                "blast-radius",
                "src/main.rs",
                &format!("Guard::drop@{line}"),
            ],
        );
        let sites = impact["consumers"].as_array().unwrap();
        assert_eq!(sites.len(), 1, "{impact}");
        assert_eq!(sites[0]["relation"], "implementation");
        assert_eq!(sites[0]["owner"]["line"], owner);
    }
    let dead = json(dir.path(), &["dead"]);
    let methods: Vec<_> = dead["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "method")
        .map(|s| s["span"]["start_line"].as_u64().unwrap())
        .collect();
    assert_eq!(methods, [20], "{dead}");
}

#[test]
fn associated_calls_prefer_the_visible_type_over_the_same_qualified_spelling() {
    let dir = project(&[(
        "src/lib.rs",
        r#"mod store {
    pub struct Client;
    impl Client { pub fn new() -> Self { Self } }
    fn each() { let _ = Client::new(); }
}
mod ui {
    pub struct Client;
    impl Client { pub fn new() -> Self { Self } }
    fn either() { let _ = Client::new(); }
}
fn root() { store::Client::new(); }
"#,
    )]);
    let reports = json(
        dir.path(),
        &[
            "blast-radius",
            "--target",
            "src/lib.rs",
            "Client::new@3",
            "--target",
            "src/lib.rs",
            "Client::new@8",
        ],
    );
    let names = |i: usize| {
        reports[i]["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["owner"]["symbol"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(0), ["each", "root"], "{reports}");
    assert_eq!(names(1), ["either"], "{reports}");
}

#[test]
fn inline_types_do_not_replace_the_prelude_in_other_modules() {
    let dir = project(&[(
        "src/lib.rs",
        r#"mod custom {
    pub struct String;
    impl String {
        pub fn len(&self) -> usize { 1 }
        pub fn new() -> Self { Self }
    }
    fn local(item: String) { item.len(); String::new(); }
}
mod nearby {
    use super::custom::String;
    fn matched(item: String) { item.len(); String::new(); }
}
mod other { fn normal(s: String) { s.len(); String::new(); } }
fn text(s: String) { s.len(); String::new(); }
fn reference(a: custom::String) { a.len(); custom::String::new(); }
"#,
    )]);
    let reports = json(
        dir.path(),
        &[
            "blast-radius",
            "--direction",
            "callers",
            "--target",
            "src/lib.rs",
            "String::len",
            "--target",
            "src/lib.rs",
            "String::new",
        ],
    );
    for report in reports.as_array().unwrap() {
        let calls = report["consumers"].as_array().unwrap();
        let mut names: Vec<_> = calls
            .iter()
            .map(|c| c["owner"]["symbol"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["local", "matched", "reference"], "{report}");
        assert!(
            calls.iter().all(|c| c["confidence"] == "resolved"),
            "{report}"
        );
    }
}

#[test]
fn a_local_type_can_shadow_a_standard_type_but_cannot_replace_its_import() {
    let dir = project(&[
        ("src/lib.rs", "mod local; mod elsewhere;"),
        (
            "src/local.rs",
            r#"pub struct PathBuf;
impl PathBuf { pub fn ancestors(&self) {} }
fn make() -> PathBuf { PathBuf }
fn local() { make().ancestors(); }"#,
        ),
        (
            "src/elsewhere.rs",
            r#"use std::path::PathBuf;
fn imported(p: &PathBuf) { p.ancestors(); }
fn qualified(p: &std::path::PathBuf) { p.ancestors(); }"#,
        ),
    ]);
    let view = json(
        dir.path(),
        &["blast-radius", "src/local.rs", "PathBuf::ancestors"],
    );
    let sites = view["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 1, "{view}");
    assert_eq!(sites[0]["owner"]["symbol"], "local");
    assert_eq!(sites[0]["confidence"], "resolved");
}

#[test]
fn an_external_import_or_qualified_path_never_resolves_to_an_unrelated_client() {
    let dir = project(&[
        (
            "src/lib.rs",
            "pub mod local { pub struct Client;\nimpl Client { pub fn new() -> Self { Self }\npub fn get(&self) {} } }\nmod io;",
        ),
        (
            "src/io.rs",
            r#"use redis::Client;
use redis::Client as Remote;
use redis as redis_api;
fn named(c: &Client) { c.get(); }
fn renamed(c: &Remote) { c.get(); }
fn qualified(c: &redis::Client) { c.get(); }
fn path_alias(c: &redis_api::Client) { c.get(); }
fn local(c: &crate::local::Client) { c.get(); }
fn maker() { Client::new().get(); }
fn inner() { redis::Client::new().get(); }
mod child {
    use super::*;
    fn inherited(c: &Client) { c.get(); }
    fn factory() { Remote::new().get(); }
}
fn make_local() { crate::local::Client::new().get(); }
"#,
        ),
    ]);
    let reports = json(
        dir.path(),
        &[
            "blast-radius",
            "--direction",
            "callers",
            "--target",
            "src/lib.rs",
            "Client::get",
            "--target",
            "src/lib.rs",
            "Client::new",
            "--target",
            "src/lib.rs",
            "Client",
        ],
    );
    for (i, expected) in [
        (0, &["local", "make_local"][..]),
        (1, &["make_local"][..]),
        (2, &["local", "make_local"][..]),
    ] {
        let sites = reports[i]["consumers"].as_array().unwrap();
        let mut names: Vec<_> = sites
            .iter()
            .filter(|s| s["owner"]["file"] == "src/io.rs")
            .map(|s| s["owner"]["symbol"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, expected, "{}", reports[i]);
    }
}

#[test]
fn exported_method_on_crate_local_type_is_not_a_cross_crate_guess() {
    let dir = project(&[
        (
            "lib/Cargo.toml",
            "[package]\nname='library'\nversion='0.1.0'",
        ),
        (
            "lib/src/lib.rs",
            "pub mod feature;\nfn consume(x: T){ x.enter(); }",
        ),
        (
            "lib/src/feature.rs",
            "pub(super) struct Local;\nimpl Local { pub fn enter(&self){} }",
        ),
        (
            "bin/Cargo.toml",
            "[package]\nname='consumer'\nversion='0.1.0'",
        ),
        ("bin/src/main.rs", "fn foreign(x: T){ x.enter(); }"),
    ]);
    let view = json(
        dir.path(),
        &["blast-radius", "lib/src/feature.rs", "Local::enter"],
    );
    let sites = view["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 1, "{view}");
    assert_eq!(sites[0]["owner"]["symbol"], "consume", "{view}");
    assert_eq!(sites[0]["confidence"], "heuristic");
}

#[test]
fn private_method_guesses_respect_external_mod_boundaries() {
    let dir = project(&[
        ("lib.rs", "mod feature;\nmod sibling;"),
        (
            "feature.rs",
            "struct Local; impl Local { fn entry(&self){} }\n#[cfg(test)] mod tests;",
        ),
        ("feature/tests.rs", "fn inside(x: T) { x.entry(); }"),
        ("sibling.rs", "fn unrelated(x: T) { x.entry(); }"),
    ]);
    let view = json(dir.path(), &["blast-radius", "feature.rs", "Local::entry"]);
    let sites = view["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 1, "{view}");
    assert_eq!(sites[0]["owner"]["symbol"], "inside");
    assert_eq!(view["unresolved"], serde_json::json!([]));
    assert_eq!(sites[0]["confidence"], "heuristic");
}

#[test]
fn inline_modules_only_inherit_parent_type_imports_via_super() {
    let dir = project(&[(
        "src/lib.rs",
        r#"mod custom {
    pub struct String;
    impl String { pub fn len(&self) -> usize { 1 } }
}
use custom::String;
fn valid(x: String){ x.len(); }
mod child { fn builtin(y: String){ y.len(); } }
mod imp { use std::string::String; fn named(y: String){ y.len(); } }
mod glob { use super::*; fn inherited(z: String){ z.len(); } }
mod another { use super::String; fn imported(z: String){ z.len(); } }
"#,
    )]);
    let report = json(dir.path(), &["blast-radius", "src/lib.rs", "String::len"]);
    let names: Vec<_> = report["consumers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["owner"]["symbol"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["valid", "inherited", "imported"], "{report}");
}

#[test]
fn glob_imports_of_external_bindings_are_not_local_consumers() {
    let dir = project(&[
        (
            "src/lib.rs",
            r#"use external_dep::{Config, show};
mod env;
#[path = "cases.rs"]
#[cfg(test)]
mod tests;
#[cfg(test)]
mod local {
    use super::*;
    #[test]
    fn inline() { show(Config::DEFAULT); }
}
"#,
        ),
        (
            "src/env.rs",
            "pub type Config = u32;\npub fn show(_: Config) {}",
        ),
        (
            "src/cases.rs",
            r#"use super::*;
#[test]
fn inherited() { show(Config::DEFAULT); }
#[test]
fn explicit() { crate::env::show(crate::env::Config::MAX); }
#[path = "more.rs"]
mod more;
"#,
        ),
        (
            "src/more.rs",
            "use crate::*;\n#[test]\nfn by_crate() { show(Config::DEFAULT); }",
        ),
    ]);
    for name in ["Config", "show"] {
        let view = json(
            dir.path(),
            &[
                "blast-radius",
                "src/env.rs",
                name,
                "--depth",
                "1",
                "--direction",
                "callers",
            ],
        );
        let callers: Vec<_> = view["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["owner"]["file"] != "src/env.rs")
            .map(|s| s["owner"]["symbol"].as_str().unwrap())
            .collect();
        assert_eq!(callers, ["explicit"], "{view}");
    }
}

#[test]
fn rust_parent_imports_are_visible_to_descendants_but_not_siblings() {
    let dir = project(&[
        ("src/lib.rs", "mod parent; mod other;"),
        (
            "src/parent/mod.rs",
            r#"mod events;
use events::{Record as Pending, check};
mod child;
mod wild;
mod nested { use super::{Pending, check}; fn inline(p: Pending) { check(p); } }
"#,
        ),
        (
            "src/parent/events.rs",
            "pub struct Record;\npub fn check(p: Record) {}",
        ),
        (
            "src/parent/child.rs",
            "use super::{Pending, check}; fn child(p: Pending) { check(p); }",
        ),
        (
            "src/parent/wild.rs",
            "use super::*; fn wild(p: Pending) { check(p); }",
        ),
        (
            "src/other.rs",
            "use crate::parent::{Pending, check}; fn outside(p: Pending) { check(p); }",
        ),
    ]);
    for name in ["Record", "check"] {
        let view = json(
            dir.path(),
            &[
                "blast-radius",
                "src/parent/events.rs",
                name,
                "--direction",
                "callers",
                "--depth",
                "1",
            ],
        );
        let callers = view["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["owner"]["symbol"].as_str().unwrap())
            .collect::<Vec<_>>();
        for needed in ["child", "wild", "inline"] {
            assert!(callers.contains(&needed), "{needed}: {view}");
        }
        assert!(!callers.contains(&"outside"), "{view}");
    }
}

#[test]
fn rooted_registration_is_not_shadowed_by_an_import_from_the_parent() {
    let dir = project(&[
        ("src/lib.rs", "mod plugins;\npub fn install() {}\n"),
        (
            "src/plugins.rs",
            "pub fn install() {}\n#[cfg(test)] #[path=\"plugin_tests.rs\"] mod tests;\n",
        ),
        (
            "src/plugin_tests.rs",
            "use super::*;\nfn root() { crate::install(); }\nfn local() { install(); }\nfn parent() { super::install(); }",
        ),
        (
            "src/main.rs",
            "fn install() {}\nfn main() { crate::install(); }",
        ),
        ("other/src/lib.rs", "pub fn install() {}\n"),
    ]);
    let reports = json(
        dir.path(),
        &[
            "blast-radius",
            "--target",
            "src/lib.rs",
            "install",
            "--target",
            "src/plugins.rs",
            "install",
            "--target",
            "other/src/lib.rs",
            "install",
            "--direction",
            "callers",
        ],
    );
    let callers = |idx: usize| {
        reports[idx]["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|site| site["owner"]["symbol"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(callers(0), ["root"].into(), "{reports}");
    assert_eq!(callers(1), ["parent", "local"].into(), "{reports}");
    assert!(callers(2).is_empty(), "{reports}");
}

#[test]
fn module_qualified_macro_types_follow_the_import_and_reexport() {
    let dir = project(&[
        ("src/lib.rs", "mod wire; mod routes;"),
        ("src/wire/mod.rs", "pub mod v2;"),
        ("src/wire/v2/mod.rs", "mod api;\npub use api::*;"),
        (
            "src/wire/v2/api.rs",
            "pub struct Request;\npub struct Response;",
        ),
        ("src/other.rs", "pub struct Request;"),
        (
            "src/routes.rs",
            r#"use crate::wire::v2;
use external::v2 as external;
declare! {
    Send => {
        params: v2::Request,
        returns: v2::Response,
    }
    Forward => { params: external::Request, }
}
events! {
    Changed(v2::Response)
}"#,
        ),
    ]);
    let report = json(
        dir.path(),
        &[
            "blast-radius",
            "src/wire/v2/api.rs",
            "--direction",
            "callers",
        ],
    );
    assert_eq!(report["total_impacted"], 2, "{report}");
    let sites = report["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 3, "{report}");
    for (symbol, line) in [("Request", 5), ("Response", 6), ("Response", 11)] {
        assert!(
            sites.iter().any(|site| {
                site["target"] == symbol
                    && site["relation"] == "type"
                    && site["lines"] == serde_json::json!([line])
            }),
            "{sites:?}"
        );
    }
}

#[test]
fn new_accepts_go_expressions_without_swallowing_nested_or_later_calls() {
    let dir = project(&[
        ("lib.go", "package view\nfunc size() int { return 1 }"),
        (
            "panel.go",
            r#"package view
type Panel struct {}
func draw() {
    _ = new(Panel)
    _ = new(max(0, size()-1))
    _ = new ("panel")
    _ = new(Panel{})
}
func update() { _ = size() }
"#,
        ),
    ]);
    let report = json(dir.path(), &["blast-radius", "lib.go", "size"]);
    let consumers = report["consumers"].as_array().unwrap();
    assert_eq!(consumers.len(), 2, "{report}");
    for (name, line) in [("draw", 5), ("update", 9)] {
        assert!(
            consumers.iter().any(|s| s["owner"]["symbol"] == name
                && s["lines"] == serde_json::json!([line])
                && s["relation"] == "call"),
            "{report}"
        );
    }
    let ty = json(dir.path(), &["blast-radius", "panel.go", "Panel"]);
    assert!(
        ty["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|site| site["owner"]["symbol"] == "draw"
                && site["lines"] == serde_json::json!([4, 7])),
        "{ty}"
    );
}

#[test]
fn type_imports_resolve_the_explicit_default_export() {
    let dir = project(&[
        (
            "api.ts",
            "export default class Packet {}\nexport type Flag = boolean;",
        ),
        (
            "receiver.ts",
            r#"export interface Owner {
    packet: import("./api").default;
    packets: import("./api").default[];
    flag: import("./api").Flag;
}
export type Other = typeof import('./api').default;"#,
        ),
    ]);
    let report = json(
        dir.path(),
        &[
            "blast-radius",
            "api.ts",
            "<default>",
            "--direction",
            "callers",
        ],
    );
    let callers = report["consumers"].as_array().unwrap();
    assert_eq!(callers.len(), 2, "{report}");
    assert_eq!(callers[0]["lines"], serde_json::json!([2, 3]), "{report}");
    assert_eq!(callers[1]["lines"], serde_json::json!([6]), "{report}");
    assert!(callers.iter().all(|c| c["relation"] == "type"), "{report}");
}

#[test]
fn type_import_array_points_to_the_named_export_not_the_default() {
    let dir = project(&[
        (
            "flags.ts",
            "export default function unused() {}\nexport type Flag = number;",
        ),
        ("other.ts", "export type Flag = string;"),
        (
            "status.ts",
            r#"export type Status = {
    flags?: import("./flags").Flag[];
    latest: import("./flags").Flag;
    label?: import("./flags").Flag["label"];
    copy?: import("./other").Flag[];
};
"#,
        ),
    ]);
    let report = json(
        dir.path(),
        &["blast-radius", "flags.ts", "--direction", "callers"],
    );
    let callers = report["consumers"].as_array().unwrap();
    assert_eq!(callers.len(), 1, "{report}");
    assert_eq!(callers[0]["target"], "Flag", "{report}");
    assert_eq!(callers[0]["relation"], "type");
    assert_eq!(callers[0]["lines"], serde_json::json!([2, 3, 4]));
}

#[test]
fn cfg_inside_struct_pattern_keeps_fields_visible() {
    let dir = project(&[(
        "lib.rs",
        r#"struct Options { name: String, code: u32, enabled: bool, value: u32 }
fn read(opts: Options) {
    let Options {
        name, code, enabled,
        #[cfg(unix)]
        value,
    } = opts;
}
"#,
    )]);
    let r = json(dir.path(), &["blast-radius", "lib.rs", "Options::value"]);
    assert_eq!(r["consumers"][0]["relation"], "field read", "{r}");
    assert_eq!(r["consumers"][0]["lines"], serde_json::json!([6]));
}

#[test]
fn stale_syntax_cannot_hide_an_indexed_caller() {
    use kagami::graph::CodeGraph;
    use kagami::graph::blast::{BlastOptions, Direction};
    use kagami::graph::impact::ImpactIndex;
    let text = r#"struct Job;
impl Job { fn submit(&self) {} }
fn run<T>(task: T) {
    task.submit();
}
fn main() { run(Job); }"#;
    let dir = project(&[("main.rs", text), ("other.rs", "fn other() {}")]);
    let root = dir.path();
    let files = kagami::walker::discover_files(root, &globset::GlobSet::empty(), None).unwrap();
    let snap = CodeGraph::build_for_query(root, &files, false, false, &Default::default())
        .unwrap()
        .into_snapshot()
        .unwrap();
    let opts = BlastOptions {
        direction: Direction::Callers,
        depth: 2,
        cross_lang: true,
        include_env: false,
        include_tests: true,
        include_docs: true,
    };
    for source in [
        Some(text.replace("task.submit()", "task.submit(1)")),
        Some(text.replace("(&self)", "(&self, n: u32)")),
        None,
        Some(text.to_owned()),
    ] {
        let good = source.as_deref() == Some(text);
        let mut index = ImpactIndex::new(&snap, &opts, |_| source.clone());
        for _ in 0..2 {
            let report = index.analyze("main.rs", "Job::submit").unwrap();
            assert_eq!(report.consumers.len(), 1, "{report:?}");
            assert_eq!(report.consumers[0].lines, [4]);
            assert_eq!(report.indirect[0].owner.symbol, "main");
            if good {
                assert!(report.gaps.skipped.is_empty());
                assert_eq!(report.consumers[0].relation, "call");
            } else {
                assert_eq!(report.gaps.skipped, ["main.rs"]);
                assert_eq!(report.consumers[0].relation, "reference");
            }
        }
        let other = index.analyze("other.rs", "other").unwrap();
        assert!(other.gaps.skipped.is_empty(), "{other:?}");
    }
}

#[test]
fn svelte_gaps_keep_component_lines_and_usable_callers() {
    let dir = project(&[
        ("lib.ts", "export function status() { return 0; }"),
        (
            "bad.svelte",
            r#"<script module>
export const version = 1;
</script>
<script lang="ts">
import { status } from './lib';
const missing = ;
const value = status();
</script>
{value}"#,
        ),
        (
            "truncated.svelte",
            "<p>hello</p>\n<script>\nconst msg = 'hi';",
        ),
        ("ok.svelte", "<script>let n = 2;</script><p>{n}</p>"),
    ]);
    let args = ["blast-radius", "lib.ts", "status"];
    for opts in [
        &["--no-cache"][..],
        &[],
        &[],
        &["--path", "lib.ts", "*.svelte"],
    ] {
        let report = json(dir.path(), &[&args[..], opts].concat());
        assert_eq!(
            report["recovered"],
            serde_json::json!({
                "bad.svelte": 6, "truncated.svelte": 2
            }),
            "{report}"
        );
        assert_eq!(report["consumers"][0]["lines"], serde_json::json!([7]));
    }
    let md = run(dir.path(), &["similar", "--limit", "0"]);
    assert!(
        md.contains("bad.svelte:6") && md.contains("truncated.svelte:2"),
        "{md}"
    );
}

#[test]
fn incomplete_callers_remain_visible_across_cold_and_warm_queries() {
    let dir = project(&[
        ("lib.ts", "export function status() { return 0; }"),
        (
            "main.ts",
            "import {status} from './lib';\nexport function load( {return status( ; }\n",
        ),
    ]);
    let root = dir.path();
    let args = ["blast-radius", "lib.ts", "status"];
    for opts in [
        &["--no-cache"][..],
        &[],
        &[],
        &["--path", "lib.ts", "main.ts"],
    ] {
        let report = json(root, &[&args[..], opts].concat());
        assert_eq!(report["recovered"]["main.ts"], 2, "{report}");
    }
    let text = run(root, &args);
    assert!(
        text.contains("Partial") && text.contains("main.ts:2"),
        "{text}"
    );
    let raw = cli(root)
        .args(["similar", "--format", "json"])
        .output()
        .unwrap();
    assert!(raw.status.success());
    assert!(
        serde_json::from_slice::<Value>(&raw.stdout)
            .unwrap()
            .is_array()
    );
    assert!(String::from_utf8_lossy(&raw.stderr).contains("main.ts:2"));
    assert!(run(root, &["similar"]).contains("main.ts:2"));
    assert!(!run(root, &["similar", "--lang", "go"]).contains("main.ts:2"));
    fs::write(
        root.join("main.ts"),
        "import {status} from './lib';\nexport function load(){return status();}\n",
    )
    .unwrap();
    let complete = json(root, &args);
    assert_eq!(complete["consumers"][0]["owner"]["symbol"], "load");
    assert_eq!(complete["recovered"], serde_json::json!({}));
    assert!(!run(root, &["similar"]).contains("Partial"));
    fs::write(root.join("main.ts"), [0xff, 0x00]).unwrap();
    let md = run(root, &["similar"]);
    assert!(md.contains("Partial") && md.contains("main.ts"), "{md}");
}

#[test]
fn known_external_field_types_are_not_implicit_local_receiver_candidates() {
    let dir = project(&[(
        "lib.rs",
        r#"use std::sync::atomic::{AtomicBool,Ordering};
use std::sync::Arc;
struct Cache;
impl Cache { fn load(&self) {} }
struct State { ready: Arc<AtomicBool>, flag: Option<AtomicBool>, cache: Cache }
impl State {
    fn ready(&self) -> bool { self.ready.load(Ordering::Relaxed) }
    fn test(&self) -> bool { self.flag.is_some_and(|v| v.load(Ordering::Relaxed)) }
    fn refresh(&self) { self.cache.load(); }
}
fn unknown<T>(item: T) { item.load(); }
"#,
    )]);
    let r = json(dir.path(), &["blast-radius", "lib.rs", "Cache::load"]);
    let sites = r["consumers"].as_array().unwrap();
    assert_eq!(sites.len(), 2, "{r}");
    for (owner, confidence) in [("State::refresh", "resolved"), ("unknown", "heuristic")] {
        assert!(
            sites
                .iter()
                .any(|s| s["owner"]["symbol"] == owner && s["confidence"] == confidence),
            "{r}"
        );
    }
}

#[test]
fn same_line_registrations_belong_to_the_selected_path() {
    let dir = project(&[
        ("a.ts", r#"export function post() {}"#),
        (
            "a/a.go",
            r#"package a
func Post() {}"#,
        ),
        (
            "b.ts",
            r#"export function post() {}
export function other() {}"#,
        ),
        (
            "b/b.go",
            r#"package b
func Post() {}
func Other() {}"#,
        ),
        (
            "go.mod",
            r#"module test.example/app

go 1.22
"#,
        ),
        (
            "lib.rs",
            r#"struct A; struct B; struct C;
impl A { fn post() {} }
impl B { fn post() {} }
impl C { fn other() {} }
fn register(_: fn()) {}
fn launch(){ A::post(); register(B::post); register(C::other); }"#,
        ),
        (
            "main.go",
            r#"package main
import (
    "test.example/app/a"
    "test.example/app/b"
)
func register(f func()) {}
func launch(){ a.Post(); register(b.Post); register(b.Other) }"#,
        ),
        (
            "main.ts",
            r#"import * as a from './a';
import * as b from './b';
function launch(){ a.post(); register(b.post); register(b.other); }
function alternate(){ a["post"](); register(b.post); register(b.other); }"#,
        ),
    ]);
    let args = [
        "blast-radius",
        "--direction",
        "callers",
        "--target",
        "lib.rs",
        "A::post",
        "--target",
        "lib.rs",
        "B::post",
        "--target",
        "a.ts",
        "post",
        "--target",
        "b.ts",
        "post",
        "--target",
        "a/a.go",
        "Post",
        "--target",
        "b/b.go",
        "Post",
    ];
    let reports = json(dir.path(), &args);
    assert_eq!(reports.as_array().unwrap().len(), 6);
    for (index, sibling) in [(0, "C::other"), (2, "other"), (4, "Other")] {
        let (call, registered) = (&reports[index], &reports[index + 1]);
        let count = if index == 2 { 2 } else { 1 };
        let uses = call["consumers"].as_array().unwrap();
        assert_eq!(uses.len(), count, "{call}");
        assert!(
            uses.iter().all(|site| site["relation"]
                == if site["owner"]["symbol"] == "alternate" {
                    "string lookup"
                } else {
                    "call"
                }),
            "{call}"
        );
        assert_eq!(call["siblings"], serde_json::json!([]), "{call}");
        let uses = registered["consumers"].as_array().unwrap();
        assert_eq!(uses.len(), count, "{registered}");
        assert!(
            uses.iter().all(|site| site["relation"] == "registration"),
            "{registered}"
        );
        let peers = registered["siblings"].as_array().unwrap();
        assert_eq!(peers.len(), 1, "{registered}");
        assert_eq!(peers[0]["symbol"], sibling);
    }
}

#[test]
fn classify_imported_callables_by_their_local_spelling() {
    let dir = project(&[
        (
            "lib.rs",
            r#"mod handlers;
use handlers::post as send;
fn run() {
    send();
    register(send);
}
fn register(_: fn()) {}"#,
        ),
        ("handlers.rs", "pub fn post() {}"),
        ("api.ts", "export function post() {}"),
        ("other.ts", "export function post() {}"),
        (
            "client.ts",
            r#"import {post as send} from "./api";
import {post as retry} from "./other";
export function run() {
    send();
    const post = () => true; post(); retry(); register(send);
    [1].map(send);
}"#,
        ),
    ]);
    let root = dir.path();
    let args = [
        "blast-radius",
        "--direction",
        "callers",
        "--target",
        "handlers.rs",
        "post",
        "--target",
        "api.ts",
        "post",
        "--target",
        "other.ts",
        "post",
    ];
    let results = json(root, &args);
    for (i, expected) in [
        vec![("call", 4), ("registration", 5)],
        vec![("call", 4), ("registration", 5), ("callback", 6)],
        vec![("call", 5)],
    ]
    .iter()
    .enumerate()
    {
        let sites = results[i]["consumers"].as_array().unwrap();
        assert_eq!(sites.len(), expected.len(), "{results}");
        for &(role, line) in expected {
            assert!(
                sites
                    .iter()
                    .any(|s| s["relation"] == role && s["lines"] == serde_json::json!([line])),
                "{results}"
            );
        }
    }
    assert_eq!(results, json(root, &args));
}

#[test]
fn default_is_an_export_not_an_implicit_named_or_star_export() {
    let dir = project(&[
        (
            "api.ts",
            "// public entry point\nexport default function send() {}",
        ),
        (
            "barrel.ts",
            "export * from './api';\nexport {default as run} from './api';",
        ),
        (
            "client.ts",
            r#"import send from "./api";
import {run} from "./barrel";
import bad from "./barrel";
import {send as other} from "./api.ts";
import {send as alsoBad} from "./api";
function show(){ send(); }
function showForward(){ run(); }
function invalid(){ bad(); other(); alsoBad(); }
import * as api from "./api";
function showDot(){ api.default(); }
function showKey(){ api['default'](); }
"#,
        ),
    ]);
    let results = json(
        dir.path(),
        &[
            "blast-radius",
            "--direction",
            "callers",
            "--target",
            "api.ts",
            "send",
            "--target",
            "api.ts",
            "<default>",
            "--target",
            "barrel.ts",
            "run",
        ],
    );
    for item in results.as_array().unwrap() {
        assert_eq!(item["target"]["span"]["start_line"], 2, "{item}");
        assert!(
            item["impacts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["symbol"] != "invalid" && row["span"]["start_line"] != 0),
            "{item}"
        );
    }
    let uses = results[1]["consumers"].as_array().unwrap();
    for (owner, role) in [("showDot", "call"), ("showKey", "string lookup")] {
        assert!(
            uses.iter()
                .any(|s| s["owner"]["symbol"] == owner && s["relation"] == role),
            "{results}"
        );
    }
    assert!(
        uses.iter()
            .any(|s| s["owner"]["symbol"] == "show" && s["relation"] == "call"),
        "{results}"
    );
    assert!(
        uses.iter()
            .any(|s| s["owner"]["symbol"] == "run" && s["relation"] == "re-export"),
        "{results}"
    );
}

#[test]
fn module_spelling_is_not_receiver_evidence_and_loading_is_not_calling() {
    let dir = project(&[
        (
            "api.ts",
            "export function render() {}\nexport default function start() {}",
        ),
        (
            "menu.ts",
            r#"import * as api from "./api";
function shadow(api: any) { api.render(); }
function useIt() { api.render(); }
async function callIt() { (await import("./api")).render(); }
async function loadOnly() { await import("./api"); }
async function useDefault() { (await import("./api")).default(); }
"#,
        ),
        (
            "alias.ts",
            r#"import * as tools from "./api";
function unrelated(api: any) { api.render(); }
"#,
        ),
    ]);
    let result = json(
        dir.path(),
        &[
            "blast-radius",
            "--direction",
            "callers",
            "--target",
            "api.ts",
            "render",
            "--target",
            "api.ts",
            "<default>",
        ],
    );
    for (report, names) in result
        .as_array()
        .unwrap()
        .iter()
        .zip([&["useIt", "callIt"][..], &["useDefault"][..]])
    {
        let hits = report["consumers"].as_array().unwrap();
        assert_eq!(hits.len(), names.len(), "{report}");
        for name in names {
            assert!(
                hits.iter()
                    .any(|s| s["owner"]["symbol"] == *name && s["relation"] == "call"),
                "{report}"
            );
        }
    }
}

#[test]
fn just_recipe_callers_are_not_shell_executables_or_arguments() {
    let dir = project(&[(
        "justfile",
        r#"alias b := build # shorthand

build:
    echo done

wrap arg:
    echo {{arg}}

chain build: (wrap build)
    bun {{quote(build)}}

real url="https://example.org/": build # wrap
    just build

probe:
    build --help

nested build:
    bun {{if build == '}}' {quote(build)} else {quote("a b")}}}

via-alias:
    just b
"#,
    )]);
    let root = dir.path();
    let callers = |name| {
        let report = json(
            root,
            &[
                "blast-radius",
                "justfile",
                name,
                "--direction",
                "callers",
                "--depth",
                "1",
            ],
        );
        let mut sites = report["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["owner"]["symbol"].as_str().unwrap().to_owned(),
                    r["lines"][0].as_u64().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        sites.sort();
        sites
    };
    assert_eq!(
        callers("build"),
        [("b".into(), 1), ("real".into(), 12), ("real".into(), 13)]
    );
    assert_eq!(callers("wrap"), [("chain".into(), 9)]);
    assert_eq!(callers("b"), [("via-alias".into(), 22)]);
    let lookup = json(
        root,
        &[
            "similar", "--reuse", "--path", "justfile", "--uses", "build",
        ],
    );
    let mut matches: Vec<_> = lookup["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["candidate"]["symbol"].as_str().unwrap())
        .collect();
    matches.sort();
    assert_eq!(matches, ["probe", "real"]);
}

use super::*;

fn git(root: &Path, args: &[&str]) -> String {
    let out = isolated("git")
        .current_dir(root)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "fixture"]);
}

fn baseline(files: &[(&str, &str)]) -> TempDir {
    let dir = project(files);
    git(dir.path(), &["init", "-q"]);
    commit(dir.path());
    dir
}

fn sites(report: &Value) -> impl Iterator<Item = &Value> {
    report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["sites"].as_array().unwrap())
}

#[test]
fn detects_the_removed_name_in_an_unrelated_literal_even_when_the_lookup_is_fixed() {
    let dir = baseline(&[
        (
            "src/commands.ts",
            "export function exportCsv() { return renderReport('csv'); }\n",
        ),
        (
            "src/menu.ts",
            r#"import * as commands from "./commands";
commands["exportCsv"]();
function shadow(commands: any) { commands["exportCsv"](); }
"#,
        ),
        (
            "src/tips.ts",
            r#"const tip = "Try exportCsv to save this view.";
const other = "Try exportCsvPreview.";
// const example = "exportCsv";
"#,
        ),
        ("src/other.ts", "export function exportCsv() {return 1;}"),
        (
            "src/view.ts",
            "import * as obj from './other'; obj['exportCsv']();",
        ),
        ("tests/gone.ts", "expect(list).not.toContain('exportCsv');"),
        ("CHANGELOG.md", "Added `exportCsv`."),
        (
            "src/compat.ts",
            "function readLegacy(key:string){return key==='exportCsv';}",
        ),
    ]);
    let root = dir.path();
    fs::write(root.join("src/commands.ts"), "export {};\n").unwrap();
    let args = ["--path", "src/commands.ts", "leftovers"];
    let report = json(root, &args);
    assert_eq!(report["coverage"], "complete", "{report}");
    assert_eq!(report["groups"].as_array().unwrap().len(), 1, "{report}");
    let g = &report["groups"][0];
    assert_eq!(g["cause"]["symbol"], "exportCsv", "{report}");
    let rows = g["sites"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{report}");
    assert!(
        rows.iter().all(|s| s["kind"] == "string_reference"),
        "{report}"
    );
    assert_eq!(rows[0]["file"], "src/menu.ts");
    assert_eq!(rows[0]["line"], 2);
    assert_eq!(rows[0]["evidence"], "verified");
    assert_eq!(rows[1]["file"], "src/tips.ts");
    assert_ne!(rows[1]["evidence"], "verified");
    let short = run(root, &[&args[..], &["--limit", "1"]].concat());
    assert!(
        short.contains("1 leftover string reference")
            && short.contains("1 unresolved match")
            && short.contains("--limit 0"),
        "{short}"
    );
    assert_eq!(report, json(root, &args));
    assert_eq!(report, json(root, &[&args[..], &["--no-cache"]].concat()));
    fs::remove_file(root.join("src/other.ts")).unwrap();
    let unambiguous = run(root, &args);
    assert!(
        unambiguous.contains("2 leftover string references"),
        "{unambiguous}"
    );
    fs::write(root.join("src/menu.ts"), "").unwrap();
    let remaining = json(root, &args);
    assert_eq!(sites(&remaining).count(), 1, "{remaining}");
    assert_eq!(sites(&remaining).next().unwrap()["file"], "src/tips.ts");
    let other_scope = json(root, &["leftovers", "--path", "src/tips.ts"]);
    assert_eq!(sites(&other_scope).count(), 0, "{other_scope}");
}

#[test]
fn resolves_commits_without_observing_local_edits_and_fails_closed_for_bad_inputs() {
    let dir = baseline(&[
        ("routes/[id]/out.ts", "export function exportCsv() {}"),
        ("tips.ts", "let intro = 'exportCsv';"),
        (".gitignore", "*.ignored.ts\n.kagami/\n"),
    ]);
    let root = dir.path();
    let file = "routes/[id]/out.ts";
    fs::remove_file(root.join(file)).unwrap();
    git(root, &["add", "-u"]);
    fs::write(root.join("untracked.ts"), "let n = 'exportCsv';").unwrap();
    fs::write(root.join("tip.ignored.ts"), "let n = 'exportCsv';").unwrap();
    fs::write(root.join("tips.ts"), "let intro = 'ok';").unwrap();
    let now = json(root, &["leftovers", "--path", file]);
    assert_eq!(sites(&now).count(), 1, "{now}");
    assert_eq!(sites(&now).next().unwrap()["file"], "untracked.ts");
    commit(root);
    fs::write(root.join(".kagami.toml"), "invalid = ").unwrap();
    fs::write(root.join("tips.ts"), "let n = 'exportCsv';").unwrap();
    fs::write(root.join("untracked.ts"), "let n = 'ok';").unwrap();
    let dirty = git(root, &["status", "--porcelain=v1"]);
    let rev = json(
        root,
        &[
            "leftovers",
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--path",
            file,
        ],
    );
    assert_eq!(rev["groups"], now["groups"], "{rev}");
    assert_ne!(rev["base"], rev["head"]);
    assert_eq!(dirty, git(root, &["status", "--porcelain=v1"]));
    for rev in ["missing", "--help"] {
        let out = cli(root)
            .args(["--format=json", "leftovers", &format!("--base={rev}")])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let error: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(error["coverage"], "unavailable", "{error}");
        assert!(error["gaps"][0].as_str().unwrap().contains("base"));
    }
}

#[test]
fn follows_the_lost_production_edge_into_an_untouched_cycle_not_preexisting_debt() {
    let dir = baseline(&[
        ("main.go", "package main\nfunc main() {first()}\n"),
        (
            "helpers.go",
            "package main\nfunc first() {second()}\nfunc second(){first()}\nfunc unused() {}\n",
        ),
        (
            "helpers_test.go",
            "package main\nfunc TestFirst(){first()}\n",
        ),
    ]);
    let root = dir.path();
    fs::write(
        root.join("main.go"),
        "package main\nfunc main(){}\nfunc added(){}\n",
    )
    .unwrap();
    let report = json(root, &["leftovers", "--path", "main.go"]);
    assert_eq!(sites(&report).count(), 3, "{report}");
    let cycles: Vec<_> = sites(&report).filter(|s| s["kind"] == "cycle").collect();
    assert_eq!(cycles.len(), 2, "{report}");
    assert!(
        cycles
            .iter()
            .all(|s| s["file"] == "helpers.go"
                && s["reason"].as_str().unwrap().contains("test path")),
        "{report}"
    );
    assert!(
        report["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["cause"]["symbol"] == "added" && g["cause"]["change"] == "added"),
        "{report}"
    );
    let unselected = json(root, &["leftovers", "--path", "helpers.go"]);
    assert_eq!(sites(&unselected).count(), 0, "{unselected}");
}

#[test]
fn distinguishes_an_intentional_reexport_from_retiring_an_old_alias() {
    let dir = baseline(&[
        ("lib.ts", "export function exportCsv(){ return 1; }"),
        (
            "client.ts",
            "import {exportCsv as saveRows} from './lib';\nsaveRows();\n",
        ),
        ("guide.md", "Run `exportCsv` today."),
        ("hints.ts", "let text = 'try saveRows';"),
    ]);
    let root = dir.path();
    fs::write(
        root.join("impl.ts"),
        "export function exportCsv(){ return 1; }",
    )
    .unwrap();
    fs::write(root.join("lib.ts"), "export {exportCsv} from './impl';").unwrap();
    let moved = json(root, &["leftovers", "--path", "lib.ts"]);
    assert_eq!(sites(&moved).count(), 0, "{moved}");
    fs::remove_file(root.join("impl.ts")).unwrap();
    fs::write(
        root.join("lib.ts"),
        "export function saveCsv(){ return 1; }",
    )
    .unwrap();
    let report = json(root, &["leftovers"]);
    let g = report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["cause"]["change"] == "renamed")
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(g["cause"]["replacement"]["symbol"], "saveCsv");
    for path in ["client.ts", "guide.md", "hints.ts"] {
        assert!(
            g["sites"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["file"] == path),
            "{report}"
        );
    }
}

#[test]
fn coverage_changes_are_not_removals_or_a_clean_comparison() {
    let dir = baseline(&[
        ("lib.ts", "export function sortRows(){}\n"),
        ("guide.ts", "const msg = 'sortRows';\n"),
    ]);
    let root = dir.path();
    fs::write(root.join(".kagami.toml"), "ignore=['lib.ts']").unwrap();
    let ignored = json(root, &["leftovers"]);
    assert_eq!(ignored["coverage"], "partial", "{ignored}");
    assert_eq!(sites(&ignored).count(), 0, "{ignored}");
    fs::remove_file(root.join(".kagami.toml")).unwrap();
    for unusable in [b"export function (".as_slice(), &[0xff, 0xff]] {
        fs::write(root.join("lib.ts"), unusable).unwrap();
        let report = json(root, &["leftovers"]);
        assert_eq!(report["coverage"], "partial", "{report}");
        assert_eq!(sites(&report).count(), 0, "{report}");
        assert!(report["gaps"][0].as_str().unwrap().contains("lib.ts"));
    }
}

#[test]
fn follows_a_method_and_its_fields_to_a_new_owner_but_checks_old_qualified_names() {
    let dir = baseline(&[(
        "tests/reader.rs",
        r#"struct Editor { count: usize }
impl Editor {
    fn size(&self) -> usize { self.count }
    fn label(&self) -> usize { self.size() }
    fn erase(&self) {}
}
fn current(e: &Editor) { e.label(); }
fn stale(e: &Editor) { e.size(); }
fn log() {
    println!("show size, count and label");
    println!("Editor::size");
    println!("erase");
}
"#,
    )]);
    let root = dir.path();
    fs::write(
        root.join("tests/reader.rs"),
        r#"struct Editor { cache: Cache }
struct Cache { count: usize }
impl Cache {
    fn size(&self) -> usize { self.count }
    fn label(&self) -> usize { self.size() + 1 }
    fn erase(&self) {}
}
fn current(e: &Editor) { e.cache.label(); }
fn stale(e: &Editor) { e.size(); }
fn log() {
    println!("show size, count and label");
    println!("Editor::size");
    println!("erase");
}
"#,
    )
    .unwrap();
    let result = json(root, &["leftovers"]);
    let groups = result["groups"].as_array().unwrap();
    let group = |symbol: &str| {
        groups
            .iter()
            .find(|g| g["cause"]["symbol"] == symbol)
            .unwrap_or_else(|| panic!("missing {symbol}: {result}"))
    };
    let moved = group("Editor::size");
    assert_eq!(moved["cause"]["change"], "moved", "{result}");
    assert_eq!(moved["cause"]["replacement"]["symbol"], "Cache::size");
    assert!(
        moved["sites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["line"] == 9 && s["kind"] == "reference"),
        "{result}"
    );
    assert!(
        moved["sites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["line"] == 12 && s["kind"] == "string_reference"),
        "{result}"
    );
    assert!(!sites(&result).any(|s| s["line"] == 11), "{result}");
    // No caller follows erase. An identical empty body alone is not a move.
    assert_eq!(group("Editor::erase")["cause"]["change"], "removed");
    assert_eq!(group("Editor::erase")["sites"][0]["evidence"], "unresolved");
}

#[test]
fn edited_move_into_a_test_module_follows_the_new_binding() {
    let dir = baseline(&[
        ("Cargo.toml", "[package]\nname='fixture'\nversion='1.0.0'"),
        (
            "tests/api.rs",
            "fn leaf() -> u8 { 1 }\nfn load() -> u8 { leaf() + 1 }\nfn isolated() -> u8 { load() }\nfn run() { isolated(); }",
        ),
        (
            "tests/docs.rs",
            r#"fn message() { println!("expected isolated load from leaf"); }"#,
        ),
        (
            "src/lib.rs",
            "mod helper;\nuse helper::test_only;\nfn prod(){ test_only(); }\n",
        ),
        ("src/helper.rs", "#[cfg(test)] pub fn test_only() {}\n"),
    ]);
    let root = dir.path();
    fs::create_dir(root.join("tests/support")).unwrap();
    fs::write(
        root.join("tests/support/mod.rs"),
        "fn leaf() -> u8 { 2 }\nfn load() -> u8 { leaf() + 2 }\npub fn isolated() -> u8 { load() }\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/api.rs"),
        "mod support;\nuse support::isolated;\nfn run(){ isolated(); }\n",
    )
    .unwrap();
    let impact = json(root, &["blast-radius", "tests/support/mod.rs", "isolated"]);
    assert_eq!(impact["consumers"][0]["owner"]["symbol"], "run", "{impact}");
    let control = json(root, &["blast-radius", "src/helper.rs", "test_only"]);
    assert!(
        control["consumers"].as_array().unwrap().is_empty(),
        "{control}"
    );
    let result = json(root, &["leftovers"]);
    assert_eq!(sites(&result).count(), 0, "{result}");
}

#[test]
fn follows_super_to_the_declaring_module_not_the_path_override_directory() {
    let dir = baseline(&[
        ("Cargo.toml", "[package]\nname='fixture'\nversion='1.0.0'"),
        (
            "tests/api.rs",
            "#[path=\"cases/one.rs\"] mod examples;\nmod support;",
        ),
        ("tests/cases/one.rs", "fn setup() {}\nfn run() { setup(); }"),
        ("tests/cases/support.rs", "pub fn setup() {}"),
        ("tests/support/mod.rs", "pub fn other() {}"),
    ]);
    let root = dir.path();
    fs::write(
        root.join("tests/support/mod.rs"),
        "pub fn other() {}\npub fn setup() {}",
    )
    .unwrap();
    fs::write(
        root.join("tests/cases/one.rs"),
        "use super::support::{other, setup};\nfn run() { setup(); other(); }",
    )
    .unwrap();
    let right = json(root, &["blast-radius", "tests/support/mod.rs", "setup"]);
    assert_eq!(right["consumers"][0]["owner"]["symbol"], "run", "{right}");
    let wrong = json(root, &["blast-radius", "tests/cases/support.rs", "setup"]);
    assert!(wrong["consumers"].as_array().unwrap().is_empty(), "{wrong}");
    let report = json(root, &["leftovers"]);
    assert_eq!(sites(&report).count(), 0, "{report}");
}

#[test]
fn moving_an_owner_keeps_possible_reads_but_not_a_broken_import() {
    let binding = "pub struct Binding { pub target: u8 }\n";
    let caller = r#"mod old;
mod new;
use old::Binding;
pub fn label(rows: &[Binding]) -> u8 {
    let mut map = std::collections::BTreeMap::new();
    for row in rows { map.insert(0, row); }
    map.get(&0).unwrap().target
}
"#;
    let dir = baseline(&[
        ("src/lib.rs", caller),
        ("src/old.rs", binding),
        ("src/new.rs", ""),
    ]);
    let root = dir.path();
    fs::write(root.join("src/new.rs"), binding).unwrap();
    fs::write(root.join("src/old.rs"), "").unwrap();
    let broken = json(root, &["leftovers"]);
    assert!(sites(&broken).any(|s| s["line"] == 4), "{broken}");

    fs::write(
        root.join("src/lib.rs"),
        caller.replace("use old", "use new"),
    )
    .unwrap();
    let fixed = json(root, &["leftovers"]);
    assert_eq!(sites(&fixed).count(), 0, "{fixed}");

    fs::write(root.join("src/new.rs"), "pub struct Binding;").unwrap();
    let lost = json(root, &["leftovers"]);
    assert!(
        sites(&lost).any(|s| s["line"] == 7 && s["evidence"] == "unresolved"),
        "{lost}"
    );
}

#[test]
fn visibility_changes_only_flag_receivers_that_lost_the_candidate() {
    let dir = baseline(&[
        ("src/lib.rs", "mod helper; mod consumer;"),
        (
            "src/helper.rs",
            "struct Helper;\nimpl Helper { pub fn save(&self) {} }",
        ),
        ("src/consumer.rs", "fn act(x:T) { x.save(); }"),
    ]);
    let root = dir.path();
    let helper = root.join("src/helper.rs");
    fs::write(
        &helper,
        "struct Helper;\nimpl Helper { pub(crate) fn save(&self) {} }",
    )
    .unwrap();
    let report = json(root, &["leftovers"]);
    assert_eq!(sites(&report).count(), 0, "{report}");
    fs::write(helper, "struct Helper;\nimpl Helper { fn save(&self) {} }").unwrap();
    let report = json(root, &["leftovers"]);
    assert!(
        sites(&report).any(|s| s["file"] == "src/consumer.rs" && s["evidence"] == "unresolved"),
        "{report}"
    );
}

#[test]
fn rust_variant_constructions_survive_in_untouched_tests() {
    let dir = baseline(&[
        ("Cargo.toml", "[package]\nname='fixture'\nversion='1.0.0'"),
        (
            "src/lib.rs",
            "pub enum Server { Local, Hosted { id: u8 } }\n",
        ),
        (
            "tests/clients.rs",
            r#"use fixture::Server;
#[test] fn check(){
    let first = Server::Hosted { id: 1 };
    let second = Server::Hosted { id: 2 };
    let keep = Server::Local;
}
"#,
        ),
        (
            "tests/other.rs",
            "enum Other { Hosted }\nfn test(){ let k = Other::Hosted; }",
        ),
        ("tests/hints.rs", r#"fn tip(){ println!("Try Hosted"); }"#),
    ]);
    let root = dir.path();
    fs::write(root.join("src/lib.rs"), "pub enum Server { Local }\n").unwrap();
    let report = json(root, &["leftovers", "--path", "src/lib.rs"]);
    let g = report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["cause"]["symbol"] == "Server::Hosted")
        .unwrap_or_else(|| panic!("{report}"));
    let constructions: Vec<_> = g["sites"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "reference")
        .collect();
    assert_eq!(constructions.len(), 2, "{report}");
    assert_eq!(constructions[0]["line"], 3, "{report}");
    assert_eq!(constructions[1]["line"], 4);
    assert!(
        constructions
            .iter()
            .all(|s| s["test"] == true && s["reason"].as_str().unwrap().contains("construction")),
        "{report}"
    );
    assert!(
        sites(&report).any(|s| s["file"] == "tests/hints.rs"),
        "{report}"
    );
    assert!(!sites(&report).any(|s| s["file"] == "tests/other.rs"));
}

#[test]
fn checks_registrations_configuration_and_newly_obsolete_branches() {
    let dir = baseline(&[
        (
            "main.rs",
            r#"fn main() {
    register("send-mail", send);
    register("keep-live", send);
    let key = std::env::var("LOGIN_FLOW");
    if false { println!("old"); }
}
fn register(key: &str, callback: fn()) {}
fn send(){}
struct Plugin;
impl Plugin {
    fn tool_name(&self) -> ToolKey { ToolKey::from("poll_status") }
}
"#,
        ),
        ("sample.yaml", "LOGIN_FLOW: v1\n"),
        ("tests/data.json", r#"{"command": "poll_status"}"#),
        ("guide.md", "Run `send-mail`.\nOr use `keep-live`."),
        ("CHANGELOG.md", "Added `send-mail`."),
        ("src/handler.ts", "const note = 'send-mail';"),
    ]);
    let root = dir.path();
    fs::write(
        root.join("main.rs"),
        r#"fn main() {
    register("keep-live", send);
    if false { println!("old"); }
    if false { println!("new"); }
}
fn register(key: &str, callback: fn()) {}
fn send(){}
struct Plugin;
"#,
    )
    .unwrap();
    let report = json(root, &["leftovers"]);
    for path in [
        "sample.yaml",
        "tests/data.json",
        "guide.md",
        "src/handler.ts",
    ] {
        assert!(
            sites(&report).any(|s| s["file"] == path),
            "{path}: {report}"
        );
    }
    assert!(
        sites(&report)
            .all(|s| s["file"] != "CHANGELOG.md" && !(s["file"] == "guide.md" && s["line"] == 2)),
        "{report}"
    );
    let guards = sites(&report)
        .filter(|s| s["kind"] == "branch")
        .collect::<Vec<_>>();
    assert_eq!(guards.len(), 1, "{report}");
    assert_eq!(guards[0]["line"], 4);
}

#[test]
fn cites_explicit_document_links_but_not_a_preexisting_broken_anchor() {
    let dir = baseline(&[
        ("guide.md", "# Notes\n\n## Export rows\n"),
        (
            "docs/intro.md",
            "[See export](../guide.md#export-rows)\n[Existing](../guide.md#none)",
        ),
    ]);
    fs::write(dir.path().join("guide.md"), "# Notes\n").unwrap();
    // The target did change, but this new typo never named a heading.
    fs::write(dir.path().join("another.md"), "[Typo](guide.md#typo)").unwrap();
    let result = json(dir.path(), &["leftovers", "--path", "guide.md"]);
    assert_eq!(sites(&result).count(), 1, "{result}");
    let s = sites(&result).next().unwrap();
    assert_eq!(s["evidence"], "verified", "{result}");
    assert_eq!(s["file"], "docs/intro.md");
    assert_eq!(s["line"], 1);
}

#[test]
fn interpolation_calls_are_not_reported_again_as_string_references() {
    let swift = r#"func line(_ name: String) -> String { return "Name: \(quote(name))" }
func also(_ word: String) -> String { return "See quote: \(quote(word))" }
"#;
    let php = r#"function show(Display $app): string { return "App: {$app->label()}"; }
function title(Display $item): string { return "See label: {$item->label()}"; }
"#;
    let dir = baseline(&[
        (
            "title.swift",
            &format!(
                "func quote(_ text: String) -> String {{ return text.lowercased() }}\n{swift}"
            ),
        ),
        (
            "page.php",
            &format!(
                "<?php\nclass Display {{ public function label(): string {{ return 'click'; }} }}\n{php}"
            ),
        ),
    ]);
    fs::write(dir.path().join("title.swift"), swift).unwrap();
    fs::write(
        dir.path().join("page.php"),
        format!("<?php\nclass Display {{}}\n{php}"),
    )
    .unwrap();
    let report = json(dir.path(), &["leftovers"]);
    assert_eq!(report["coverage"], "complete");
    assert_eq!(
        sites(&report).filter(|s| s["kind"] == "reference").count(),
        4,
        "{report}"
    );
    let prose = sites(&report)
        .filter(|s| s["kind"] == "string_reference")
        .map(|s| (s["file"].as_str().unwrap(), s["line"].as_u64().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(prose.len(), 2, "{report}");
    assert!(prose.contains(&("page.php", 4)) && prose.contains(&("title.swift", 2)));
}

#[test]
fn finds_unregistered_literals_across_languages_and_skips_comments() {
    let dir = baseline(&[
        ("api.ts", "export function syncTeam() {}"),
        (
            "tips.rs",
            "fn f(){let s = r#\"Try syncTeam\"#; }\n// syncTeam",
        ),
        ("tips.go", "package t\nvar s = `syncTeam`"),
        ("tips.swift", "let msg = \"Try syncTeam\""),
        ("tips.php", "<?php $s = 'syncTeam';"),
        ("tips.sh", "echo \"Try syncTeam\""),
        ("tips.js", "const tip = `try syncTeam ${now}`;"),
        ("tips.svelte", "<script>let msg = 'syncTeam'</script>"),
        ("Justfile", "help:\n    echo \"Try syncTeam\""),
        ("tests/data.json", r#"{"name": "syncTeam"}"#),
        (
            "other.rs",
            r#"fn check() { assert!(!hints.contains("syncTeam")); }"#,
        ),
    ]);
    let root = dir.path();
    fs::remove_file(root.join("api.ts")).unwrap();
    let report = json(root, &["leftovers"]);
    for path in [
        "tips.rs",
        "tips.go",
        "tips.swift",
        "tips.php",
        "tips.sh",
        "tips.js",
        "tips.svelte",
        "Justfile",
        "tests/data.json",
    ] {
        assert!(
            sites(&report).any(|s| s["file"] == path),
            "{path}: {report}"
        );
    }
    assert_eq!(sites(&report).count(), 9, "{report}");
    assert!(sites(&report).all(|s| s["evidence"] == "inferred"));
}

#[test]
fn repeated_mentions_share_a_reason_without_hiding_sites_or_exact_literals() {
    let dir = baseline(&[
        ("lib.ts", "export function literal() {}"),
        (
            "tips.ts",
            "const a = 'literal';\nconst b = 'a literal';\nconst c = 'another literal';",
        ),
        ("usage.ts", "const d = 'show literal text';"),
    ]);
    let root = dir.path();
    fs::write(root.join("lib.ts"), "export {};").unwrap();
    let md = run(root, &["leftovers"]);
    for site in ["tips.ts:1", "tips.ts:2", "tips.ts:3", "usage.ts:1"] {
        assert!(md.contains(site), "{md}");
    }
    assert_eq!(md.matches("string mentions").count(), 1, "{md}");
    assert!(md.contains("literal `literal`"), "{md}");
    let capped = run(root, &["leftovers", "--limit", "3"]);
    assert!(
        !capped.contains("usage.ts:1") && capped.contains("3 of 4"),
        "{capped}"
    );
    assert_eq!(sites(&json(root, &["leftovers"])).count(), 4);
}

#[test]
fn does_not_bury_a_dangling_call_beneath_unrelated_homonyms() {
    let dir = baseline(&[
        ("lib.ts", "export function install() {}"),
        ("client.ts", "import {install} from './lib';\ninstall();"),
        ("other.ts", "export function install() {}"),
        (
            "tips.ts",
            r#"const a = "install";
const b = "install";
const c = "install";
const d = "install";
"#,
        ),
    ]);
    let root = dir.path();
    fs::write(root.join("lib.ts"), "export {};").unwrap();
    let md = run(root, &["leftovers"]);
    assert!(
        md.contains("client.ts:2")
            && md.contains("4 unresolved")
            && !md.contains("tips.ts:")
            && md.contains("--limit 0"),
        "{md}"
    );
    let full = run(root, &["leftovers", "--limit", "0"]);
    assert!(
        full.contains("tips.ts:1")
            && full.contains("tips.ts:4")
            && !full.contains("leftover string reference"),
        "{full}"
    );
}

#[test]
fn checks_unshadowed_namespace_sites_even_when_the_caller_was_rewritten() {
    let dir = baseline(&[
        (
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/*"]}}}"#,
        ),
        ("src/api.ts", "export function runJob(){}"),
        ("src/public.ts", "export * from './api';"),
        ("src/other.ts", "export function runJob(){}"),
        (
            "client.ts",
            r#"import * as api from "@lib/public";
import * as unrelated from "./src/other";
export function previous() { api["runJob"](); }
"#,
        ),
    ]);
    let root = dir.path();
    fs::write(root.join("src/api.ts"), "export {};").unwrap();
    fs::write(
        root.join("client.ts"),
        r#"import * as api from "@lib/public";
import * as unrelated from "./src/other";
function changed() { api["runJob"](); unrelated["runJob"](); }
function shadow(api: any) { api["runJob"](); }
"#,
    )
    .unwrap();
    let report = json(root, &["leftovers", "--path", "src/api.ts"]);
    let hits: Vec<_> = sites(&report).collect();
    assert_eq!(hits.len(), 1, "{report}");
    assert_eq!(hits[0]["file"], "client.ts");
    assert_eq!(hits[0]["line"], 3);
    assert_eq!(hits[0]["kind"], "string_reference");
    assert_eq!(hits[0]["evidence"], "verified");
    assert!(hits[0]["reason"].as_str().unwrap().contains("api["));

    // Even a new consumer can use the retired name. The surviving
    // same-named export in a different module is not its target.
    fs::write(
        root.join("new.ts"),
        "import {runJob} from '@lib/api';\nimport {runJob as other} from '@lib/other';",
    )
    .unwrap();
    let report = json(root, &["leftovers", "--path", "src/api.ts"]);
    let new: Vec<_> = sites(&report).filter(|s| s["file"] == "new.ts").collect();
    assert_eq!(new.len(), 1, "{report}");
    assert_eq!(new[0]["line"], 1);
    assert_eq!(new[0]["evidence"], "verified");
}

#[test]
fn verifies_named_imports_when_a_module_disappears_but_not_when_an_export_is_forwarded() {
    let dir = baseline(&[
        ("api.ts", "export function runJob(){}"),
        ("unused.ts", "import {runJob as start} from './api';"),
        ("guide.ts", "export const tip='try runJob';"),
    ]);
    let root = dir.path();
    let query = ["leftovers", "--path", "api.ts"];
    fs::remove_file(root.join("api.ts")).unwrap();
    let missing = json(root, &query);
    assert!(
        sites(&missing).any(|s| s["file"] == "unused.ts"
            && s["evidence"] == "verified"
            && s["reason"].as_str().unwrap().contains("missing module")),
        "{missing}"
    );
    fs::write(root.join("api.ts"), "export * from './impl';").unwrap();
    fs::write(
        root.join("impl.ts"),
        "export function runJob(){ return 42; }",
    )
    .unwrap();
    let forwarded = json(root, &query);
    assert_eq!(sites(&forwarded).count(), 0, "{forwarded}");
    fs::write(root.join("api.ts"), "export * from 'external-package';").unwrap();
    let uncertain = json(root, &query);
    assert!(
        sites(&uncertain).all(|s| s["evidence"] != "verified"),
        "{uncertain}"
    );
    assert_eq!(uncertain["coverage"], "partial", "{uncertain}");
}

#[test]
fn separates_a_retired_registration_from_ordinary_functions_and_compatibility_aliases() {
    let dir = baseline(&[
        (
            "main.rs",
            r#"fn main() {
    register("poll_status", check);
}
fn check(){}
#[derive(Deserialize)]
struct Options {
    #[serde(rename="old_name")]
    name:String,
}
"#,
        ),
        ("helpers.rs", "pub fn poll_status() {}"),
        (
            "guide.md",
            "Try \x60poll_status\x60.\nThe option \x60old_name\x60 is accepted.",
        ),
        ("tests/data.json", r#"{"operation":"poll_status"}"#),
        (
            "tests/check.rs",
            r#"fn ensure_removed() { assert!(!hints.contains("poll_status")); }"#,
        ),
    ]);
    let root = dir.path();
    fs::write(
        root.join("main.rs"),
        r#"fn main() {}
fn check(){}
#[derive(Deserialize)]
struct Options {
    #[serde(rename="new_name", alias="old_name")]
    name:String,
}
"#,
    )
    .unwrap();
    let report = json(root, &["leftovers"]);
    let hits: Vec<_> = sites(&report)
        .filter(|s| s["kind"] != "unreachable")
        .collect();
    assert_eq!(hits.len(), 2, "{report}");
    assert!(
        hits.iter().all(|s| s["evidence"] == "inferred"
            && s["reason"].as_str().unwrap().contains("poll_status")),
        "{report}"
    );
}

#[test]
fn matches_a_synthesized_contract_once_without_tokenizing_it_as_prose() {
    let dir = baseline(&[
        ("justfile", "build:\n    echo done\n"),
        ("invoke.sh", "just build\n"),
        ("tip.ts", r#"const hint = "Run build first";"#),
        ("setup.sh", "export MODE=normal\n"),
        ("registry.rs", r#"fn init() { register("MODE", load); }"#),
        ("runner.ts", "const mode = process.env.MODE;"),
    ]);
    let root = dir.path();
    for path in ["justfile", "setup.sh", "registry.rs"] {
        fs::write(root.join(path), "").unwrap();
    }
    let report = json(root, &["leftovers"]);
    assert_eq!(sites(&report).count(), 3, "{report}");
    for (path, symbol) in [
        ("invoke.sh", "command just:build"),
        ("tip.ts", "build"),
        ("runner.ts", "environment key MODE"),
    ] {
        assert!(
            report["groups"].as_array().unwrap().iter().any(|g| {
                g["cause"]["symbol"] == symbol
                    && g["sites"][0]["file"] == path
                    && g["sites"][0]["evidence"] == "inferred"
            }),
            "{path}: {report}"
        );
    }
}

#[test]
fn flags_surviving_consumers_of_a_removed_schema_method_and_unquoted_environment_key() {
    let dir = baseline(&[
        (
            "rpc.schema.json",
            r#"{"title":"ApiRequest","properties":{"method":{"const":"files/export"}}}"#,
        ),
        ("client.ts", r#"const method = "files/export";"#),
        ("setup.sh", "#!/bin/bash\nexport UPLOAD_MODE=normal\n"),
        ("runner.ts", "const mode = process.env.UPLOAD_MODE;"),
    ]);
    let root = dir.path();
    fs::write(
        root.join("rpc.schema.json"),
        r#"{"title":"ApiRequest","properties":{"method":{"const":"files/list"}}}"#,
    )
    .unwrap();
    fs::write(root.join("setup.sh"), "#!/bin/bash\n").unwrap();
    let report = json(root, &["leftovers"]);
    for path in ["client.ts", "runner.ts"] {
        assert!(
            sites(&report).any(|s| s["file"] == path && s["evidence"] == "inferred"),
            "{path}: {report}"
        );
    }
}

#[test]
fn keeps_unrelated_wire_fields_and_ambiguous_names_out_of_the_first_view() {
    let dir = baseline(&[
        (
            "handler.rs",
            r#"struct Args {
    #[serde(rename="session_id")]
    _session_id: i32,
}
impl Args {
    fn command_name(&self) -> &'static str { "read_file" }
}
"#,
        ),
        (
            "other.rs",
            "struct Other { session_id: i32 }\nfn read_file(){}\n",
        ),
        (
            "clients.ts",
            r#"const s1="session_id";
const s2="session_id";
const s3="session_id";
const tip="Try read_file";
const tool="read_file";
const fallback="read_file";
"#,
        ),
        ("api.ts", "export function removeEntry() {}"),
        ("guide.md", "Try \x60removeEntry\x60."),
    ]);
    let root = dir.path();
    fs::remove_file(root.join("handler.rs")).unwrap();
    fs::remove_file(root.join("api.ts")).unwrap();
    let first = run(root, &["leftovers", "--limit=1"]);
    assert!(
        first.contains("Showing 1 of 4 sites to inspect")
            && first.contains("leftovers --limit 4`")
            && first.contains("--limit 0"),
        "{first}"
    );
    let expanded = run(root, &["leftovers", "--limit", "4"]);
    assert!(
        expanded.contains("clients.ts:4")
            && expanded.contains("clients.ts:6")
            && expanded.contains("guide.md:1")
            && !expanded.contains("clients.ts:1")
            && expanded.contains("leftovers --limit 0`"),
        "{expanded}"
    );
    let md = run(root, &["leftovers", "--limit", "2"]);
    assert!(
        md.contains("clients.ts:5")
            && md.contains("guide.md:1")
            && md.contains("3 unresolved")
            && !md.contains("clients.ts:1"),
        "{md}"
    );
    let all = json(root, &["leftovers"]);
    assert!(
        sites(&all)
            .any(|s| s["line"] == 1 && s["file"] == "clients.ts" && s["evidence"] == "unresolved"),
        "{all}"
    );
    assert!(
        sites(&all)
            .any(|s| s["line"] == 4 && s["file"] == "clients.ts" && s["text_match"] == "mention"),
        "{all}"
    );
}

#[test]
fn reports_only_relevant_recovery_in_unchanged_consumers() {
    for (broken, coverage) in [
        ("const item = ;\nconst tip = 'runJob';", "complete"),
        ("const item = 'runJob", "partial"),
    ] {
        let dir = baseline(&[
            ("api.ts", "export function runJob() {}"),
            ("client.ts", broken),
        ]);
        let root = dir.path();
        fs::remove_file(root.join("api.ts")).unwrap();
        let report = json(root, &["leftovers"]);
        assert_eq!(report["coverage"], coverage, "{report}");
        if coverage == "complete" {
            assert!(
                sites(&report).any(|s| s["file"] == "client.ts" && s["line"] == 2),
                "{report}"
            );
        }
    }
}

#[test]
fn honors_each_snapshots_custom_allowlist_and_invalidates_warm_results() {
    let dir = baseline(&[
        (
            "main.go",
            "package main\nfunc main() { send() }\nfunc send(){}\n",
        ),
        (
            ".kagami.toml",
            "[dead]\nallowlist='./rules/exceptions.list'\n",
        ),
        ("rules/exceptions.list", "send\n"),
        (".gitignore", ".kagami/\n"),
    ]);
    let root = dir.path();
    fs::write(
        root.join("main.go"),
        "package main\nfunc main() {}\nfunc send(){}\n",
    )
    .unwrap();
    let active = json(root, &["leftovers"]);
    assert_eq!(sites(&active).count(), 0, "{active}");
    assert_eq!(active["coverage"], "complete");
    commit(root);
    let args = ["leftovers", "--base", "HEAD^", "--head", "HEAD"];
    let rev = json(root, &args);
    assert_eq!(rev["groups"], active["groups"]);
    fs::write(root.join("rules/exceptions.list"), "# No exceptions\n").unwrap();
    let updated = json(root, &["leftovers", "--base", "HEAD^"]);
    assert!(
        sites(&updated)
            .any(|s| s["kind"] == "unreachable" && s["reason"].as_str().unwrap().contains("send")),
        "{updated}"
    );
    assert_eq!(rev, json(root, &args));
    assert_eq!(
        updated,
        json(root, &["leftovers", "--base", "HEAD^", "--no-cache"])
    );
}

#[test]
fn follows_a_lost_allowlist_root_into_unchanged_code_but_not_existing_debt() {
    let dir = baseline(&[
        (
            "main.go",
            "package main\nfunc main() { keep() }\nfunc serve(){ load() }\n\
             func load(){ render() }\nfunc render(){ load() }\nfunc keep(){}\nfunc old(){}\n",
        ),
        (".deadcode-allowlist", "# external\n main.go:serve \nkeep\n"),
    ]);
    let root = dir.path();
    let args = ["leftovers", "--path", ".deadcode-allowlist"];
    fs::write(root.join(".deadcode-allowlist"), "serve\n").unwrap();
    let still_live = json(root, &args);
    assert_eq!(sites(&still_live).count(), 0, "{still_live}");
    fs::remove_file(root.join(".deadcode-allowlist")).unwrap();
    let report = json(root, &args);
    assert_eq!(report["coverage"], "complete", "{report}");
    let cause = &report["groups"][0]["cause"];
    assert_eq!(cause["file"], ".deadcode-allowlist", "{report}");
    assert_eq!(cause["line"], 2);
    assert!(cause["symbol"].as_str().unwrap().contains("main.go:serve"));
    let hits: Vec<_> = sites(&report).collect();
    assert_eq!(hits.len(), 3, "{report}");
    assert_eq!(hits.iter().filter(|s| s["kind"] == "cycle").count(), 2);
    assert!(hits.iter().all(|s| {
        s["file"] == "main.go"
            && (3..=5).contains(&s["line"].as_u64().unwrap())
            && s["evidence"] == "inferred"
    }));
    let untouched = json(root, &["leftovers", "--path", "main.go"]);
    assert_eq!(sites(&untouched).count(), 0, "{untouched}");
    commit(root);
    let pinned = json(root, &["leftovers", "--base", "HEAD^", "--head", "HEAD"]);
    assert_eq!(pinned["groups"], report["groups"]);
}

#[test]
fn reports_an_unbound_rule_only_when_it_lost_its_last_definition() {
    let dir = baseline(&[
        ("src/a.rs", "pub fn run() {}\npub fn keep() {}\n"),
        ("src/b.rs", "pub fn keep() {}\n"),
        (".kagami.toml", "[dead]\nallowlist = 'rules/roots.list'\n"),
        ("rules/roots.list", "# run\nkeep\nsrc/a.rs:run\nmissing\n"),
    ]);
    let root = dir.path();
    fs::remove_file(root.join("src/a.rs")).unwrap();
    let report = json(root, &["leftovers", "--path", "src/a.rs"]);
    let rules: Vec<_> = sites(&report)
        .filter(|s| s["kind"] == "configuration")
        .collect();
    assert_eq!(rules.len(), 1, "{report}");
    assert_eq!(rules[0]["file"], "rules/roots.list");
    assert_eq!(rules[0]["line"], 3);
    assert!(
        rules[0]["reason"]
            .as_str()
            .unwrap()
            .contains("src/a.rs:run")
    );
    fs::write(root.join("rules/roots.list"), "keep\nmissing\n").unwrap();
    let updated = json(root, &["leftovers"]);
    assert_eq!(sites(&updated).count(), 0, "{updated}");
}

#[test]
fn switching_root_lists_attributes_only_lost_paths_to_the_setting() {
    let dir = baseline(&[
        ("main.go", "package main\nfunc main(){}\nfunc send(){}\n"),
        ("rules/old.list", "send\n"),
        ("rules/new.list", "# no roots\n"),
        (".kagami.toml", "[dead]\nallowlist = 'rules/old.list'\n"),
    ]);
    let root = dir.path();
    fs::write(
        root.join(".kagami.toml"),
        "# allowlist example\n[dead]\nallowlist = 'rules/new.list'\n",
    )
    .unwrap();
    let report = json(root, &["leftovers", "--path", ".kagami.toml"]);
    assert_eq!(report["coverage"], "complete", "{report}");
    assert_eq!(sites(&report).count(), 1, "{report}");
    let cause = &report["groups"][0]["cause"];
    assert_eq!(cause["file"], ".kagami.toml");
    assert_eq!(cause["line"], 3);
    assert_eq!(report["groups"][0]["sites"][0]["line"], 3);
    fs::write(root.join("rules/new.list"), "main.go:send\n").unwrap();
    let kept = json(root, &["leftovers"]);
    assert_eq!(sites(&kept).count(), 0, "{kept}");
}

#[test]
fn go_expression_allocation_keeps_string_offsets_and_real_syntax_gaps() {
    let d = baseline(&[
        ("feature.go", "package p\nfunc saveReport() {}\n"),
        (
            "tip.go",
            r#"package p
func tip() *string {
    // new("saveReport") in a comment is not a reference
    return new("Try saveReport")
}
"#,
        ),
    ]);
    let root = d.path();
    fs::write(root.join("feature.go"), "package p\n").unwrap();
    let args = ["leftovers", "--path", "feature.go"];
    let report = json(root, &args);
    assert_eq!(report["coverage"], "complete", "{report}");
    let mentions: Vec<_> = sites(&report)
        .filter(|s| s["kind"] == "string_reference")
        .collect();
    assert_eq!(mentions.len(), 1, "{report}");
    assert_eq!(mentions[0]["line"], 4, "{report}");
    assert_eq!(report, json(root, &args));
    fs::write(
        root.join("tip.go"),
        "package p\nfunc tip(){ _ = new(\"Try saveReport\" + ) }\n",
    )
    .unwrap();
    let partial = json(root, &args);
    assert_eq!(partial["coverage"], "partial", "{partial}");
}

#[test]
fn distinguish_supported_grammar_shapes_from_real_gaps_in_changed_files() {
    for (path, valid, invalid) in [
        (
            "flags.ts",
            r#"export type Status = { flags?: import("./kinds").Flag[] }"#,
            r#"export type Status = { flags?: import("./kinds").Flag?[] }"#,
        ),
        (
            "indexed.ts",
            r#"function render(opts?: import("./protocol").Entry["spans"]) {}"#,
            r#"function render(opts?: import("./protocol").Entry["spans", "names"]) {}"#,
        ),
        ("install.sh", "exec 9<>\"$FILE\"", "exec 9< >\"$FILE\""),
        (
            "read.rs",
            "fn read(opts: Options) { let Options { name, code, enabled, #[cfg(unix)] value } = opts; }",
            "fn read(opts: Options) { let Options { name, code, enabled, #[cfg(unix] value } = opts; }",
        ),
    ] {
        let d = baseline(&[(path, valid)]);
        let root = d.path();
        for (src, want) in [(valid, "complete"), (invalid, "partial")] {
            fs::write(root.join(path), format!("{src}\n")).unwrap();
            let report = json(root, &["leftovers"]);
            assert_eq!(report["coverage"], want, "{path}: {report}");
        }
    }
}

#[test]
fn ignores_failures_in_excluded_inputs_without_hiding_failures_in_selected_files() {
    let dir = baseline(&[
        (".kagami.toml", "ignore = ['ignored file.ts']"),
        ("ignored file.ts", "export {};"),
        ("vendor/data.js", "export {};"),
        ("api.ts", "export function getRows() {}"),
        ("app.ts", "import {getRows} from './api'; getRows();"),
    ]);
    let root = dir.path();
    fs::write(root.join("ignored file.ts"), [0, 0]).unwrap();
    fs::write(root.join("vendor/data.js"), [0, 0]).unwrap();
    commit(root);
    fs::write(root.join("api.ts"), "export {};").unwrap();
    let result = json(root, &["leftovers"]);
    assert_eq!(result["coverage"], "complete", "{result}");
    assert!(sites(&result).any(|s| s["file"] == "app.ts"), "{result}");
    let scoped = json(root, &["leftovers", "--path", "vendor/data.js"]);
    assert_eq!(scoped["coverage"], "partial", "{scoped}");
    assert!(
        scoped["gaps"][0]
            .as_str()
            .unwrap()
            .contains("vendor/data.js"),
        "{scoped}"
    );
}

#[test]
fn attributes_a_broken_line_range_only_if_it_used_to_fit_the_file() {
    let dir = baseline(&[
        ("guide.md", "[Lines](lib.rs#L1-L2)\n"),
        ("lib.rs", "// first\n// second\n"),
    ]);
    let root = dir.path();
    fs::write(root.join("lib.rs"), "// first\n").unwrap();
    fs::write(root.join("new.md"), "[Invalid](lib.rs#L8)").unwrap();
    let result = json(root, &["leftovers", "--path", "lib.rs"]);
    assert_eq!(sites(&result).count(), 1, "{result}");
    assert_eq!(sites(&result).next().unwrap()["file"], "guide.md");
}

#[test]
fn checks_alias_calls_and_strings_but_not_an_updated_rust_binding() {
    let base = "mod helper;\nuse helper::export_csv as save;\npub fn run(){ save(); }\n";
    let dir = baseline(&[
        ("src/lib.rs", base),
        (
            "src/helper.rs",
            "pub fn stream() {}\npub fn export_csv() {}",
        ),
        ("src/banner.rs", "const TIP: &str = \"try save\";"),
    ]);
    let root = dir.path();
    fs::write(root.join("src/helper.rs"), "pub fn stream() {}").unwrap();
    let args = ["leftovers", "--path", "src/helper.rs"];
    let report = json(root, &args);
    assert!(
        sites(&report)
            .any(|s| s["file"] == "src/lib.rs" && s["line"] == 3 && s["kind"] == "reference"),
        "{report}"
    );
    assert!(
        sites(&report).any(|s| s["file"] == "src/banner.rs" && s["kind"] == "string_reference"),
        "{report}"
    );
    fs::write(
        root.join("src/lib.rs"),
        base.replace("export_csv", "stream"),
    )
    .unwrap();
    let fixed = json(root, &args);
    assert!(!sites(&fixed).any(|s| s["file"] == "src/lib.rs"), "{fixed}");
}

#[test]
fn follows_default_import_aliases_and_distinguishes_star_from_explicit_forwarding() {
    let dir = baseline(&[
        ("api.ts", "export default function exportCsv() {}"),
        ("menu.ts", "import saveRows from './api';\nsaveRows();\n"),
        (
            "ns.ts",
            "import * as api from './api';\napi.default();\napi['default']();",
        ),
        (
            "one.ts",
            "import {default as write} from './api';\nwrite();",
        ),
        ("public.ts", "export {default as save} from './api';"),
        ("tip.ts", "const tip = 'Use saveRows or write';"),
        ("other.ts", "export default function saveNew() {}"),
    ]);
    let root = dir.path();
    let args = ["leftovers", "--path", "api.ts"];
    fs::write(root.join("api.ts"), "export * from './other';").unwrap();
    let report = json(root, &args);
    assert_eq!(report["coverage"], "complete", "{report}");
    for file in ["menu.ts", "one.ts", "ns.ts"] {
        assert!(
            sites(&report)
                .any(|s| s["file"] == file && s["line"] == 2 && s["evidence"] == "verified"),
            "{report}"
        );
    }
    assert!(
        sites(&report)
            .any(|s| s["file"] == "ns.ts" && s["line"] == 3 && s["kind"] == "string_reference"),
        "{report}"
    );
    assert!(
        sites(&report).any(|s| s["file"] == "public.ts" && s["evidence"] == "verified"),
        "{report}"
    );
    for alias in ["saveRows", "write"] {
        assert!(
            sites(&report).any(|s| s["file"] == "tip.ts"
                && s["reason"].as_str().unwrap().contains(alias)
                && s["evidence"] == "inferred"),
            "{report}"
        );
    }
    fs::write(root.join("api.ts"), "export {default} from './other';").unwrap();
    let fixed = json(root, &args);
    assert_eq!(sites(&fixed).count(), 0, "{fixed}");
}

#[test]
fn checks_runtime_consumers_even_when_a_type_of_the_same_name_survives() {
    let dir = baseline(&[
        ("api.ts", "export class Rows {}"),
        ("model.ts", "export class Rows {}"),
        (
            "menu.ts",
            "import * as api from './api';\nnew api['Rows']();",
        ),
        ("item.ts", "import { Rows } from './api';\nnew Rows();"),
        (
            "types.ts",
            "import type {Rows} from './api';\nfunction print(r: Rows){}",
        ),
        ("public.ts", "export {type Rows} from './api';"),
    ]);
    let root = dir.path();
    let args = ["leftovers", "--path", "api.ts"];
    for replacement in [
        "export interface Rows {}",
        "export type {Rows} from './model';",
        "export {type Rows} from './model';",
    ] {
        fs::write(root.join("api.ts"), replacement).unwrap();
        let report = json(root, &args);
        for file in ["menu.ts", "item.ts"] {
            assert!(
                sites(&report)
                    .any(|s| s["file"] == file && s["line"] == 2 && s["evidence"] == "verified"),
                "{replacement}: {report}"
            );
        }
        assert!(
            !sites(&report).any(|s| s["file"] == "types.ts" || s["file"] == "public.ts"),
            "{replacement}: {report}"
        );
    }
    fs::write(root.join("api.ts"), "export {Rows} from './model';").unwrap();
    let fixed = json(root, &args);
    assert_eq!(sites(&fixed).count(), 0, "{fixed}");
}

#[test]
fn does_not_verify_a_missing_export_across_dynamic_commonjs_interop() {
    let dir = baseline(&[
        ("api.js", "export function runJob() {}"),
        ("menu.js", "import * as api from './api';\napi['runJob']();"),
    ]);
    let root = dir.path();
    let args = ["leftovers", "--path", "api.js"];
    for replacement in [
        "exports.runJob = () => {};",
        "module.exports = { runJob() {} };",
        "Object.defineProperty(exports, 'runJob', {value: () => {}});",
    ] {
        fs::write(root.join("api.js"), replacement).unwrap();
        let report = json(root, &args);
        assert_eq!(report["coverage"], "partial", "{replacement}: {report}");
        assert!(
            !sites(&report).any(|s| s["evidence"] == "verified"),
            "{report}"
        );
    }
    fs::write(root.join("api.js"), "export {}; // module.exports = {}").unwrap();
    let result = json(root, &args);
    assert_eq!(result["coverage"], "complete", "{result}");
    assert!(
        sites(&result).any(|s| s["evidence"] == "verified"),
        "{result}"
    );
}

#[test]
fn checks_module_reads_not_shadowed_receivers_or_side_effect_imports() {
    let dir = baseline(&[
        (
            "api.ts",
            "export function render() {}\nexport default function start() {}",
        ),
        (
            "menu.ts",
            r#"import * as api from "./api";
function shadow(api: any) { api.render(); }
function useIt() { api.render(); }
async function loadOnly() { await import("./api"); }
"#,
        ),
        (
            "alias.ts",
            r#"import * as tools from "./api";
function unrelated(api: any) { api.render(); }
"#,
        ),
        (
            "loader.ts",
            r#"async function callIt() { (await import("./api")).render(); }
async function useDefault() { (await import("./api")).default(); }
async function key() { (await import("./api"))["render"](); }
"#,
        ),
        ("hint.ts", r#"const tip = "Try ren\u0064er";"#),
        (
            "keys.ts",
            r#"import * as api from "./api";
api['ren\u0064er']();
api['ren\u0064erFast']();
"#,
        ),
    ]);
    let root = dir.path();
    fs::write(root.join("api.ts"), "export {};").unwrap();
    let report = json(root, &["leftovers", "--path", "api.ts"]);
    let hits: Vec<_> = sites(&report).collect();
    assert_eq!(hits.len(), 6, "{report}");
    for (file, line, kind) in [
        ("menu.ts", 3, "reference"),
        ("loader.ts", 1, "reference"),
        ("loader.ts", 2, "reference"),
        ("loader.ts", 3, "string_reference"),
        ("keys.ts", 2, "string_reference"),
    ] {
        assert!(
            hits.iter().any(|s| s["file"] == file
                && s["line"] == line
                && s["evidence"] == "verified"
                && s["kind"] == kind),
            "{report}"
        );
    }
    assert!(
        hits.iter()
            .any(|s| s["file"] == "hint.ts" && s["evidence"] == "inferred"),
        "{report}"
    );
}

#[test]
fn a_missing_namespace_member_is_not_a_broken_call_when_absence_is_expected() {
    let dir = baseline(&[
        ("api.js", "export function exportCsv(){}"),
        (
            "legacy.js",
            r#"import * as api from "./api.js";
export const run = () => api["exportCsv"]?.() ?? "local";
export const supported = typeof api.exportCsv === "function";
export const write = api.exportCsv ?? fallback;
export const load = async () => (await import("./api.js")).exportCsv?.();
"#,
        ),
        (
            "calls.js",
            r#"import * as api from "./api.js";
api["exportCsv"]();
api?.exportCsv();
api.exportCsv?.(); api.exportCsv();
"#,
        ),
        ("change.test.js", "export {};"),
    ]);
    let root = dir.path();
    fs::write(root.join("api.js"), "export {};").unwrap();
    fs::write(
        root.join("change.test.js"),
        r#"import * as api from "./api.js";
expect(api["exportCsv"]).toBeUndefined();
expect(api.exportCsv).toBeUndefined();
expect(api.exportCsv).not.toBeDefined();
expect(api.exportCsv()).not.toBeDefined();
expect(api.exportCsv).toBeDefined();
"#,
    )
    .unwrap();
    let query = ["leftovers", "--path", "api.js"];
    let report = json(root, &query);
    assert_eq!(report["coverage"], "complete", "{report}");
    let mut verified = sites(&report)
        .filter(|s| s["evidence"] == "verified")
        .map(|s| (s["file"].as_str().unwrap(), s["line"].as_u64().unwrap()))
        .collect::<Vec<_>>();
    verified.sort_unstable();
    assert_eq!(
        verified,
        [
            ("calls.js", 2),
            ("calls.js", 3),
            ("calls.js", 4),
            ("change.test.js", 5),
            ("change.test.js", 6),
        ],
        "{report}"
    );
    assert_eq!(sites(&report).count(), verified.len());
    fs::remove_file(root.join("api.js")).unwrap();
    let missing = json(root, &query);
    assert!(
        sites(&missing).any(|s| s["file"] == "legacy.js"
            && s["reason"].as_str().unwrap().contains("missing module")),
        "{missing}"
    );
}

#[test]
fn typeof_needs_the_value_even_when_the_import_is_erased() {
    let dir = baseline(&[
        ("api.ts", "export class Client {}"),
        (
            "types.ts",
            "import type {Client as C} from './api';\nexport type T = C;\nexport type F = typeof C;",
        ),
    ]);
    let root = dir.path();
    fs::write(root.join("api.ts"), "export interface Client {}").unwrap();
    let report = json(root, &["leftovers"]);
    let hits: Vec<_> = sites(&report).filter(|s| s["file"] == "types.ts").collect();
    assert_eq!(hits.len(), 1, "{report}");
    assert_eq!(hits[0]["line"], 3);
}

#[test]
fn checks_the_endpoint_of_a_forwarder_and_follows_retired_aliases() {
    let dir = baseline(&[
        ("api.ts", "export function exportCsv() {}"),
        ("next.ts", "export {};"),
        ("barrel.ts", "export {exportCsv as emit} from './api';"),
        (
            "index.ts",
            "import {emit} from './barrel';\nexport {emit as write};",
        ),
        ("menu.ts", "import {write as save} from './index';\nsave();"),
        ("tips.ts", "const tip = 'Use save';"),
    ]);
    let root = dir.path();
    let args = ["leftovers", "--path", "api.ts"];
    fs::write(root.join("api.ts"), "export {exportCsv} from './next';").unwrap();
    let report = json(root, &args);
    assert_eq!(report["coverage"], "complete", "{report}");
    assert_eq!(report["groups"].as_array().unwrap().len(), 1, "{report}");
    for path in ["barrel.ts", "index.ts", "menu.ts"] {
        assert!(
            sites(&report).any(|s| s["file"] == path && s["evidence"] == "verified"),
            "{report}"
        );
    }
    assert!(
        sites(&report).any(|s| s["file"] == "tips.ts" && s["evidence"] == "inferred"),
        "{report}"
    );
    fs::write(root.join("next.ts"), "export function exportCsv() {}").unwrap();
    let fixed = json(root, &args);
    assert_eq!(fixed["coverage"], "complete", "{fixed}");
    assert_eq!(sites(&fixed).count(), 0, "{fixed}");
    fs::write(root.join("next.ts"), "export {exportCsv} from './api';").unwrap();
    let cycle = json(root, &args);
    assert_eq!(cycle["coverage"], "partial", "{cycle}");
    assert!(
        !sites(&cycle).any(|s| s["evidence"] == "verified"),
        "{cycle}"
    );
}

#[test]
fn a_syntactically_possible_export_is_not_a_verified_removal() {
    let dir = baseline(&[
        ("api.ts", "export function runJob() {}"),
        (
            "menu.ts",
            "import {runJob} from './api';\nconst handler = runJob;",
        ),
        ("other.ts", "export const start = 1;"),
    ]);
    let root = dir.path();
    for replacement in [
        "export * as runJob from './other';",
        "export const {runJob} = handlers;",
        "export declare function runJob(): number;",
        "export declare const runJob: () => number;",
        "export namespace runJob { export const name = 'job'; }",
        "export {job as runJob} from 'external';",
    ] {
        fs::write(root.join("api.ts"), replacement).unwrap();
        let report = json(root, &["leftovers", "--path", "api.ts"]);
        assert_eq!(report["coverage"], "partial", "{replacement}: {report}");
        assert!(
            !sites(&report).any(|s| s["evidence"] == "verified"),
            "{report}"
        );
    }
}

#[test]
fn a_forwarder_must_keep_the_old_default_and_a_loader_is_not_a_verified_use() {
    let dir = baseline(&[
        ("api.ts", "export default function show() {}"),
        ("next.ts", "export function render() {}"),
        ("app.ts", "import show from './api';\nshow();"),
        ("lazy.ts", "const view = React.lazy(() => import('./api'));"),
    ]);
    let root = dir.path();
    let args = ["leftovers", "--path", "api.ts"];
    fs::write(root.join("api.ts"), "export {default} from './next';").unwrap();
    let report = json(root, &args);
    assert!(
        sites(&report).any(|s| s["file"] == "app.ts" && s["evidence"] == "verified"),
        "{report}"
    );
    assert!(
        sites(&report).any(|s| s["file"] == "lazy.ts" && s["evidence"] == "unresolved"),
        "{report}"
    );
    fs::write(
        root.join("api.ts"),
        "export {render as default} from './next';",
    )
    .unwrap();
    let fixed = json(root, &args);
    assert_eq!(sites(&fixed).count(), 0, "{fixed}");
}

#[test]
fn changing_the_shape_of_an_already_dead_export_does_not_introduce_it() {
    let dir = baseline(&[
        ("api.ts", "export class Rows {}"),
        (
            "client.ts",
            "import type {Rows} from './api';\ntype Local = Rows;",
        ),
    ]);
    let root = dir.path();
    fs::write(root.join("api.ts"), "export interface Rows {}").unwrap();
    let report = json(root, &["leftovers"]);
    assert_eq!(sites(&report).count(), 0, "{report}");
}

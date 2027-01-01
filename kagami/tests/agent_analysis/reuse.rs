use super::*;
use std::io::Write;
use std::process::Stdio;

const FIRST: &str = r#"package view
import "strings"
import "example.org/text/cleaner"
func displayText(s string) string {
    return strings.Join(strings.Fields(cleaner.Safe(s, false)), " ")
}
"#;

#[test]
fn find_an_operation_before_the_second_helper_exists() {
    let dir = project(&[
        ("go.mod", "module example.org/text\n"),
        ("view/one.go", FIRST),
        (
            "view/one_test.go",
            "package view\nfunc TestLine() { displayText(\"x\") }\n",
        ),
        (
            "other/private.go",
            &FIRST.replace("package view", "package other"),
        ),
        (
            "view/unrelated.go",
            "package view\nimport \"strings\"\nfunc fields(s string) []string {return strings.Fields(s)}",
        ),
        (
            "view/shadow.go",
            "package view\nfunc shadow(strings Other, s string) string {return strings.Fields(cleaner.Safe(s, false))}",
        ),
    ]);
    let before = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--path",
            "view/card.go",
            "--uses",
            "strings.Fields",
            "--uses",
            "cleaner.Safe",
            "--no-tests",
        ],
    );
    assert_eq!(before["total"], 1, "{before}");
    let c = &before["groups"][0]["candidate"];
    assert_eq!(c["symbol"], "displayText");
    assert_eq!(c["signature"], "func displayText(s string) string");
    assert_eq!(c["test"]["line"], 2);
    assert_eq!(c["use_line"], 5);
    assert_eq!(c["typed"], true);
    assert_eq!(before["inaccessible"], 1);
    let look = json(dir.path(), &["similar", "--reuse", "--path", "view"]);
    assert_eq!(look["total"], 0, "{look}");
    let bad = cli(dir.path())
        .args(["similar", "--uses", "strings.Fields"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn four_short_functions_and_a_closure_share_one_implementation_not_ten_pairs() {
    let dir = project(&[
        ("view/root.go", FIRST),
        (
            "view/test_test.go",
            "package view\nfunc TestText(){ displayText(\"hello\") }",
        ),
        ("view/card.go", &FIRST.replace("displayText", "cardText")),
        (
            "view/more.go",
            &FIRST
                .replace("displayText", "chartText")
                .replace("(s string)", "(raw string)")
                .replace("Safe(s,", "Safe(raw,"),
        ),
        (
            "view/alias.go",
            &FIRST
                .replace("displayText", "statusText")
                .replace("import \"strings\"", "import str \"strings\"")
                .replace("strings.", "str."),
        ),
        (
            "view/local.go",
            r#"package view
import "strings"
import "example.org/text/cleaner"
func draw() {
    clean := func(s string) string { return strings.Join(strings.Fields(cleaner.Safe(s, false)), " ") }
    println(clean("hello"))
}
"#,
        ),
        (
            "view/delimiter.go",
            &FIRST
                .replace("displayText", "dash")
                .replace("\" \"", "\"-\""),
        ),
        (
            "view/different.go",
            &FIRST
                .replace("displayText", "different")
                .replace("text/cleaner", "other/cleaner"),
        ),
        (
            "view/bool.go",
            &FIRST
                .replace("displayText", "allow")
                .replace("false", "true"),
        ),
        (
            "view/effect.go",
            &FIRST
                .replace("displayText", "logIt")
                .replace("return strings", "println(s); return strings"),
        ),
        (
            "view/getter.go",
            "package view\nfunc first(v View) string { return v.Text }\nfunc second(v View) string { return v.Text }\n",
        ),
        (
            "view/mapping.go",
            "package view\nfunc color(x Color) string {switch x {case Red:return \"red\"};return \"\"}\nfunc topic(x Topic) string {switch x {case New:return \"new\"};return \"\"}\n",
        ),
    ]);
    let args = ["similar", "--reuse", "--path", "view", "--no-tests"];
    let report = json(dir.path(), &args);
    assert_eq!(report["total"], 1, "{report}");
    let group = &report["groups"][0];
    assert_eq!(group["candidate"]["symbol"], "displayText", "{group}");
    let also = group["also"].as_array().unwrap();
    assert_eq!(also.len(), 4, "{group}");
    assert!(
        also.iter()
            .any(|a| a["local"] == true && a["symbol"] == "clean"),
        "{group}"
    );
    assert_eq!(json(dir.path(), &args), report);
    // Choosing one file does not hide other copies of its implementation.
    let one = json(
        dir.path(),
        &["similar", "--reuse", "--path", "view/card.go"],
    );
    assert_eq!(one["total"], 1, "{one}");
    let group = &one["groups"][0];
    assert_eq!(group["candidate"]["symbol"], "displayText");
    let copies: Vec<_> = group["also"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["symbol"].as_str().unwrap())
        .collect();
    assert_eq!(copies.len(), 3, "{one}");
    for name in ["cardText", "chartText", "statusText"] {
        assert!(copies.contains(&name), "{one}");
    }
    let raw = json(
        dir.path(),
        &["similar", "--path", "view/card.go", "--no-tests"],
    );
    assert!(raw.as_array().unwrap().is_empty(), "{raw}");
    let md = run(dir.path(), &args);
    assert!(
        md.contains("local closure") && md.contains("TestText"),
        "{md}"
    );
}

#[test]
fn expand_the_raw_pair_list_without_changing_the_json_limit() {
    let dir = project(&[
        ("view/one.go", FIRST),
        ("view/two.go", &FIRST.replace("displayText", "cardText")),
        ("view/three.go", &FIRST.replace("displayText", "chartText")),
    ]);
    let args = ["similar", "--path", "view", "--min-nodes", "4"];
    let capped = [&args[..], &["--limit=1"]].concat();
    let all = [&args[..], &["--limit", "0"]].concat();
    let md = run(dir.path(), &capped);
    assert!(
        md.contains("Showing 1 of 3 pairs.")
            && md.contains("similar --path view --min-nodes 4 --limit 0"),
        "{md}"
    );
    assert!(!run(dir.path(), &all).contains("Expand:"));
    let complete = json(dir.path(), &all);
    assert_eq!(complete.as_array().unwrap().len(), 3, "{complete}");
    assert_eq!(json(dir.path(), &capped), serde_json::json!([complete[0]]));
}

#[test]
fn read_a_complete_prospective_file_without_changing_the_cache_or_checkout() {
    let dir = project(&[("view/root.go", FIRST), ("view/draft.go", "package view\n")]);
    let mut proc = cli(dir.path())
        .args(["similar", "--reuse", "--draft", "view/draft.go"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    proc.stdin
        .take()
        .unwrap()
        .write_all(FIRST.replace("displayText", "draftText").as_bytes())
        .unwrap();
    let out = proc.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("displayText") && text.contains("draftText"),
        "{text}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("view/draft.go")).unwrap(),
        "package view\n"
    );
    assert_eq!(json(dir.path(), &["similar", "--reuse"])["total"], 0);
}

#[test]
fn expand_the_same_draft_to_see_all_skipped_and_incomplete_inputs() {
    let dir = project(&[
        ("go.mod", "invalid manifest\n"),
        ("view/root.go", FIRST),
        ("broken.go", "package other\nfunc broken(x int y\n"),
        ("proposal", &FIRST.replace("displayText", "draftText")),
    ]);
    let root = dir.path();
    for path in ["a.go", "b.go"] {
        fs::write(root.join(path), [0xff, 0]).unwrap();
    }
    let draft = |limit: &str| {
        let result = cli(root)
            .args([
                "similar",
                "--reuse",
                "--draft",
                "view/new.go",
                "--limit",
                limit,
            ])
            .stdin(fs::File::open(root.join("proposal")).unwrap())
            .output()
            .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    };
    let brief = draft("1");
    assert!(
        brief.contains("draftText") && brief.contains("Partial"),
        "{brief}"
    );
    assert!(
        brief.contains("a.go") && brief.contains("broken.go"),
        "{brief}"
    );
    assert!(
        !brief.contains("b.go") && !brief.contains("go.mod"),
        "{brief}"
    );
    assert!(
        brief.contains("Expand: ")
            && brief.contains("--draft view/new.go --limit 0")
            && brief.contains("stdin"),
        "{brief}"
    );
    let full = draft("0");
    for path in ["a.go", "b.go", "broken.go", "go.mod"] {
        assert!(full.contains(path), "{full}");
    }
    assert!(!full.contains("Expand: "), "{full}");
}

#[test]
fn wider_paths_cannot_grant_private_access_to_a_draft() {
    let dir = project(&[
        ("view/root.go", FIRST),
        ("elsewhere/base.go", "package elsewhere\n"),
        (
            "proposal",
            &FIRST
                .replace("package view", "package elsewhere")
                .replace("displayText", "elsewhereText"),
        ),
    ]);
    let result = cli(dir.path())
        .args([
            "similar",
            "--reuse",
            "--draft",
            "elsewhere/new.go",
            "--path",
            "elsewhere",
            "view",
        ])
        .stdin(fs::File::open(dir.path().join("proposal")).unwrap())
        .output()
        .unwrap();
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(!text.contains("displayText"), "{text}");
    assert!(text.contains("access boundary: 1"), "{text}");
}

#[test]
fn script_destinations_can_import_modules_but_not_instance_members() {
    let dir = project(&[
        (
            "lib.ts",
            "export function tidy(s: string): string {return s.trim().toLowerCase();}",
        ),
        ("util.js", "export function cut(s) {return s.trim();}"),
        (
            "more.svelte",
            r#"<script module lang="ts">
export function display(s: string): string {return s.trim().toUpperCase();}
</script>
<script lang="ts">
export function focus(s: string): string {return s.trim();}
</script>"#,
        ),
        (
            "view.svelte",
            r#"<script lang="ts">
function normalize(t: string): string {return t.trim().toLowerCase();}
</script>"#,
        ),
    ]);
    let root = dir.path();
    let lookup = json(
        root,
        &[
            "similar",
            "--reuse",
            "--path",
            "new.svelte",
            "--uses",
            "trim",
        ],
    );
    let symbols: Vec<_> = lookup["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["candidate"]["symbol"].as_str().unwrap())
        .collect();
    assert_eq!(symbols, ["tidy", "display", "cut"], "{lookup}");
    assert_eq!(lookup["inaccessible"], 2);
    let imports = |path| {
        json(
            root,
            &[
                "similar", "--reuse", "--path", path, "--uses", "trim", "--lang", "ts",
            ],
        )
    };
    assert_eq!(
        imports("*.svelte")["groups"][0]["candidate"]["symbol"],
        "tidy"
    );
    assert_eq!(imports("missing/*")["total"], 0);
    let grouped = json(root, &["similar", "--reuse", "--path", "view.svelte"]);
    assert_eq!(grouped["total"], 1, "{grouped}");
    let members = grouped["groups"][0].to_string();
    assert!(
        members.contains("tidy") && members.contains("normalize"),
        "{members}"
    );
}

#[test]
fn multiline_exported_arrows_are_callable_but_not_their_local_bindings() {
    let dir = project(&[
        (
            "api.ts",
            "export const tidy =\n    (s: string): string => s.trim().toLowerCase();",
        ),
        (
            "other.ts",
            "export function container() {\n const inner =\n    (s: string): string => s.trim().toLowerCase();\n return inner; }",
        ),
        (
            "view.ts",
            "export const clean = (s: string): string => s.trim().toLowerCase();",
        ),
    ]);
    let root = dir.path();
    let lookup = json(
        root,
        &["similar", "--reuse", "--path", "new.ts", "--uses", "trim"],
    );
    let comparison = json(root, &["similar", "--reuse", "--path", "view.ts"]);
    for report in [lookup, comparison] {
        assert_eq!(report["total"], 1, "{report}");
        let group = &report["groups"][0];
        let also = group["also"].as_array().unwrap();
        assert_eq!(also.len(), 1, "{report}");
        let tidy = [&group["candidate"], &also[0]]
            .into_iter()
            .find(|item| item["symbol"] == "tidy")
            .unwrap();
        assert_eq!(tidy["line"], 1);
        assert_eq!(tidy["use_line"], 2);
        assert_eq!(tidy["local"], false);
    }
}

#[test]
fn svelte_differences_are_in_original_source_coordinates() {
    let dir = project(&[(
        "shifted.svelte",
        r#"<p>課中 新課中 新課中 新課中 新課中 新課中 新課中 新課中 新課中 新課中 新課中 新課中 新</p>
<script lang="ts">
function one(value: string): string {
    const first = value.trim();
    if(first === "") return "";
    return first.trim().toLowerCase() + value;
}
function two(value: string): string {
    const first = value.trim();
    if(first === "") return "";
    return value + first.trim().toLowerCase();
}
</script>"#,
    )]);
    let report = json(dir.path(), &["similar", "--reuse"]);
    let peer = &report["groups"][0]["also"][0];
    assert_eq!(peer["symbol"], "two", "{report}");
    assert_eq!(peer["difference"][0]["line"], 6);
    assert_eq!(peer["difference"][1]["line"], 11);
    assert_eq!(
        peer["difference"][0]["text"],
        "return first.trim().toLowerCase() + value;"
    );
    assert_eq!(
        peer["difference"][1]["text"],
        "return value + first.trim().toLowerCase();"
    );
}

#[test]
fn retain_type_and_access_evidence_outside_the_destination() {
    let dir = project(&[
        (
            "src/clean.ts",
            "import {sanitize as strip} from './safe';\nexport function normalize(text: string): string {return strip(text).trim();}\n",
        ),
        (
            "src/safe.ts",
            "export function sanitize(s: string): string {return s.replace('!', '');}",
        ),
        (
            "src/other.ts",
            "import {sanitize} from './safe';\nfunction inaccessible(text: string) {return sanitize(text).trim();}",
        ),
        ("src/view.ts", "export const page = 'view';"),
    ]);
    let json = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--path",
            "src/view.ts",
            "--uses",
            "sanitize",
        ],
    );
    assert_eq!(json["total"], 1, "{json}");
    assert_eq!(json["groups"][0]["candidate"]["symbol"], "normalize");
    assert!(
        json["groups"][0]["candidate"]["access"]
            .as_str()
            .unwrap()
            .contains("import")
    );
}

#[test]
fn respect_rust_module_scope_and_resolve_named_method_uses() {
    let dir = project(&[
        ("src/lib.rs", "mod other;\nmod tools;\n"),
        ("src/other.rs", "mod sub;\n"),
        (
            "src/other/sub.rs",
            "pub(super) fn hidden(s: &str) -> bool { s.is_empty() }\n",
        ),
        (
            "src/tools.rs",
            "mod nested;\nfn local(s: &str) -> bool { s.is_empty() }\n",
        ),
        (
            "src/tools/nested.rs",
            "struct Pool { count: u8 }\nimpl Pool { fn free(&self) -> bool {self.count == 0} }\n",
        ),
    ]);
    let lookup = |q: &str| {
        json(
            dir.path(),
            &[
                "similar",
                "--reuse",
                "--path",
                "src/tools/nested.rs",
                "--uses",
                q,
            ],
        )
    };
    let local = lookup("is_empty");
    assert_eq!(local["total"], 1, "{local}");
    assert_eq!(local["groups"][0]["candidate"]["symbol"], "local");
    assert_eq!(local["inaccessible"], 1);
    let method = lookup("count");
    assert_eq!(
        method["groups"][0]["candidate"]["method"], "Pool::free",
        "{method}"
    );
    assert_eq!(method["groups"][0]["candidate"]["symbol"], "free");
}

#[test]
fn exported_does_not_override_a_go_import_cycle() {
    let dir = project(&[
        ("go.mod", "module example.org/app\n"),
        ("view/cards.go", "package view\nconst Tag = 1\n"),
        (
            "layout/bridge.go",
            "package layout\nimport \"example.org/app/view\"\nconst ID = view.Tag\n",
        ),
        (
            "draw/imports.go",
            "package draw\nimport _ \"example.org/app/layout\"\n",
        ),
        (
            "draw/helpers.go",
            &FIRST
                .replace("package view", "package draw")
                .replace("displayText", "DisplayText"),
        ),
        (
            "shared/helpers.go",
            &FIRST
                .replace("package view", "package shared")
                .replace("displayText", "SharedText"),
        ),
    ]);
    let result = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--uses",
            "strings.Fields",
            "--path",
            "view",
        ],
    );
    assert_eq!(result["total"], 1, "{result}");
    assert_eq!(result["groups"][0]["candidate"]["symbol"], "SharedText");
    assert_eq!(result["inaccessible"], 1);
}

#[test]
fn qualified_types_match_but_wrappers_for_different_functions_do_not() {
    let dir = project(&[
        (
            "src/lib.rs",
            "mod scalar; mod vector;\npub(crate) fn record(h: &mut logs::Sink, key: &str) { h.write(key.as_bytes()); }\n",
        ),
        (
            "src/scalar.rs",
            "fn inner(x: i32) -> i32 { x + 1 }\npub fn convert(v: i32) -> i32 { inner(v) }\n",
        ),
        (
            "src/vector.rs",
            "fn inner(x: i32) -> i32 { x * 2 }\npub fn convert(v: i32) -> i32 { inner(v) }\n",
        ),
    ]);
    let named = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--path",
            "src/scalar.rs",
            "--uses",
            "logs::Sink",
        ],
    );
    assert_eq!(named["total"], 1, "{named}");
    assert_eq!(named["groups"][0]["candidate"]["symbol"], "record");
    let wrappers = json(dir.path(), &["similar", "--reuse", "--path", "src"]);
    assert_eq!(wrappers["total"], 0, "{wrappers}");
}

#[test]
fn same_named_types_are_distinct_unless_the_helpers_share_the_binding() {
    let dir = project(&[
        ("go.mod", "module example.org/example\n"),
        (
            "one/type.go",
            "package one\ntype Record struct { Name string }",
        ),
        (
            "two/type.go",
            "package two\ntype Record struct { Name string }",
        ),
        (
            "one/a.go",
            r#"package one
import "strings"
func First(v Record) string { return strings.TrimSpace(v.Name) }"#,
        ),
        (
            "one/b.go",
            r#"package one
import "strings"
func Companion(r Record) string { return strings.TrimSpace(r.Name) }"#,
        ),
        (
            "two/c.go",
            r#"package two
import "strings"
func Unrelated(r Record) string { return strings.TrimSpace(r.Name) }"#,
        ),
        ("src/lib.rs", "pub mod one; pub mod two;"),
        (
            "src/one.rs",
            r#"pub struct Request { pub name: String }
pub fn first(v: &Request) -> String { v.name.trim().to_lowercase() }
pub fn companion(r: &Request) -> String { r.name.trim().to_lowercase() }"#,
        ),
        (
            "src/two.rs",
            r#"pub struct Request { pub name: String }
pub fn unrelated(r: &Request) -> String { r.name.trim().to_lowercase() }"#,
        ),
        (
            "web/a.ts",
            r#"export class Input { constructor(readonly name: string) {} }
export function first(v: Input): string { return v.name.trim().toLowerCase(); }
export function companion(r: Input): string { return r.name.trim().toLowerCase(); }"#,
        ),
        (
            "web/b.ts",
            r#"export class Input { constructor(readonly name: string) {} }
export function unrelated(r: Input): string { return r.name.trim().toLowerCase(); }"#,
        ),
    ]);
    for scope in ["one", "src", "web"] {
        let report = json(dir.path(), &["similar", "--reuse", "--path", scope]);
        assert_eq!(report["total"], 1, "{scope}: {report}");
        let group = &report["groups"][0];
        assert_eq!(group["candidate"]["typed"], true);
        assert_eq!(
            group["also"].as_array().unwrap().len(),
            1,
            "{scope}: {group}"
        );
        assert!(
            group.to_string().to_lowercase().contains("companion"),
            "{group}"
        );
        assert!(
            !group.to_string().to_lowercase().contains("unrelated"),
            "{group}"
        );
    }
}

#[test]
fn unknown_nominal_types_cannot_grant_a_match_across_modules() {
    let dir = project(&[
        ("src/lib.rs", "mod one; mod two;"),
        (
            "src/one.rs",
            r#"fn first(v: &Unknown) -> String { v.name.trim().to_lowercase() }
fn companion(v: &Unknown) -> String { v.name.trim().to_lowercase() }"#,
        ),
        (
            "src/two.rs",
            "fn unrelated(v: &Unknown) -> String { v.name.trim().to_lowercase() }",
        ),
    ]);
    let report = json(dir.path(), &["similar", "--reuse", "--path", "src"]);
    assert_eq!(report["total"], 1, "{report}");
    let group = &report["groups"][0];
    assert_eq!(group["candidate"]["typed"], false, "{group}");
    assert_eq!(group["also"].as_array().unwrap().len(), 1, "{group}");
    assert!(group["basis"].as_str().unwrap().contains("incomplete"));
}

#[test]
fn do_not_merge_a_chain_of_large_structural_neighbours() {
    let dir = project(&[(
        "view/root.go",
        r#"package view
import "strings"
func normalize(value string) string {
    first := strings.TrimSpace(value)
    if first == "" { return "" }
    return strings.ToLower(strings.TrimSpace(first))
}
func other(value string) string {
    first := strings.TrimSpace(value)
    if first == "" { return "" }
    return strings.ToLower(strings.TrimSpace(value))
}
func preserve(value string) string {
    first := strings.TrimSpace(value)
    if first == "" { return "" }
    return strings.ToUpper(strings.TrimSpace(value))
}
"#,
    )]);
    let report = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--path",
            "view",
            "--min-similarity",
            "0.6",
        ],
    );
    assert_eq!(report["total"], 1, "{report}");
    assert_eq!(report["groups"][0]["also"].as_array().unwrap().len(), 1);
    let peer = &report["groups"][0]["also"][0];
    assert!(peer["similarity"].is_number());
    assert_eq!(peer["symbol"], "other");
    assert_eq!(peer["difference"][0]["line"], 6);
    assert_eq!(peer["difference"][1]["line"], 11);
    assert!(
        report["groups"][0]["basis"]
            .as_str()
            .unwrap()
            .contains("differs")
    );
}

#[test]
fn qualified_operations_follow_the_member_path_across_lines() {
    let dir = project(&[
        (
            "lib.rs",
            r#"fn remember(ctx: &mut Context, word: String) {
    ctx.words
        .insert(word);
}
fn unrelated(ctx: &mut Context, word: String) {
    ctx.words.remove(&word);
    ctx.other.insert(word);
}
fn computed(ctx: &mut Context, word: String) { ctx.words().insert(word); }
"#,
        ),
        (
            "view.go",
            r#"package view
import text "strings"
func words(s string) []string {
    return text.
        Fields(s)
}
func shadow(text Cleaner, s string) []string { return text.Fields(s) }
"#,
        ),
        (
            "view.ts",
            "export function store(ctx: Index, name: string) {\n  ctx.words /* current */\n    .add(name);\n}",
        ),
    ]);
    for (file, operation, helper, line) in [
        ("lib.rs", "words.insert", "remember", 3),
        ("lib.rs", "ctx.words.insert", "remember", 3),
        ("view.go", "strings.Fields", "words", 5),
        ("view.go", "text.Fields", "words", 5),
        ("view.ts", "ctx.words.add", "store", 3),
    ] {
        let report = json(
            dir.path(),
            &["similar", "--reuse", "--path", file, "--uses", operation],
        );
        assert_eq!(report["total"], 1, "{operation}: {report}");
        let first = &report["groups"][0]["candidate"];
        assert_eq!(first["symbol"], helper, "{report}");
        assert_eq!(first["use_line"], line, "{report}");
    }
}

#[test]
fn multiline_member_uses_point_at_the_operation_not_the_receiver() {
    let dir = project(&[
        (
            "lib.rs",
            "fn find(input: &[u8]) -> usize {\n    input\n        .partition_point(|n| *n < 4)\n}\n",
        ),
        (
            "stream.ts",
            "export function ready(names: string[]): boolean {\n  return names\n    .some(n => n.length > 0);\n}",
        ),
    ]);
    for (file, operation) in [("lib.rs", "partition_point"), ("stream.ts", "some")] {
        let report = json(
            dir.path(),
            &["similar", "--reuse", "--path", file, "--uses", operation],
        );
        assert_eq!(report["total"], 1, "{report}");
        let first = &report["groups"][0]["candidate"];
        assert_eq!(first["use_line"], 3);
        assert!(
            first["snippet"].as_str().unwrap().contains(operation),
            "{report}"
        );
    }
}

#[test]
fn a_test_destination_can_reuse_support_but_not_an_unrelated_test_binary() {
    let dir = project(&[
        ("Cargo.toml", "[package]\nname = 'demo'\nversion='0.1.0'"),
        ("src/lib.rs", "pub struct Demo;"),
        (
            "tests/api.rs",
            r#"mod common;
fn setup() { isolated("env"); }
#[test]
fn check() { isolated("fixture"); setup(); }"#,
        ),
        (
            "tests/common/mod.rs",
            r#"pub fn checkout() { isolated("git"); }"#,
        ),
        (
            "tests/different.rs",
            r#"pub fn elsewhere() { isolated("other"); }"#,
        ),
    ]);
    let search = |file| {
        json(
            dir.path(),
            &["similar", "--reuse", "--uses", "isolated", "--path", file],
        )
    };
    let report = search("tests/api.rs");
    assert_eq!(report["total"], 2, "{report}");
    let mut helpers = report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            let c = &g["candidate"];
            assert_eq!(c["test_only"], true, "{report}");
            c["symbol"].as_str().unwrap()
        })
        .collect::<Vec<_>>();
    helpers.sort_unstable();
    assert_eq!(helpers, vec!["checkout", "setup"]);
    assert_eq!(search("src/lib.rs")["total"], 0);
    let md = run(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--uses",
            "isolated",
            "--path",
            "tests/api.rs",
        ],
    );
    assert!(md.contains("test-only"), "{md}");
    let disabled = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--uses",
            "isolated",
            "--path",
            "tests",
            "--no-tests",
        ],
    );
    assert_eq!(disabled["total"], 0, "{disabled}");
}

#[test]
fn exclude_rust_dependents_and_executable_helpers_but_keep_a_library_with_a_dev_edge() {
    let dir = project(&[
        (
            "Cargo.toml",
            "[workspace]\n[workspace.dependencies]\ncore_api = { path = 'core' }",
        ),
        ("core/Cargo.toml", "[package]\nname='core_api'"),
        ("core/src/lib.rs", "pub struct Input;"),
        ("core/src/main.rs", "pub fn binary_only() {load(0);}"),
        (
            "tools/Cargo.toml",
            "[package]\nname='tools'\n[dependencies]\ncore_api.workspace = true",
        ),
        ("tools/src/lib.rs", "pub fn downstream() {load(1);}"),
        (
            "bridge/Cargo.toml",
            "[package]\nname='edge'\n[dependencies]\nrenamed={ package='tools', path='../tools' }",
        ),
        ("bridge/src/lib.rs", "pub fn transitive() {load(2);}"),
        (
            "config/Cargo.toml",
            "[package]\nname='config'\n[dev-dependencies]\ncore_api={ path='../core' }",
        ),
        ("config/src/lib.rs", "pub fn available() {load(3);}"),
    ]);
    for path in ["core/src/lib.rs", "core/src/new.rs"] {
        let report = json(
            dir.path(),
            &["similar", "--reuse", "--uses", "load", "--path", path],
        );
        assert_eq!(report["total"], 1, "{report}");
        assert_eq!(report["inaccessible"], 3, "{report}");
        assert_eq!(report["groups"][0]["candidate"]["symbol"], "available");
    }
}

#[test]
fn rust_visibility_includes_the_receiver_and_the_path_to_its_module() {
    let dir = project(&[
        ("Cargo.toml", "[package]\nname='demo'\nversion='0.1.0'"),
        ("src/main.rs", "fn main() {}"),
        (
            "src/lib.rs",
            "pub mod view;\nmod storage;\npub use storage::{Format as Style, encode};\npub(crate) use storage::write;",
        ),
        (
            "src/view.rs",
            "#[path=\"detail.rs\"] mod nested;\npub mod api;",
        ),
        ("src/detail.rs", "pub fn inner() { render(1); }"),
        (
            "src/view/api.rs",
            r#"pub(super) struct Input;
impl Input { pub fn open() { render(2); } }
pub(crate) struct Local;
impl Local { pub fn save() { render(3); } }
pub struct Page;
impl Page { pub fn show() { render(4); } }
struct Secret;
impl Secret { pub fn reveal() { render(5); } }
mod internal { pub fn debug() { render(6); } }"#,
        ),
        (
            "src/storage.rs",
            r#"pub struct Format;
impl Format { pub fn apply() { render(7); } }
pub fn encode() { render(8); }
pub fn write() { render(9); }
pub fn hidden() { render(10); }"#,
        ),
    ]);
    let search = |file| {
        let report = json(
            dir.path(),
            &[
                "similar", "--reuse", "--uses", "render", "--limit", "0", "--path", file,
            ],
        );
        let mut names = report["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["candidate"]["symbol"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    };
    assert_eq!(search("src/main.rs"), ["apply", "encode", "show"]);
    assert_eq!(
        search("src/lib.rs"),
        ["apply", "encode", "hidden", "save", "show", "write"]
    );
    assert_eq!(
        search("src/view.rs"),
        [
            "apply", "encode", "hidden", "inner", "open", "save", "show", "write"
        ]
    );
}

#[test]
fn rust_visibility_follows_the_restriction_path_not_its_formatting() {
    let dir = project(&[
        ("Cargo.toml", "[package]\nname='demo'\nversion='1.0.0'"),
        ("src/lib.rs", "mod view; mod storage;"),
        ("src/view.rs", "pub struct Target;"),
        (
            "src/storage.rs",
            r#"pub(in
    crate) mod data {
    pub(in /* boundary */ crate) struct Item;
    impl Item {
        pub(in
            crate) fn allowed() { paint(1); }
        pub(in crate :: storage) fn hidden() { paint(2); }
    }
    pub(in crate) fn local() { paint(3); }
    pub(self) fn private() { paint(4); }
}
"#,
        ),
    ]);
    let result = json(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--path",
            "src/view.rs",
            "--uses",
            "paint",
        ],
    );
    let mut names: Vec<_> = result["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["candidate"]["symbol"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["allowed", "local"], "{result}");
}

#[test]
fn external_modules_keep_inline_ancestors_even_with_a_directory_override() {
    for (attrs, folder) in [("", "core"), (r#"#[path="detail"]"#, "detail")] {
        let dir = project(&[
            ("Cargo.toml", "[package]\nname='scope'\nversion='0.1.0'"),
            (
                "src/lib.rs",
                &format!(
                    r#"pub mod outside;
{attrs} pub mod core {{
    pub mod data;
    pub mod view;
    fn core_only() {{ super::draw(1); }}
}}
fn draw(_: usize) {{}}"#
                ),
            ),
            ("src/outside.rs", "pub fn run() {}"),
            (&format!("src/{folder}/view.rs"), "pub fn run() {}"),
            (
                &format!("src/{folder}/data.rs"),
                r#"pub(super) fn inside() { crate::draw(2); }
pub fn open() { crate::draw(3); }
pub(in crate::core) fn limited() { crate::draw(4); }"#,
            ),
        ]);
        let search = |file: &str| {
            json(
                dir.path(),
                &["similar", "--reuse", "--uses", "draw", "--path", file],
            )
        };
        let outside = search("src/outside.rs");
        assert_eq!(outside["total"], 1, "{attrs}: {outside}");
        assert_eq!(outside["groups"][0]["candidate"]["symbol"], "open");
        let inside = search(&format!("src/{folder}/view.rs"));
        assert_eq!(inside["total"], 4, "{attrs}: {inside}");
    }
}

#[test]
fn rust_operation_aliases_follow_the_helper_module_and_build_context() {
    let dir = project(&[(
        "src/lib.rs",
        r#"mod tools {
    pub fn live(v: &str) -> String { v.to_string() }
    pub fn debug(v: &str) -> String { v.to_string() }
    pub fn nested(v: &str) -> String { v.to_string() }
}
mod child {
    use super::tools::{nested as clean, live as regular};
    pub fn again(x: &str) -> String { regular(x) }
    pub fn summary(v: &str) -> String { clean(v) }
}
#[cfg(not(test))]
use tools::live as clean;
#[cfg(test)]
use tools::debug as clean;
pub fn raw(v: &str) -> String { clean(v) }
"#,
    )]);
    let lookup = |op: &str| {
        json(
            dir.path(),
            &["similar", "--reuse", "--path", "src/lib.rs", "--uses", op],
        )
    };
    let live = lookup("live");
    assert_eq!(live["total"], 1, "{live}");
    let group = &live["groups"][0];
    assert_eq!(group["also"].as_array().unwrap().len(), 1, "{group}");
    assert!(group.to_string().contains("raw") && group.to_string().contains("again"));
    let nested = lookup("nested");
    assert_eq!(nested["total"], 1, "{nested}");
    assert_eq!(nested["groups"][0]["candidate"]["symbol"], "summary");
    assert_eq!(lookup("debug")["total"], 0);
}

#[test]
fn a_production_binding_cannot_lend_eligibility_to_a_test_only_reexport() {
    let dir = project(&[
        ("Cargo.toml", "[package]\nname='example'\nversion='0.1.0'"),
        ("src/main.rs", "fn main() {}"),
        ("tests/cli.rs", "#[test] fn check() {}"),
        (
            "src/lib.rs",
            r#"mod hidden;
mod exported { pub fn preview() { super::draw(4); } }
pub use exported::*;
pub(crate) use hidden::store as local_store;
#[cfg(test)] pub use hidden::store as external_store;
#[cfg(test)] pub mod tests { pub use crate::hidden::write; }
pub use hidden::read as external_read;
fn draw(_: usize) {}"#,
        ),
        (
            "src/hidden.rs",
            r#"pub fn store() { crate::draw(1); }
pub fn read() { crate::draw(2); }
pub fn write() { crate::draw(3); }"#,
        ),
    ]);
    for file in ["src/main.rs", "tests/cli.rs"] {
        let result = json(
            dir.path(),
            &["similar", "--reuse", "--uses", "draw", "--path", file],
        );
        assert_eq!(result["total"], 2, "{file}: {result}");
        assert_eq!(result["inaccessible"], 2);
        let names = result["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["candidate"]["symbol"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(
            names.contains(&"preview") && names.contains(&"read"),
            "{names:?}"
        );
    }
}

#[test]
fn rust_destination_before_the_file_exists_distinguishes_declared_and_inferred_parents() {
    let dir = project(&[
        ("Cargo.toml", "[package]\nname='demo'\nversion='0.1.0'"),
        ("src/main.rs", "fn main() {}"),
        ("src/lib.rs", "mod view;\nfn root_only() { paint(1); }"),
        (
            "src/view.rs",
            "#[path=\"alternate.rs\"] mod declared;\nfn private() { paint(2); }",
        ),
    ]);
    let search = |file| {
        json(
            dir.path(),
            &["similar", "--reuse", "--uses", "paint", "--path", file],
        )
    };
    let declared = search("src/alternate.rs");
    assert_eq!(declared["total"], 2, "{declared}");
    assert!(declared["unlinked_module"].is_null());
    let inferred = search("src/view/details.rs");
    assert_eq!(inferred["total"], 2, "{inferred}");
    assert_eq!(inferred["unlinked_module"]["parent"], "src/view.rs");
    let draft = cli(dir.path())
        .args([
            "similar",
            "--reuse",
            "--uses",
            "paint",
            "--format",
            "json",
            "--draft",
            "src/view/details.rs",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(draft.status.success(), "{draft:?}");
    let proposed: serde_json::Value = serde_json::from_slice(&draft.stdout).unwrap();
    assert_eq!(proposed["unlinked_module"], inferred["unlinked_module"]);
    assert_eq!(proposed["groups"], inferred["groups"]);
    let md = run(
        dir.path(),
        &[
            "similar",
            "--reuse",
            "--uses",
            "paint",
            "--path",
            "src/view/details.rs",
        ],
    );
    assert!(
        md.contains("Inferred") && md.contains("src/view.rs") && md.contains("src/view/details.rs"),
        "{md}"
    );
    let unknown = search("src/new.rs");
    assert_eq!(unknown["total"], 0, "{unknown}");
    assert_eq!(unknown["unlinked_module"]["file"], "src/new.rs");
    assert!(unknown["unlinked_module"]["parent"].is_null());
}

#[test]
fn named_nested_functions_are_not_file_scope_operations() {
    let dir = project(&[
        (
            "lib.rs",
            "pub fn page(s:&str)->&str {\n fn inner(s:&str)->&str { s.trim() }\n inner(s) }\n",
        ),
        (
            "page.ts",
            "export function page(s:string) {\n function inner(s:string){return s.trim()}\n return inner(s);\n}\n",
        ),
    ]);
    for file in ["lib.rs", "page.ts"] {
        let r = json(
            dir.path(),
            &["similar", "--reuse", "--path", file, "--uses", "trim"],
        );
        assert_eq!(r["total"], 0, "{r}");
    }
}

#[test]
fn inline_operations_belong_to_the_callable_helper_without_leaking_bindings() {
    let dir = project(&[
        (
            "lib.rs",
            r#"pub fn ready(
    names: &[&str],
) -> bool {
    names.iter().any(|&n| allowed(n))
}
fn unrelated(names: &[fn() -> bool]) -> bool {
    names.iter().any(|&allowed| allowed())
}
fn local() {
    let inspect = |n| allowed(n);
}
fn other(names: &[&str]) -> bool {
    names.iter().any(|&n| blocked(n))
}
fn duplicate(items: &[&str]) -> bool {
    items.iter().any(|&item| allowed(item))
}
"#,
        ),
        (
            "view.ts",
            "export const ready = (names: string[]) => names.some(n => allowed(n));\n\
             export const hidden = (fns: Check[]) => fns.some(allowed => allowed());\n\
             export const later = (names: string[]) => names.some(allowed => allowed()) ||\n\
                 allowed('fallback');\n",
        ),
        (
            "view.go",
            "package view\nimport \"strings\"\n\
             func trim(s string) { each(s, func(n string) { use(strings.Fields(n)) }) }\n\
             func hidden(s string) { each(s, func(strings Cleaner) { use(strings.Fields(s)) }) }\n",
        ),
    ]);
    let lookup = |file: &str, op: &str| {
        json(
            dir.path(),
            &["similar", "--reuse", "--path", file, "--uses", op],
        )
    };
    let r = lookup("lib.rs", "allowed");
    assert_eq!(r["total"], 1, "{r}");
    let candidate = &r["groups"][0]["candidate"];
    assert_eq!(
        candidate["signature"],
        "pub fn ready(names: &[&str]) -> bool"
    );
    assert_eq!(candidate["use_line"], 4);
    let matches = json(dir.path(), &["similar", "--reuse", "--path", "lib.rs"]);
    assert_eq!(matches["total"], 1, "{matches}");
    let group = &matches["groups"][0];
    assert_eq!(group["candidate"]["symbol"], "ready");
    assert_eq!(group["also"].as_array().unwrap().len(), 1, "{group}");
    assert_eq!(group["also"][0]["symbol"], "duplicate");
    let r = lookup("lib.rs", "any");
    assert_eq!(r["total"], 3, "{r}");
    let r = lookup("view.ts", "allowed");
    assert_eq!(r["total"], 2, "{r}");
    assert!(
        r["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| { g["candidate"]["symbol"] == "later" && g["candidate"]["use_line"] == 4 }),
        "{r}"
    );
    let r = lookup("view.go", "strings.Fields");
    assert_eq!(r["total"], 1, "{r}");
    assert_eq!(r["groups"][0]["candidate"]["symbol"], "trim");
}

#[test]
fn interpolated_expressions_report_the_operation_and_preserve_literal_text() {
    let dir = project(&[
        (
            "web/esc.ts",
            r#"export function escapeText(value: string): string { return value.replace("<", ""); }"#,
        ),
        (
            "web/card.ts",
            r#"import { escapeText as safe } from "./esc";
export function formatCard(s: string): string {
    return `Tag: ${safe(s)}`;
}
export function formatLabel(value: string): string {
    return `Tag: ${safe(value)}`;
}
export function headline(s: string): string {
    return `Headline: ${safe(s)}`;
}
export function example(s: string): string {
    return `Note: safe(s)`;
}
export function escaped(s: string): string {
    return `Tag: \${safe(s)}`;
}"#,
        ),
        (
            "ui/demo.svelte",
            r#"<script module lang="ts">
import { escapeText } from "../web/esc";
export function asLabel(word: string) {
    return `Label: ${escapeText(word)}`;
}
</script>"#,
        ),
        (
            "Sources/App/Title.swift",
            r#"func quote(_ text: String) -> String { return text.lowercased() }
func line(_ name: String) -> String { return "Name: \(quote(name))" }
func also(_ person: String) -> String { return "Name: \(quote(person))" }
func doc(_ term: String) -> String { return "Name: quote(term)" }"#,
        ),
        (
            "php/label.php",
            r#"<?php
namespace Test;
class Display {
    public function name(): string { return "click"; }
}
function show(Display $app): string { return "App: {$app->name()}"; }
function title(Display $item): string { return "App: {$item->name()}"; }
function example(Display $item): string { return 'name'; }"#,
        ),
    ]);
    let root = dir.path();
    let lookup =
        |path: &str, op: &str| json(root, &["similar", "--reuse", "--path", path, "--uses", op]);
    let scripts = lookup("web", "escapeText");
    // Two tag helpers share one operation, but headline and Svelte use
    // distinct prefixes. Escaped examples and plain text are not calls.
    assert_eq!(scripts["total"], 3, "{scripts}");
    let users = scripts["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| {
            std::iter::once(&group["candidate"]).chain(group["also"].as_array().unwrap())
        })
        .map(|h| {
            (
                h["symbol"].as_str().unwrap(),
                h["use_line"].as_u64().unwrap(),
            )
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        users,
        [
            ("formatCard", 3),
            ("formatLabel", 6),
            ("headline", 9),
            ("asLabel", 4)
        ]
        .into_iter()
        .collect()
    );
    let matches = json(root, &["similar", "--reuse", "--path", "web"]);
    assert_eq!(matches["total"], 1, "{matches}");
    let group = &matches["groups"][0];
    assert_eq!(group["also"].as_array().unwrap().len(), 1);
    assert!(group.to_string().contains("formatCard") && group.to_string().contains("formatLabel"));
    for (path, op) in [("Sources", "quote"), ("php", "name")] {
        let result = lookup(path, op);
        assert_eq!(result["total"], 1, "{path}: {result}");
        assert_eq!(
            result["groups"][0]["also"].as_array().unwrap().len(),
            1,
            "{path}: {result}"
        );
    }
}

#[test]
fn script_method_access_requires_both_an_export_and_a_visible_member() {
    let dir = project(&[(
        "api.ts",
        r#"
export class Public {
    private hidden(s:string):string {return s.trim();}
    protected shared(s:string):string {return s.trim();}
    #secret(s:string):string {return s.trim();}
    format(s:string):string {return s.trim();}
}
class Hidden {
    internal(s:string):string {return s.trim();}
}
export default function label(s:string):string {return s.trim().toLowerCase();}
"#,
    )]);
    let r = json(
        dir.path(),
        &["similar", "--reuse", "--path", "new.ts", "--uses", "trim"],
    );
    let mut found = Vec::new();
    for group in r["groups"].as_array().unwrap() {
        found.push(group["candidate"]["symbol"].as_str().unwrap());
        assert_eq!(group["also"].as_array().unwrap().len(), 0, "{r}");
    }
    found.sort_unstable();
    assert_eq!(found, ["format", "label"], "{r}");
    let inside = json(
        dir.path(),
        &["similar", "--reuse", "--path", "api.ts", "--uses", "trim"],
    );
    let text = inside.to_string();
    for name in ["hidden", "shared", "#secret"] {
        assert!(!text.contains(name), "{inside}");
    }
    assert!(text.contains("internal"), "{inside}");
}

#[test]
fn go_external_tests_share_a_directory_but_not_private_helpers() {
    let dir = project(&[
        ("go.mod", "module example.org/demo\n"),
        (
            "lib/impl.go",
            "package lib\nimport \"strings\"\nfunc priv(s string)string{return strings.TrimSpace(s)}\nfunc Label(s string)string{return strings.ToLower(strings.TrimSpace(s))}\n",
        ),
        ("lib/impl_test.go", "package lib\n"),
        ("lib/public_test.go", "package lib_test\n"),
    ]);
    let query = |file| {
        json(
            dir.path(),
            &[
                "similar",
                "--reuse",
                "--uses",
                "strings.TrimSpace",
                "--path",
                file,
            ],
        )
    };
    let own = query("lib/impl_test.go");
    assert_eq!(own["total"], 2, "{own}");
    let external = query("lib/public_test.go");
    assert_eq!(external["total"], 1, "{external}");
    let c = &external["groups"][0]["candidate"];
    assert_eq!(c["symbol"], "Label");
    assert!(c["access"].as_str().unwrap().contains("import"));
}

#[test]
fn recipes_and_shell_functions_reuse_commands_not_argument_strings() {
    let dir = project(&[
        (
            "justfile",
            r#"build package:
    cargo build --release -p {{package}}

bundle package:
    cargo build --release -p {{package}}

check package:
    cargo check -p {{package}}

help:
    echo "cargo"
"#,
        ),
        (
            "shared.sh",
            r#"clean() { printf '%s' "$1" | tr -s ' '; }
squeeze() { printf '%s' "$1" | tr -s ' '; }
dashes() { printf '%s' "$1" | tr -s '-'; }
info() { echo "tr"; }
"#,
        ),
    ]);
    let root = dir.path();
    for (path, op, first, last, line) in [
        ("justfile", "cargo", "build", "bundle", 2),
        ("shared.sh", "tr", "clean", "squeeze", 1),
    ] {
        let lookup = json(root, &["similar", "--reuse", "--path", path, "--uses", op]);
        assert_eq!(lookup["total"], 2, "{lookup}");
        assert_eq!(lookup["skipped"].as_array().unwrap().len(), 0);
        let groups = json(root, &["similar", "--reuse", "--path", path]);
        assert_eq!(groups["total"], 1, "{groups}");
        let group = &groups["groups"][0];
        assert_eq!(group["candidate"]["symbol"], first);
        assert_eq!(group["candidate"]["use_line"], line);
        assert_eq!(group["also"][0]["symbol"], last);
        assert_eq!(group["also"].as_array().unwrap().len(), 1);
    }
    let elsewhere = run(
        root,
        &["similar", "--reuse", "--uses", "tr", "--path", "page.sh"],
    );
    assert!(
        elsewhere.contains("clean") && elsewhere.contains("sourc"),
        "{elsewhere}"
    );
}

#[test]
fn php_reuse_matches_parameters_and_checks_receiver_visibility() {
    let dir = project(&[
        (
            "view/Text.php",
            r#"<?php
namespace Card;
function tidy(string $s): string { return strtolower(trim($s)); }
function hiddenValue(string $s): string { return "trim"; }
class Helpers {
    private function hidden(string $value): string { return trim($value); }
    public static function simplify(string $v): string { return strtoupper(trim($v)); }
}
"#,
        ),
        (
            "view/Page.php",
            r#"<?php
namespace Card;
function clean(string $value): string { return strtolower(trim($value)); }
function different(string $value): string { return strtolower(trim($value, "!")); }
"#,
        ),
    ]);
    let root = dir.path();
    let lookup = json(
        root,
        &[
            "similar",
            "--reuse",
            "--path",
            "view/new.php",
            "--uses",
            "trim",
        ],
    );
    assert_eq!(lookup["total"], 3, "{lookup}");
    assert_eq!(lookup["inaccessible"], 1);
    assert!(lookup.to_string().contains("Helpers::simplify"));
    let result = json(root, &["similar", "--reuse", "--path", "view/Page.php"]);
    assert_eq!(result["total"], 1, "{result}");
    let group = &result["groups"][0];
    assert_eq!(group["candidate"]["typed"], true);
    assert_eq!(group["also"].as_array().unwrap().len(), 1);
    assert!(group.to_string().contains("clean") && group.to_string().contains("tidy"));
    assert!(!group.to_string().contains("different"));
}

#[test]
fn swift_reuse_keeps_module_boundaries_and_argument_labels() {
    let dir = project(&[
        (
            "Sources/Card/Text.swift",
            r#"import Foundation
func normalize(_ text: String) -> String {
    return text.lowercased().trimmingCharacters(in: .whitespaces)
}
private func hidden(_ text: String) -> String { return text.lowercased() }
public class Formatter {
    public func convert(word: String) -> String { return String(word.lowercased()) }
}
"#,
        ),
        (
            "Sources/Card/View.swift",
            r#"import Foundation
func expanded(_ name: String) -> String {
    return name.lowercased().trimmingCharacters(in: .whitespaces)
}
func labeled(key: String) -> String {
    return key.lowercased().trimmingCharacters(in: .whitespaces)
}
"#,
        ),
    ]);
    let root = dir.path();
    let lookup = |file| {
        json(
            root,
            &["similar", "--reuse", "--path", file, "--uses", "lowercased"],
        )
    };
    let same = lookup("Sources/Card/New.swift");
    assert_eq!(same["total"], 3, "{same}");
    assert_eq!(same["inaccessible"], 1);
    let other = lookup("Sources/Other/New.swift");
    assert_eq!(other["total"], 1, "{other}");
    assert_eq!(
        other["groups"][0]["candidate"]["method"],
        "Formatter.convert"
    );
    let grouped = json(
        root,
        &["similar", "--reuse", "--path", "Sources/Card/View.swift"],
    );
    assert_eq!(grouped["total"], 1, "{grouped}");
    let group = &grouped["groups"][0];
    assert_eq!(group["candidate"]["typed"], true);
    assert_eq!(group["also"].as_array().unwrap().len(), 1);
    assert!(group.to_string().contains("normalize") && group.to_string().contains("expanded"));
    assert!(!group.to_string().contains("labeled"));
}

#[test]
fn unrelated_destinations_do_not_turn_into_repository_wide_import_suggestions() {
    let dir = project(&[
        (
            "folder.v2/text.ts",
            "export function cut(s: string) { return s.trim(); }",
        ),
        ("guide.md", "# trim\n"),
    ]);
    let base = ["similar", "--reuse", "--uses", "trim"];
    for query in [
        &["--path", "guide.md"][..],
        &["--path", "new.py"],
        &["--path", "new.ts", "--lang", "go"],
        &["--draft", "new.ts", "--lang", "js"],
        &["--cross-lang", "--path", "new.rs"],
    ] {
        let result = cli(dir.path()).args(base).args(query).output().unwrap();
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{query:?}"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("--reuse"),
            "{query:?}"
        );
    }
    let ok = json(dir.path(), &[&base[..], &["--path", "folder.v2"]].concat());
    assert_eq!(ok["groups"][0]["candidate"]["symbol"], "cut", "{ok}");
}

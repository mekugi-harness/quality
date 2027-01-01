#![cfg(unix)]

mod common;

use common::{TempRepo, run_git, write_files};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn fixture(lines: usize) -> TempRepo {
    let repo = TempRepo::new("review");
    let dir = repo.path();
    write_files(
        dir,
        &[
            (".kantei.toml", "[diff]\nmax_shard_bytes = 16384\n"),
            ("one.rs", "pub fn total() -> u32 { 0 }\n"),
            (
                "driver.rs",
                "mod one;\nfn main() { println!(\"{}\", one::total()); }\n",
            ),
        ],
    );
    run_git(dir, &["add", ".kantei.toml", "one.rs", "driver.rs"]);
    run_git(dir, &["commit", "-m", "base"]);
    let body = (0..lines)
        .map(|i| format!("pub const EXPECTED_RESULT_{i}: u32 = {i};\n"))
        .collect::<String>();
    let changed = format!("pub fn total() -> u32 {{ {lines} }}\n{body}");
    write_files(
        dir,
        &[
            ("one.rs", &changed),
            ("two.rs", &body),
            ("one.test.ts", "const TEST_ONLY_EXPECTATION = 7;\n"),
            ("Cargo.lock", "# GENERATED_LOCK_CONTENT\n"),
        ],
    );
    run_git(
        dir,
        &["add", "one.rs", "two.rs", "one.test.ts", "Cargo.lock"],
    );
    run_git(dir, &["commit", "-m", "head"]);

    // Capture the real sidecar envelope, without starting an inference backend.
    write_files(
        dir,
        &[(
            "bun",
            r#"#!/bin/sh
IFS= read -r request
printf '%s\n' "$request" > "$HOME/request-$$"
case "$request" in
  *kantei-approach-a-*) if test -f "$HOME/stage-a"; then cat "$HOME/stage-a"; exit; fi;;
  *kantei-approach-b-*) cat "$HOME/stage-b"; exit;;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#,
        )],
    );
    fs::set_permissions(dir.join("bun"), fs::Permissions::from_mode(0o755)).unwrap();
    repo
}

fn inference(repo: &TempRepo, command: &str, args: &[&str]) -> std::process::Output {
    inference_command(repo, command, args).output().unwrap()
}

fn inference_command(repo: &TempRepo, command: &str, args: &[&str]) -> Command {
    let dir = repo.path();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kantei"));
    cmd.current_dir(dir)
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
        )
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("OPENAI_API_KEY", "fixture-openai-key")
        .env("ANTHROPIC_AUTH_TOKEN", "ambient-token")
        .env("ANTHROPIC_API_KEY", "ambient-key")
        .args([
            command,
            "--head",
            "HEAD",
            "--base-url",
            "http://127.0.0.1:1",
        ]);
    if !args.contains(&"--base") && !args.contains(&"--rereview") {
        cmd.args(["--base", "HEAD^"]);
    }
    cmd.args(args);
    cmd
}

fn invoke(repo: &TempRepo, args: &[&str]) -> std::process::Output {
    let mut flags = args.to_vec();
    if !args.contains(&"--approach") && !args.contains(&"--decision-log") {
        flags.push("--no-approach");
    }
    inference(repo, "run", &flags)
}

fn review(repo: &TempRepo, args: &[&str], exit: i32) -> Value {
    let out = invoke(repo, args);
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn take_requests(dir: &std::path::Path) -> Vec<Value> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("request-"))
        .map(|entry| {
            let request = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
            fs::remove_file(entry.path()).unwrap();
            request
        })
        .collect()
}

fn approach_packet(request: &Value) -> Value {
    request["user_input"]
        .as_str()
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|obj| obj.get("kagami_boundary_map").is_some())
        .expect("missing Approach context packet")
}

fn proposer_packet(dir: &std::path::Path) -> Value {
    let requests = take_requests(dir);
    let request = requests
        .iter()
        .find(|r| {
            r["role_instructions"]
                .as_str()
                .unwrap()
                .contains(include_str!("../prompts/approach-challenger.md"))
        })
        .expect("no proposal request");
    approach_packet(request)
}

fn inferred_json(repo: &TempRepo, command: &str, args: &[&str], exit: i32) -> Value {
    let flags = [args, &["--format", "json"]].concat();
    let out = inference(repo, command, &flags);
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn approach_mode_is_pinned_and_flags_override_the_structural_default() {
    let repo = fixture(5);
    let dir = repo.path();
    let set_mode = |mode: &str| {
        fs::write(
            dir.join(".kantei.toml"),
            format!("[approach]\nmode='{mode}'\n"),
        )
        .unwrap();
        run_git(dir, &["add", ".kantei.toml"]);
    };
    let run = |extra: &[&str]| {
        let args = [&["--staged", "--base", "HEAD^"][..], extra].concat();
        inferred_json(&repo, "run", &args, 0)
    };
    let skipped = run(&[]);
    assert_eq!(skipped["approach_meta"]["status"], "gated_out");
    assert!(
        take_requests(dir)
            .iter()
            .all(|r| !r["cache_key"].as_str().unwrap().contains("approach-a"))
    );

    set_mode("always");
    fs::write(dir.join(".kantei.toml"), "[approach]\nmode = 'off'\n").unwrap();
    assert_eq!(run(&[])["approach_meta"]["status"], "ran");
    assert_eq!(
        run(&["--no-approach"])["approach_meta"]["status"],
        "disabled"
    );
    set_mode("off");
    assert_eq!(run(&[])["approach_meta"]["status"], "disabled");
    assert_eq!(run(&["--approach"])["approach_meta"]["status"], "ran");

    take_requests(dir);
    set_mode("sometimes");
    let out = inference(&repo, "run", &["--staged"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("sometimes"));
    assert!(take_requests(dir).is_empty());
}

#[test]
fn structural_gate_reads_workspace_and_member_manifests_from_the_pinned_head() {
    let repo = fixture(5);
    let dir = repo.path();
    let mut code = String::from("fn step() { loop { match read() { _ => {} }\n");
    code.push_str(&"if paused() { break; }\n".repeat(12));
    code.push_str(&"consume();\n".repeat(66));
    code.push_str("}}\n");
    write_files(
        dir,
        &[
            (".kantei.toml", "[diff]\nexclude_globs=['excluded/**']\n"),
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['components/engine']\n",
            ),
            (
                "components/engine/Cargo.toml",
                "[package]\nname='pinned_engine'\n",
            ),
            ("components/engine/src/core.rs", &code),
            ("services/api/go.mod", "module api\n"),
            ("frontend/package.json", r#"{"name":"frontend"}"#),
            ("python/pyproject.toml", "[project]\nname='reader'\n"),
            ("vendor/foreign/Cargo.toml", "[package]\nname='vendored'\n"),
            ("excluded/package.json", r#"{"name":"excluded"}"#),
        ],
    );
    run_git(
        dir,
        &[
            "add",
            ".kantei.toml",
            "Cargo.toml",
            "components",
            "services",
            "frontend",
            "python",
            "vendor",
            "excluded",
        ],
    );
    run_git(dir, &["commit", "-m", "introduce engine"]);
    fs::write(
        dir.join("components/engine/Cargo.toml"),
        "[package]\nname='dirty'\n",
    )
    .unwrap();
    let report = inferred_json(&repo, "run", &[], 0);
    let gate = &report["approach_meta"]["gate"];
    assert_eq!(gate["metrics"]["prod_added_loc"], 80, "{gate}");
    assert_eq!(gate["reasons"], json!(["structural_mechanism"]));
    let packet = proposer_packet(dir);
    let manifests = packet["repo_primitives"]["manifests"].as_array().unwrap();
    assert_eq!(manifests.len(), 5, "{manifests:?}");
    let text = packet["repo_primitives"].to_string();
    for name in [
        "[workspace]",
        "pinned_engine",
        "api/go.mod",
        "frontend/package.json",
        "python/pyproject.toml",
    ] {
        assert!(text.contains(name), "{text}");
    }
    assert!(!text.contains("dirty"));
    let deltas = packet["new_surface_inventory"]["manifest_deltas"].to_string();
    assert!(deltas.contains("reader") && !deltas.contains("excluded"));
}

#[test]
fn gate_and_inventory_only_use_changed_syntax_in_the_pinned_file() {
    let repo = fixture(3);
    let dir = repo.path();
    let path = "logic.rs";
    let source = |body: &str| {
        let padding = "sample\n".repeat(6);
        format!(
            "pub struct Old;\nfn old() {{ unsafe {{ old_call(); }} }}\n\
             const EXAMPLE: &str = r#\"\n{padding}{body}\n{padding}\"#;\n"
        )
    };
    fs::write(dir.join(path), source("placeholder")).unwrap();
    run_git(dir, &["add", path]);
    run_git(dir, &["commit", "-m", "existing code and examples"]);

    // The surrounding string delimiters lie outside both hunks.
    let mut changed = source(
        "pub struct Fake { a: u8, b: u8, c: u8 }\n\
         unsafe { libc::open(); }\n#[get(\"/api/fake\")]",
    );
    changed.push_str("fn step() {\n");
    changed.push_str(&"    if active() { emit(); }\n".repeat(16));
    changed.push_str(&"    work();\n".repeat(65));
    changed.push_str("    let keywords = [\"unsafe\", \"syscall\", \"extern\"];\n}\n");
    changed.push_str("// unsafe { not_a_call(); }\n");
    changed.push_str("#[cfg(test)]\nmod checks { fn helper() { unsafe { fixture(); } } }\n");
    fs::write(dir.join(path), &changed).unwrap();
    run_git(dir, &["add", path]);
    let gate = inferred_json(&repo, "run", &["--staged", "--base", "HEAD"], 0);
    assert_eq!(gate["approach_meta"]["gate"]["reasons"], json!([]));

    changed.push_str(
        "#[get(\"/api/real\")]\npub struct Real { data: Result<(u8, u8), String> }\n\
         fn real() { unsafe { libc::close(0); } }\n",
    );
    fs::write(dir.join(path), changed).unwrap();
    run_git(dir, &["add", path]);
    fs::write(dir.join(path), "fn dirty() { unsafe { dirty(); } }\n").unwrap();
    take_requests(dir);
    let result = inferred_json(&repo, "run", &["--staged", "--base", "HEAD"], 0);
    assert_eq!(
        result["approach_meta"]["gate"]["reasons"],
        json!(["structural_mechanism"])
    );
    let packet = proposer_packet(dir);
    let inv = &packet["new_surface_inventory"];
    for (group, expected) in [
        ("public_types", "pub struct Real"),
        ("unsafe_and_syscalls", "libc::close"),
        ("routes", "/api/real"),
    ] {
        let items = inv[group].as_array().unwrap();
        assert_eq!(items.len(), 1, "{inv}");
        assert!(items[0].as_str().unwrap().contains(expected), "{inv}");
    }
    assert_eq!(
        packet["file_concentration"][0]["new_state_types"],
        json!([])
    );
}

#[test]
fn surface_gate_counts_typescript_data_properties_not_methods() {
    let repo = fixture(5);
    let dir = repo.path();
    let gate = |third: &str| {
        let source = format!(
            "export interface Point {{ x: number; y: number; z?: number }}\n\
             export class Row {{ id = 0; name = ''; private enabled = true }}\n\
             {third}\n"
        );
        write_files(dir, &[("src/models.ts", &source)]);
        run_git(dir, &["add", "src"]);
        inferred_json(&repo, "run", &["--staged", "--base", "HEAD"], 0)["approach_meta"]["gate"]
            .clone()
    };
    let methods = gate("class Worker { x = 0; y = 0; run() {} /* z = 0 */ }");
    assert_eq!(methods["triggered"], false, "{methods}");
    for third in [
        "interface Item { id: number; key: string; active: boolean }",
        "type Frame = { start: number; end: number; size: number };",
    ] {
        let state = gate(third);
        assert_eq!(state["reasons"], json!(["surface_expansion"]), "{state}");
    }
}

#[test]
fn surface_gate_counts_changed_callers_not_unrelated_files() {
    let repo = fixture(5);
    let dir = repo.path();
    // Unchanged callers sort ahead of b.rs and c.rs in a bounded example list.
    let mut modules = String::new();
    fs::create_dir(dir.join("src")).unwrap();
    for i in 0..8 {
        modules.push_str(&format!("mod archived{i};\n"));
        fs::write(
            dir.join(format!("src/archived{i}.rs")),
            "pub fn run() { crate::engine::next_job(); }\n",
        )
        .unwrap();
    }
    fs::write(
        dir.join("src/main.rs"),
        format!("{modules}mod engine {{ pub fn next_job() {{}} }}\nfn main() {{}}\n"),
    )
    .unwrap();
    run_git(dir, &["add", "src"]);
    run_git(dir, &["commit", "-m", "existing callers"]);
    let main = format!(
        "{modules}mod engine;\nmod a;\nmod b;\nmod c;\nfn main() {{ a::a(); b::b(); c::c(); }}\n"
    );
    write_files(
        dir,
        &[
            ("src/main.rs", &main),
            (
                "src/engine.rs",
                concat!(
                    "struct Group { x: u8, y: u8, z: u8 }\n",
                    "struct Batch { a: u8, b: u8, c: u8 }\n",
                    "enum Phase { Idle, Busy, Done }\n",
                    "pub fn next_job() {}\n"
                ),
            ),
            ("src/a.rs", "pub fn a() { crate::engine::next_job(); }\n"),
            ("src/b.rs", "pub fn b() { crate::engine::next_job(); }\n"),
            ("src/c.rs", "pub fn c() {}\n"),
        ],
    );
    let gate = || {
        run_git(dir, &["add", "src"]);
        inferred_json(&repo, "run", &["--staged", "--base", "HEAD"], 0)["approach_meta"]["gate"]
            .clone()
    };
    let narrow = gate();
    assert_eq!(narrow["reasons"], json!(["surface_expansion"]), "{narrow}");
    fs::write(
        dir.join("src/c.rs"),
        "pub fn c() { crate::engine::next_job(); }\n",
    )
    .unwrap();
    let broad = gate();
    assert_eq!(broad["triggered"], false, "{broad}");
    fs::write(dir.join("src/c.rs"), "pub fn c() {}\n").unwrap();
    // Only an actual analysis cutoff makes the caller count unknown.
    for (size, expected) in [(35, true), (205, false)] {
        let helpers = (0..size)
            .map(|i| format!("pub fn helper_{i}() {{}}\n"))
            .collect::<String>();
        fs::write(dir.join("src/extra.rs"), helpers).unwrap();
        let busy = gate();
        assert_eq!(busy["triggered"], expected, "{size}: {busy}");
    }
}

#[test]
fn approach_failures_are_advisory_in_run_but_fail_a_standalone_challenge() {
    let repo = fixture(6);
    let (mut proposal, defense) = challenge_replies();
    mock_challenge(&repo, &proposal, &defense);
    let too_many = json!({"candidates":[proposal,proposal,proposal]});
    proposal["proposed_alternative"]["grounded_primitives"] = json!([" "]);
    let ungrounded = json!({"candidates":[proposal]});
    for event in [
        json!({"type":"result","text":too_many.to_string(),"tool_calls":0}),
        json!({"type":"result","text":ungrounded.to_string(),"tool_calls":0}),
        json!({"type":"result","text":"not JSON","tool_calls":0}),
        json!({"type":"result","text":r#"{"candidates":[]} {"candidates":["#, "tool_calls":0}),
        json!({"type":"result","text":"{\"candidates\":[]}","tool_calls":0,"budget_exhausted":true}),
        json!({"type":"error","message":"provider timeout"}),
    ] {
        fs::write(repo.path().join("stage-a"), format!("{event}\n")).unwrap();
        let report = review(&repo, &["--approach"], 0);
        assert_eq!(report["verdict"], "clean");
        assert_eq!(report["approach_meta"]["status"], "skipped_error");
        let diag = report["coverage"]["stage_diagnostics"].as_array().unwrap();
        assert!(diag.iter().any(|d| d["stage"] == "approach"
            && d["status"] == "error"
            && d["message"] == report["approach_meta"]["error"]));
        let standalone = inferred_json(&repo, "challenge", &[], 3);
        assert_eq!(
            standalone["approach_meta"]["error"],
            report["approach_meta"]["error"]
        );
        assert_eq!(standalone["usage"]["stage_calls"], 1);
    }
}

fn challenge_replies() -> (Value, Value) {
    let proposal = json!({
        "problem_statement":"Report totals",
        "current_approach_cost":{"prod_loc":52, "files":["one.rs"], "complexity_summary":"Recounts"},
        "failure_class_risk":"Stale intermediate count",
        "proposed_alternative":{"summary":"Fold once", "abstraction_boundary":"Iterator",
            "grounded_primitives":["sum"], "implementation_sketch":"Return one sum"},
        "tradeoffs":["No partial results"],
        "estimated_reduction":{"loc_reduction_pct":60, "state_reduction_pct":30,
            "eliminates_failure_class":false, "rationale":"Removes recounts"}
    });
    let defense = json!({
        "decision":"UPHOLD", "drop_reason":"",
        "refined_reduction":proposal["estimated_reduction"],
        "steelman_defense_considered":{"strongest_defense":"Partial results could help",
            "why_alternative_still_wins":"No caller uses a partial result"}
    });
    (proposal, defense)
}

fn mock_challenge(repo: &TempRepo, proposal: &Value, defense: &Value) {
    for (file, reply) in [
        ("stage-a", json!({"candidates":[proposal]})),
        ("stage-b", defense.clone()),
    ] {
        let event = json!({"type":"result", "text":reply.to_string(), "tool_calls":1});
        fs::write(repo.path().join(file), format!("{event}\n")).unwrap();
    }
}

#[test]
fn challenge_shares_the_pinned_prefix_and_runs_only_proposer_and_defender() {
    let repo = fixture(60);
    let dir = repo.path();
    write_files(
        dir,
        &[
            ("AGENTS.md", "Report only final counts."),
            ("intent.md", "Replace the duplicate tally."),
            (
                ".kantei.toml",
                concat!(
                    "[approach]\nmode = 'off'\n",
                    "[inference]\nmodel = 'configured'\n",
                    "[budgets]\napproach_stage_a_steps=4\napproach_stage_b_steps=6\n",
                    "[diff]\nmax_shard_bytes = 1024\nmax_truncated_prod_files = 0\n",
                ),
            ),
        ],
    );
    run_git(dir, &["add", ".kantei.toml", "AGENTS.md"]);
    fs::write(dir.join("AGENTS.md"), "Dirty instructions").unwrap();
    let flags = [
        "--staged",
        "--pr-context",
        "intent.md",
        "--model",
        "explicit",
    ];
    let blocked = inference(&repo, "run", &flags);
    assert_eq!(blocked.status.code(), Some(2), "{blocked:?}");
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("truncated"));
    let (proposal, defense) = challenge_replies();
    mock_challenge(&repo, &proposal, &defense);
    // Try the same diff read in each role, including a forced attempt
    // to call a tool absent from the Stage A catalog.
    fs::write(
        dir.join("bun"),
        r#"#!/bin/sh
IFS= read -r request
printf '%s\n' "$request" > "$HOME/request-$$"
case "$request" in
  *kantei-approach-a-*) stage=a;;
  *kantei-approach-b-*) stage=b;;
  *) exit 1;;
esac
echo '{"type":"tool","id":1,"name":"git_diff","args":{"path":"one.rs"}}'
IFS= read -r diff
printf '%s\n' "$diff" > "$HOME/diff-$stage"
cat "$HOME/stage-$stage"
"#,
    )
    .unwrap();
    let staged = run_git(dir, &["write-tree"]);
    let report = inferred_json(&repo, "challenge", &flags, 0);
    assert_eq!(run_git(dir, &["write-tree"]), staged);
    assert_eq!(report["target"]["head_ref"], "STAGED");
    assert!(report.get("verdict").is_none());
    assert_eq!(report["approach_meta"]["candidates_upheld"], 1);
    assert_eq!(report["approach_findings"][0]["id"], "A-001");
    assert_eq!(report["approach_findings"][0]["blocking"], false);
    assert_eq!(report["usage"]["stage_calls"], 2);
    assert_eq!(report["usage"]["code_mode_calls"], 2);
    let mut requests = take_requests(dir);
    requests.sort_by_key(|r| r["cache_key"].as_str().unwrap().to_owned());
    assert_eq!(requests.len(), 2);
    let a = &requests[0];
    let b = &requests[1];
    assert_eq!(a["max_steps"], 4);
    assert_eq!(b["max_steps"], 6);
    assert_eq!(a["response_schema"]["required"], json!(["candidates"]));
    assert!(b["response_schema"]["properties"]["refined_reduction"].is_object());
    assert!(
        a["role_instructions"]
            .as_str()
            .unwrap()
            .contains(include_str!("../prompts/approach-challenger.md"))
    );
    assert!(
        b["role_instructions"]
            .as_str()
            .unwrap()
            .contains(include_str!("../prompts/approach-steelman.md"))
    );
    let has_diff = |r: &Value| {
        r["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "git_diff")
    };
    assert!(!has_diff(a) && has_diff(b));
    let diff =
        |name: &str| serde_json::from_slice::<Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
    assert!(diff("diff-a")["error"].is_string());
    assert!(
        diff("diff-b")["result"]
            .as_str()
            .unwrap()
            .contains("+pub fn total() -> u32 { 60 }")
    );
    assert!(!a["user_input"].as_str().unwrap().contains("diff --git"));
    assert_eq!(approach_packet(a), approach_packet(b));
    for req in &requests {
        let input = req["user_input"].as_str().unwrap();
        assert!(
            input.contains("Report only final counts.")
                && input.contains("Replace the duplicate tally.")
        );
        assert!(!input.contains("Dirty instructions"));
        assert_eq!(req["config"]["model"], "explicit");
    }
    let markdown = inference(&repo, "challenge", &["--staged"]);
    assert!(markdown.status.success());
    let stdout = String::from_utf8(markdown.stdout).unwrap();
    for expected in ["configured", "Fold once", "No caller uses a partial result"] {
        assert!(stdout.contains(expected), "{stdout}");
    }
}

#[test]
fn invalid_defenses_are_not_approach_rejections() {
    let repo = fixture(10);
    let (proposal, defense) = challenge_replies();
    let mut blank = defense.clone();
    blank["steelman_defense_considered"]["strongest_defense"] = json!("  ");
    let mut no_reduction = defense.clone();
    no_reduction["refined_reduction"] = Value::Null;
    let mut unknown = defense;
    unknown["decision"] = json!("uphold");
    for invalid in [blank, no_reduction, unknown, json!({})] {
        mock_challenge(&repo, &proposal, &invalid);
        let report = inferred_json(&repo, "challenge", &[], 3);
        let error = &report["approach_meta"]["error"];
        assert!(error.as_str().unwrap().contains("Stage B"));
        assert_eq!(report["approach_findings"], json!([]));
        assert_eq!(report["approach_meta"]["candidates_dropped"], 0);
        assert_eq!(report["usage"]["stage_calls"], 2);
        let run = review(&repo, &["--approach"], 0);
        assert_eq!(run["verdict"], "clean");
        assert_eq!(&run["approach_meta"]["error"], error);
    }
}

#[test]
fn rejected_alternatives_are_complete_assessments() {
    let repo = fixture(10);
    let (proposal, mut defense) = challenge_replies();
    let mut weak = defense.clone();
    weak["refined_reduction"]["loc_reduction_pct"] = json!(20);
    defense["decision"] = json!("DROP");
    defense["drop_reason"] = json!("Requires the intermediate value");
    defense["steelman_defense_considered"]["why_alternative_still_wins"] = json!("");
    for rejection in [defense, weak] {
        mock_challenge(&repo, &proposal, &rejection);
        let report = inferred_json(&repo, "challenge", &[], 0);
        assert_eq!(report["approach_meta"]["status"], "ran");
        assert_eq!(report["approach_meta"]["candidates_dropped"], 1);
        assert_eq!(report["approach_findings"], json!([]));
    }
}

#[test]
fn forced_challenge_identifies_changes_outside_the_automatic_gate() {
    let repo = fixture(5);
    let dir = repo.path();
    run_git(dir, &["mv", "two.rs", "renamed.rs"]);
    run_git(dir, &["rm", "one.test.ts"]);
    write_files(
        dir,
        &[
            ("config.toml", "color = 'red'\n"),
            ("layout.test.ts", "const TEST_CHANGE = 1;\n"),
            ("Cargo.lock", "# generated\n"),
            ("guide.md", "# New guide\n"),
        ],
    );
    run_git(
        dir,
        &[
            "add",
            "config.toml",
            "layout.test.ts",
            "Cargo.lock",
            "guide.md",
        ],
    );
    run_git(dir, &["commit", "-m", "update"]);
    for (command, flags) in [("challenge", &[][..]), ("run", &["--approach"][..])] {
        let report = inferred_json(&repo, command, flags, 0);
        assert_eq!(
            report["approach_meta"]["gate"]["metrics"]["prod_added_loc"],
            0
        );
        let packet = proposer_packet(dir);
        assert_eq!(packet["file_concentration"], json!([]));
        let changes = packet["other_changes"].as_array().unwrap();
        assert_eq!(changes.len(), 6);
        for (path, status) in [
            ("config.toml", "A"),
            ("layout.test.ts", "A"),
            ("Cargo.lock", "M"),
            ("guide.md", "A"),
            ("one.test.ts", "D"),
            ("renamed.rs", "R100"),
        ] {
            let change = changes.iter().find(|c| c["path"] == path).unwrap();
            assert_eq!(change["status"], status);
            if path == "renamed.rs" {
                assert_eq!(change["old_path"], "two.rs");
            }
        }
        assert!(!packet.to_string().contains("TEST_CHANGE"));
    }
}

#[test]
fn empty_challenge_skips_inference() {
    let repo = fixture(10);
    let empty = inferred_json(&repo, "challenge", &["--base", "HEAD"], 0);
    assert_eq!(
        empty["approach_meta"]["gate"]["reasons"],
        json!(["empty_diff"])
    );
    assert_eq!(empty["usage"]["stage_calls"], 0);
}

#[test]
fn service_tier_defaults_to_standard_and_respects_explicit_overrides() {
    let repo = fixture(3);
    for (flags, tier, api) in [
        (&[][..], "default", "default"),
        (&["--service-tier", "fast"][..], "fast", "priority"),
        (&["--service-tier", "flex"][..], "flex", "flex"),
    ] {
        let report = review(&repo, flags, 0);
        assert_eq!(report["routing"]["service_tier"], tier);
        let requests = take_requests(repo.path());
        assert!(!requests.is_empty());
        for req in requests {
            assert_eq!(req["config"]["service_tier"], api);
        }
    }
    let report = inferred_json(&repo, "challenge", &[], 0);
    assert_eq!(report["service_tier"], "default");
    assert_eq!(
        take_requests(repo.path())[0]["config"]["service_tier"],
        "default"
    );
}

#[test]
fn explicit_fallback_uses_the_remaining_review_time() {
    let repo = fixture(3);
    fs::write(
        repo.path().join("bun"),
        r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *'"backend":"openai"'*) sleep 0.125; echo '{"type":"error","message":"HTTP 429"}';;
  *) printf '%s\n' "$request" > "$HOME/request-$$"
     printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}';;
esac
"#,
    )
    .unwrap();
    let limited = inferred_json(&repo, "challenge", &[], 3);
    assert_eq!(limited["usage"]["stage_calls"], 1);
    let fallback = [
        "--fallback-backend",
        "claude",
        "--claude-bin",
        "bun",
        "--timeout-secs",
        "40",
    ];
    let switched = inferred_json(&repo, "challenge", &fallback, 0);
    assert_eq!(switched["backend"], "claude");
    assert_eq!(switched["usage"]["stage_calls"], 2);
    assert_eq!(switched["approach_meta"]["status"], "ran");
    assert!(
        switched["stage_diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["stage"] == "backend_fallback" && d["status"] == "warning")
    );
    // The 429 took at least 125 ms. Neither the challenger nor a full
    // review gets a fresh budget on the second backend.
    let remaining = || {
        let mut budgets: Vec<_> = take_requests(repo.path())
            .iter()
            .map(|r| r["config"]["timeout_ms"].as_u64().unwrap())
            .collect();
        budgets.sort_unstable();
        budgets
    };
    let challenge = remaining();
    let run = review(&repo, &fallback, 0);
    assert_eq!(run["coverage"]["shards_completed"], 1);
    let full = remaining();
    assert!(
        matches!(challenge.as_slice(), [0..=39_900])
            && matches!(full.as_slice(), [0..=25_900, 0..=39_900]),
        "challenge: {challenge:?}, full review: {full:?}"
    );
}

#[test]
fn project_rules_use_the_pinned_tree_and_scoped_shared_prefix() {
    let repo = fixture(280);
    let dir = repo.path();
    write_files(
        dir,
        &[
            ("AGENTS.md", "Root rule"),
            ("src/AGENTS.md", "Parent rule"),
            ("src/CLAUDE.md", "Parent rule"),
            ("other/AGENTS.md", "Unrelated rule"),
            ("policy.md", "Local rule"),
            ("src/api/route.rs", "fn route() {}"),
        ],
    );
    for (link, target) in [
        ("CLAUDE.md", "AGENTS.md"),
        ("src/api/CLAUDE.md", "../../policy.md"),
        ("src/api/AGENTS.md", "AGENTS.md"),
    ] {
        std::os::unix::fs::symlink(target, dir.join(link)).unwrap();
    }
    run_git(
        dir,
        &["add", "AGENTS.md", "CLAUDE.md", "policy.md", "src", "other"],
    );
    run_git(dir, &["commit", "-m", "add nested rules"]);
    write_files(
        dir,
        &[
            ("AGENTS.md", "Dirty rule"),
            ("policy.md", "Dirty rule"),
            ("src/api/route.rs", "fn route() -> u32 { 1 }"),
            ("one.rs", &"const ONE: u8 = 1;\n".repeat(600)),
            ("two.rs", &"const TWO: u8 = 2;\n".repeat(600)),
        ],
    );
    run_git(dir, &["add", "src/api/route.rs", "one.rs", "two.rs"]);
    let report = review(&repo, &["--staged", "--base", "HEAD", "--approach"], 0);
    assert!(report["coverage"]["shards_completed"].as_u64().unwrap() > 1);
    let requests = take_requests(dir);
    let mut prefixes = std::collections::HashSet::new();
    for request in &requests {
        let system = request["instructions"].as_str().unwrap();
        assert!(
            !request["role_instructions"]
                .as_str()
                .unwrap()
                .contains("Root rule")
        );
        assert!(!system.contains("Root rule"));
        let input = request["user_input"].as_str().unwrap();
        let mut end = 0;
        for rule in ["Root rule", "Parent rule", "Local rule"] {
            assert_eq!(input.matches(rule).count(), 1, "{input}");
            end = end.max(input.find(rule).unwrap() + rule.len());
        }
        assert!(input.contains("src/api/CLAUDE.md"));
        assert!(!input.contains("Dirty rule"));
        assert!(!input.contains("Unrelated rule"));
        prefixes.insert(&input[..end]);
    }
    assert_eq!(prefixes.len(), 1);
}

#[test]
fn project_rule_config_bounds_content_and_invalidates_checkpoints() {
    let repo = fixture(8);
    let dir = repo.path();
    run_git(dir, &["rm", ".kantei.toml"]);
    write_files(
        dir,
        &[
            ("AGENTS.md", "Default rule"),
            ("RULES", &format!("{}END", "例".repeat(40_000))),
            ("outside", "Untracked rule"),
        ],
    );
    std::os::unix::fs::symlink(dir.join("outside"), dir.join("ESCAPE")).unwrap();
    run_git(dir, &["add", "AGENTS.md", "RULES", "ESCAPE"]);
    run_git(dir, &["commit", "-m", "custom policies"]);
    fs::write(dir.join("one.rs"), "fn updated() {}").unwrap();
    run_git(dir, &["commit", "-am", "update"]);
    for (config, expected) in [
        ("", "Default rule"),
        ("files = ['ESCAPE', 'RULES']\nmax_bytes = 48", "例"),
        ("enabled = false", ""),
    ] {
        fs::write(
            dir.join(".kantei.toml"),
            format!("[instructions]\n{config}"),
        )
        .unwrap();
        review(&repo, &[], 0);
        let requests = take_requests(dir);
        assert!(!requests.is_empty());
        for request in requests {
            let input = request["user_input"].as_str().unwrap();
            assert_eq!(input.contains("Default rule"), expected == "Default rule");
            assert_eq!(input.contains("例"), expected == "例");
            assert!(input.matches("例").count() <= 16);
            assert!(!input.contains('�'));
            assert!(!input.contains("Untracked rule"));
        }
    }
    fs::write(
        dir.join(".kantei.toml"),
        "[instructions]\nfiles = ['../outside']",
    )
    .unwrap();
    let output = invoke(&repo, &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("[instructions].files"));
    assert!(take_requests(dir).is_empty());
}

#[test]
fn bloat_is_attributed_to_the_change_even_when_advisory_fails() {
    let repo = fixture(8);
    let dir = repo.path();
    let helper = include_str!("common/score.rs");
    let legacy = helper.replace("score", "legacy");
    write_files(
        dir,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'demo'\nversion = '1.0.0'\n",
            ),
            (
                "src/main.rs",
                "mod math;\nmod older;\nmod orphan;\nfn main() { orphan::run(); }\n",
            ),
            ("src/math.rs", helper),
            ("src/older.rs", &legacy),
            ("src/orphan.rs", "pub fn run() {}\n"),
            ("src/copy.rs", "fn preexisting() {}\n"),
        ],
    );
    run_git(dir, &["add", "Cargo.toml", "src"]);
    run_git(dir, &["commit", "-m", "existing duplicates and dead code"]);
    write_files(
        dir,
        &[
            (
                "src/main.rs",
                "mod math;\nmod older;\nmod orphan;\nfn main() {}\nfn unused() {}\n",
            ),
            (
                "src/older.rs",
                &legacy.replace("    let", "    // comment\n    let"),
            ),
            (
                "src/copy.rs",
                &format!(
                    "fn preexisting() {{}}\n{}",
                    helper.replace("score", "new_copy")
                ),
            ),
            (
                "bun",
                r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *kantei-approach-a-*) printf '%s\n' "$request" > "$HOME/request-$$"; echo '{"type":"result","text":"{\"candidates\":[]}","tool_calls":0}';;
  *'"bloat_candidates"'*) cat "$HOME/advisory"; exit;;
  *) echo '{"type":"result","text":"{\"candidates\":[]}","tool_calls":0}';;
esac
"#,
            ),
        ],
    );
    run_git(dir, &["commit", "-am", "copy and orphan helpers"]);
    fs::write(
        dir.join("advisory"),
        "{\"type\":\"error\",\"message\":\"interrupted\"}\n",
    )
    .unwrap();
    let report = review(&repo, &["--approach"], 0);
    let packet = approach_packet(&take_requests(dir)[0]);
    let evidence = &packet["kagami_boundary_map"];
    assert!(
        evidence["dead_scaffolding"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["symbol"] == "unused" && s["lines"] == json!([5, 5]))
    );
    assert!(
        evidence["similar_implementations"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["symbol_a"] == "new_copy" || p["symbol_b"] == "new_copy")
    );
    assert_eq!(report["usage"]["interrupted_calls"], 1);
    let rows = report["bloat_candidates"].as_array().unwrap();
    let dead = rows
        .iter()
        .filter(|r| r["source"] == "kagami_dead")
        .map(|r| r["rationale"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        dead.contains("unused") && dead.contains("run") && dead.contains("src/main.rs"),
        "{rows:?}"
    );
    assert!(!dead.contains("preexisting"));
    let copies: Vec<_> = rows
        .iter()
        .filter(|r| r["source"] == "kagami_similar")
        .collect();
    assert_eq!(copies.len(), 1, "{rows:?}");
    assert_eq!(copies[0]["file"], "src/copy.rs");
    assert_eq!(copies[0]["lines"], json!([2, 12]));
    assert!(
        copies[0]["rationale"]
            .as_str()
            .unwrap()
            .contains("new_copy")
    );

    let note = json!({"file":"src/main.rs", "lines":[4,4],"kind":"project_rule",
        "rationale":"Use the existing entry point", "estimated_loc_saved":1, "source":"kagami_dead"});
    let mut ghost = note.clone();
    ghost["file"] = json!("absent.rs");
    let reply = json!({"bloat_candidates":[null, copies[0], note, ghost], "doc_and_wording_findings":[],
        "perf_findings":[], "test_quality_findings":[]});
    let event = json!({"type":"result","text":reply.to_string(),"tool_calls":0});
    fs::write(dir.join("advisory"), format!("{event}\n")).unwrap();
    let warm = review(&repo, &[], 0);
    let combined = warm["bloat_candidates"].as_array().unwrap();
    assert_eq!(&combined[..rows.len()], rows);
    assert_eq!(combined.len(), rows.len() + 1);
    assert_eq!(combined.last().unwrap()["source"], "advisory_critic");
    assert_eq!(warm["verdict"], "clean");
    assert_eq!(review(&repo, &[], 0)["usage"]["stage_calls"], 0);
}

#[test]
fn structural_matches_identify_rewrites_not_comments_or_renames() {
    let repo = fixture(1);
    let dir = repo.path();
    let original = include_str!("common/score.rs");
    write_files(
        dir,
        &[
            ("a.rs", original),
            ("m.rs", &original.replace("score", "legacy")),
            ("z.rs", "pub fn compute(x: i32, y: i32) -> i32 { x + y }\n"),
        ],
    );
    run_git(dir, &["add", "a.rs", "m.rs", "z.rs"]);
    run_git(dir, &["commit", "-m", "existing equivalent helpers"]);
    write_files(
        dir,
        &[
            (
                "a.rs",
                &original.replace("    let", "    // existing logic\n    let"),
            ),
            ("m.rs", &original.replace("score", "renamed")),
            ("z.rs", &original.replace("score", "compute")),
        ],
    );
    run_git(
        dir,
        &[
            "commit",
            "-am",
            "rewrite compute, comment score, rename legacy",
        ],
    );
    let report = review(&repo, &[], 0);
    let copies: Vec<_> = report["bloat_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["source"] == "kagami_similar")
        .collect();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(copies[0]["file"], "z.rs");
    assert!(
        copies[0]["rationale"]
            .as_str()
            .unwrap()
            .starts_with("compute ")
    );

    // An additional copy is not a rename if the old function still exists.
    let second = original.replace("score", "second");
    write_files(
        dir,
        &[(
            "m.rs",
            &format!("{}{second}", original.replace("score", "renamed")),
        )],
    );
    run_git(dir, &["commit", "-am", "keep both names"]);
    let report = review(&repo, &[], 0);
    assert!(
        report["bloat_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["source"] == "kagami_similar"
                && row["file"] == "m.rs"
                && row["lines"] == json!([12, 22])),
        "{report}"
    );
}

#[test]
fn each_removed_helper_accounts_for_at_most_one_renamed_copy() {
    let repo = fixture(1);
    let dir = repo.path();
    let write = |names: &[&str]| {
        let source = names
            .iter()
            .map(|name| include_str!("common/score.rs").replace("score", name))
            .collect::<String>();
        fs::write(dir.join("helpers.rs"), source).unwrap();
        run_git(dir, &["add", "helpers.rs"]);
        run_git(dir, &["commit", "-m", "replace equivalent helpers"]);
    };
    write(&["old"]);
    for (names, expected) in [
        (vec!["first", "second"], 1),
        (vec!["left", "right"], 0),
        (vec!["alpha", "beta", "gamma"], 1),
    ] {
        write(&names);
        let report = review(&repo, &[], 0);
        let copies: Vec<_> = report["bloat_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["source"] == "kagami_similar")
            .collect();
        assert_eq!(copies.len(), expected, "{names:?}: {copies:?}");
    }
}

#[test]
fn single_shard_shares_pinned_evidence_but_not_the_role_or_schema() {
    let repo = fixture(80);
    fs::write(repo.path().join("driver.rs"), "fn main() { dirty_call(); }").unwrap();
    let intent = "Retain legacy batch semantics";
    fs::write(repo.path().join("scope.md"), intent).unwrap();
    let report = review(&repo, &["--pr-context", "scope.md"], 0);
    assert_eq!(report["coverage"]["shards_completed"], 1);
    let mut requests = take_requests(repo.path());
    requests.sort_by_key(|r| r["response_schema"]["properties"]["bloat_candidates"].is_object());
    let [blocking, advisory] = &requests[..] else {
        panic!("expected exactly two reviewer roles")
    };
    for field in ["user_input", "instructions", "tools", "cache_key"] {
        assert_eq!(blocking[field], advisory[field], "{field}");
    }
    let tools = blocking["tools"].as_array().unwrap();
    for name in [
        "read_file",
        "rg",
        "kagami_blast_radius",
        "list_files",
        "git_diff",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name));
    }
    assert_eq!(
        blocking["instructions"],
        include_str!("../prompts/shared.md")
    );
    assert_eq!(
        blocking["exec_description"],
        include_str!("../prompts/exec.md")
    );
    assert_eq!(
        blocking["final_prompt"],
        include_str!("../prompts/final.md")
    );
    let shared = blocking["user_input"].as_str().unwrap();
    assert!(shared.contains("EXPECTED_RESULT_79"));
    // This unchanged caller can only arrive through graph evidence.
    assert!(shared.contains("driver.rs:2"));
    assert!(shared.contains("one::total()"));
    assert!(!shared.contains("dirty_call"));
    assert!(!shared.contains("TEST_ONLY_EXPECTATION"));
    assert!(!shared.contains(intent));
    assert_eq!(
        blocking["role_instructions"],
        include_str!("../prompts/blocking.md")
    );
    assert_eq!(
        advisory["role_instructions"],
        include_str!("../prompts/advisory.md")
    );
    assert!(blocking["response_schema"]["properties"]["candidates"].is_object());
    for (req, is_advisory) in [(blocking, false), (advisory, true)] {
        let task = req["stage_input"].as_str().unwrap();
        assert_eq!(task.contains(intent), !is_advisory);
        assert_eq!(task.contains("TEST_ONLY_EXPECTATION"), is_advisory);
        for input in [shared, task] {
            assert!(!input.contains("GENERATED_LOCK_CONTENT"));
            assert!(!input.contains(include_str!("../prompts/advisory.md")));
            assert!(!input.contains(include_str!("../prompts/blocking.md")));
            assert!(!input.contains(&req["response_schema"].to_string()));
        }
    }
}

#[test]
fn advisory_starts_on_the_warm_prefix_not_the_final_verdict() {
    let repo = fixture(8);
    // The critic cannot finish until the advisory request uses its routing hint.
    fs::write(repo.path().join("bun"), r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *'"initial_turn_state":"first-turn"'*) touch "$HOME/advisory";;
  *)
    echo '{"type":"prefix_ready","turn_state":"first-turn"}'
    count=0
    until test -f "$HOME/advisory"; do
        count=$((count + 1))
        test "$count" -lt 300 || exit 1
        sleep 0.01
    done;;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#).unwrap();
    let report = review(&repo, &[], 0);
    assert_eq!(report["usage"]["stage_calls"], 2);
    assert!(repo.path().join("advisory").is_file());
}

#[test]
fn repeated_reports_stop_before_inference() {
    let repo = candidate_fixture();
    let path = repo.path().join("log");
    let args = ["--decision-log", "log"];
    for _ in 1..=3 {
        let report = decide(&repo, trace_proof(), &args, 1);
        assert_eq!(report["verdict"], "blocking");
    }
    let log = fs::read(&path).unwrap();
    let report = review(&repo, &args, 1);
    assert_eq!(report["verdict"], "circuit_breaker");
    assert_eq!(
        report["diff_metrics"]["circuit_breaker_files"],
        json!(["one.rs"])
    );
    assert_eq!(report["usage"]["stage_calls"], 0);
    assert_eq!(fs::read(path).unwrap(), log);
}

#[test]
fn circuit_breaker_requires_distinct_consecutive_reports_regardless_of_annotations() {
    let repo = fixture(20);
    let path = repo.path().join("log.json");
    let entry = |round, outcome: &str| {
        json!({
            "round": round, "file": "one.rs", "summary": "wrong result",
            "outcome": outcome, "had_repro": true, "prod_loc_added": 40,
            "recorded_at": "2026-11-27T00:00:00Z"
        })
    };
    for (round, outcome, exit) in [
        (2, "reported", 1),
        (3, "reported", 0),
        (2, "accepted_tradeoff", 0),
        (2, "approach_dropped", 0),
    ] {
        let log = json!({
            "schema_version": "kantei.decision-log.v1", "rounds": 3,
            "entries": [entry(1, "reported"), entry(round, outcome), entry(3, "reported")]
        });
        fs::write(&path, log.to_string()).unwrap();
        let report = review(&repo, &["--decision-log", "log.json"], exit);
        assert_eq!(
            report["verdict"],
            if exit == 1 {
                "circuit_breaker"
            } else {
                "clean"
            }
        );
    }
}

#[test]
fn follow_up_shares_decisions_without_exposing_or_losing_local_annotations() {
    let repo = candidate_fixture();
    let dir = repo.path();
    let entry = json!({
        "round": 1, "file": "one.rs", "summary": "Preserve prior behavior",
        "outcome": "fixed", "finding_id": "F-001", "prod_loc_added": 20,
        "recorded_at": "2026-11-27T00:00:00Z", "had_repro": true,
        "external_repro": {"test_id": "private-test-id"}
    });
    let log = json!({
        "schema_version": "kantei.decision-log.v1", "rounds": 1,
        "last_blocking_count": 1, "entries": [entry]
    });
    fs::write(dir.join("log"), log.to_string()).unwrap();
    let response = json!({"decision":"rejected", "rejection_reason":"contradicts_prior_round"});
    let report = decide(&repo, response, &["--decision-log", "log"], 1);
    assert_eq!(report["verdict"], "redesign_required");
    assert_eq!(
        report["rejected_findings"][0]["rejection_reason"],
        "contradicts_prior_round"
    );
    let requests = take_requests(dir);
    assert!(
        requests
            .iter()
            .all(|r| !r.to_string().contains("private-test-id"))
    );
    assert!(requests.iter().any(|r| {
        let input = r["stage_input"].as_str().unwrap();
        r["role_instructions"] == include_str!("../prompts/falsifier.md")
            && input.contains("Preserve prior behavior")
            && input.contains("fixed")
    }));
    let saved: Value = serde_json::from_slice(&fs::read(dir.join("log")).unwrap()).unwrap();
    assert_eq!(saved["entries"][0], entry);
    assert_eq!(saved["rounds"], 2);
}

#[test]
fn shard_and_cross_boundary_critics_get_intent_and_turn_limits() {
    for (args, shard, cross) in [
        (vec![], 24, 36),
        (
            vec![
                "--pr-context",
                "scope.md",
                "--max-critic-steps",
                "4",
                "--max-xbound-steps",
                "2",
            ],
            4,
            2,
        ),
    ] {
        let repo = fixture(280);
        // 4095 bytes fit. Keeping the next character would exceed 4 KiB.
        let prefix = "例".repeat(1365);
        let scope = format!("{prefix}外");
        fs::write(repo.path().join("scope.md"), &scope).unwrap();
        let report = review(&repo, &args, 0);
        assert_eq!(report["coverage"]["shards_completed"], 2);
        let mut critics = Vec::new();
        for req in take_requests(repo.path()) {
            let input = req["user_input"].as_str().unwrap();
            let role = req["role_instructions"].as_str().unwrap();
            let advisory = req["cache_key"].as_str().unwrap().ends_with("-advisory");
            assert_eq!(input.contains("TEST_ONLY_EXPECTATION"), advisory);
            assert!(!input.contains("GENERATED_LOCK_CONTENT"));
            let expected = if role == include_str!("../prompts/cross-boundary.md") {
                cross
            } else if role == include_str!("../prompts/blocking.md") {
                shard
            } else {
                continue;
            };
            let item = &req["response_schema"]["properties"]["candidates"]["items"];
            assert!(
                item["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("severity"))
            );
            assert_eq!(item["properties"]["severity"]["enum"], json!(["P0", "P1"]));
            // Only the owning shard and cross-boundary pass need this caller.
            let owns = input.contains("diff --git a/one.rs ");
            assert_eq!(input.contains("driver.rs:2"), owns);
            assert_eq!(input.contains("one::total()"), owns);
            assert_eq!(req["max_steps"], expected);
            let intent = req["stage_input"].as_str().unwrap();
            assert_eq!(intent.contains(&prefix), args.contains(&"--pr-context"));
            assert!(!intent.contains(&scope));
            critics.push(expected);
        }
        assert_eq!(critics.len(), 3);
    }
}

#[test]
fn wide_previews_keep_both_sides_of_the_change_and_advisory_tests() {
    let repo = fixture(1400);
    let dir = repo.path();
    fs::write(
        dir.join("zzz.rs"),
        "pub fn last_consumer() -> u32 { one::total() }\n",
    )
    .unwrap();
    run_git(dir, &["add", "zzz.rs"]);
    run_git(dir, &["commit", "--amend", "--no-edit"]);
    let report = review(&repo, &[], 0);
    assert_eq!(
        report["coverage"]["truncated_prod_files"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut seen = 0;
    for entry in fs::read_dir(dir).unwrap().flatten() {
        if !entry.file_name().to_string_lossy().starts_with("request-") {
            continue;
        }
        let request: Value = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
        let stage = request["cache_key"]
            .as_str()
            .unwrap()
            .rsplit('-')
            .next()
            .unwrap();
        let input = request["user_input"].as_str().unwrap();
        assert_eq!(input.contains("TEST_ONLY_EXPECTATION"), stage == "advisory");
        assert!(!input.contains("GENERATED_LOCK_CONTENT"));
        if matches!(stage, "advisory" | "xbound") {
            for path in ["one.rs", "two.rs", "zzz.rs"] {
                assert!(
                    input.contains(&format!("diff --git a/{path} ")),
                    "{stage}: {path}"
                );
            }
            assert!(input.contains("+pub fn last_consumer()"));
            if stage == "xbound" {
                // Thousands of earlier constants must not crowd out this edge.
                assert!(input.contains("zzz.rs:1-1"));
            }
            seen += 1;
        }
    }
    assert_eq!(seen, 2);
}

#[test]
fn approach_inventory_cannot_be_filled_by_tests_or_excluded_types() {
    let repo = fixture(8);
    let dir = repo.path();
    // Enough excluded changes to trigger a volume review on their own
    // and crowd the production change out of the bounded inventory.
    let generated: String = (0..260)
        .map(|i| format!("export class Mirror{i} {{}}\n"))
        .collect();
    write_files(
        dir,
        &[
            (
                ".kantei.toml",
                "[diff]\nexclude_globs = ['a.ts', '.kantei.toml']\n",
            ),
            ("a.ts", &generated),
            ("b.generated.ts", "export class Generated {}\n"),
            ("one.test.ts", "export class Fixture {}\n"),
            ("zzz.ts", "export class PublicAPI {}\n"),
        ],
    );
    run_git(
        dir,
        &[
            "add",
            ".kantei.toml",
            "a.ts",
            "b.generated.ts",
            "one.test.ts",
            "zzz.ts",
        ],
    );
    run_git(dir, &["commit", "-m", "add API and its mirrors"]);
    let review = review(&repo, &["--approach"], 0);
    let input = proposer_packet(dir)["new_surface_inventory"]["public_types"].to_string();
    assert!(input.contains("export class PublicAPI"));
    assert!(!input.contains("export class Mirror"));
    assert!(!input.contains("export class Generated"));
    assert!(!input.contains("export class Fixture"));
    assert_eq!(
        review["approach_meta"]["gate"]["metrics"]["prod_added_loc"],
        1
    );
}

#[test]
fn abandoned_searches_end_with_their_request_or_stage() {
    let repo = fixture(8);
    let dir = repo.path();
    // Hold each search open, but give it a finite lifetime even on failure.
    fs::write(
        dir.join("git"),
        r#"#!/bin/sh
case " $* " in
  *" grep "*" pending-"*)
    case "$*" in *pending-one*) slot=one;; *) slot=two;; esac
    echo $$ > "$HOME/$slot"
    for i in $(seq 1 200); do sleep 0.02; done
    touch "$HOME/finished-$slot"
    exit 1;;
esac
PATH=${PATH#*:} exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(dir.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("bun"), r#"#!/bin/sh
IFS= read -r request
search() {
  printf '{"type":"tool","id":%s,"name":"rg","args":{"pattern":"pending-%s"}}\n' "$1" "$2"
  for i in $(seq 1 100); do
    test -s "$HOME/$2" && return
    sleep 0.02
  done
  exit 1
}
case "$request" in *Shard\ Blocking\ Critic*)
  search 1 one
  echo '{"type":"cancel-tool","id":1}'
  echo '{"type":"tool","id":2,"name":"read_file","args":{"path":"one.rs","end_line":1}}'
  IFS= read -r reply
  printf '%s\n' "$reply" > "$HOME/read"
  pid=$(cat "$HOME/one")
  for i in $(seq 1 100); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.02
  done
  if kill -0 "$pid" 2>/dev/null; then touch "$HOME/still-running"; fi
  search 3 two;;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":3}'
"#).unwrap();
    review(&repo, &[], 0);
    let read: Value = serde_json::from_slice(&fs::read(dir.join("read")).unwrap()).unwrap();
    assert_eq!(read["id"], 2);
    assert_eq!(read["result"], "1: pub fn total() -> u32 { 8 }\n");
    assert!(
        !dir.join("still-running").exists(),
        "cancel-tool did not stop Git"
    );
    for slot in ["one", "two"] {
        assert!(dir.join(slot).exists());
        assert!(
            !dir.join(format!("finished-{slot}")).exists(),
            "search {slot} ran to completion"
        );
    }
}

#[test]
fn bounded_tool_reads_preserve_pinned_prefixes_and_search_errors() {
    let repo = fixture(320);
    let dir = repo.path();
    fs::write(dir.join("one.rs"), "dirty\n").unwrap();
    fs::write(dir.join("bun"), r#"#!/bin/sh
IFS= read -r request
case "$request" in *Shard\ Blocking\ Critic*'-s0"'*)
  printf '%s\n' \
    '{"type":"tool","id":1,"name":"rg","args":{"pattern":"EXPECTED_RESULT","path_glob":"one.rs","max_matches":2}}' \
    '{"type":"tool","id":2,"name":"rg","args":{"pattern":"-missing"}}' \
    '{"type":"tool","id":3,"name":"rg","args":{"pattern":"["}}' \
    '{"type":"tool","id":4,"name":"list_files","args":{"limit":1}}' \
    '{"type":"tool","id":5,"name":"read_file","args":{"path":"one.rs","start_line":10,"end_line":320}}'
  for id in 1 2 3 4 5; do
    IFS= read -r reply || exit 1
    printf '%s\n' "$reply" >> "$HOME/replies"
  done
  echo '{"type":"tool","id":6,"name":"git_diff","args":{}}'
  IFS= read -r reply || exit 1
  printf '%s\n' "$reply" >> "$HOME/replies"
  offset=$(printf '%s\n' "$reply" | sed -n 's/.*next offset_bytes=\([0-9][0-9]*\).*/\1/p')
  test -n "$offset" || exit 1
  printf '{"type":"tool","id":7,"name":"git_diff","args":{"offset_bytes":%s}}\n' "$offset"
  IFS= read -r reply || exit 1
  printf '%s\n' "$reply" >> "$HOME/replies";;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":7}'
"#).unwrap();
    review(&repo, &[], 0);
    let mut replies = std::collections::BTreeMap::new();
    for line in fs::read_to_string(dir.join("replies")).unwrap().lines() {
        let reply: Value = serde_json::from_str(line).unwrap();
        assert!(
            replies
                .insert(reply["id"].as_u64().unwrap(), reply)
                .is_none()
        );
    }
    // Pathless pages include generated files and preserve Git order, not shard order.
    let (first, _) = replies[&6]["result"]
        .as_str()
        .unwrap()
        .split_once("\n... [diff truncated;")
        .unwrap();
    let last = replies[&7]["result"].as_str().unwrap();
    assert_eq!(
        format!("{first}{last}"),
        run_git(dir, &["diff", "HEAD^..HEAD"]) + "\n"
    );
    let matches = replies[&1]["result"].as_str().unwrap();
    assert_eq!(matches.lines().count(), 2);
    assert!(matches.contains(":one.rs:2:pub const EXPECTED_RESULT_0:"));
    assert_eq!(replies[&2]["result"], "");
    assert!(replies[&3]["error"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(replies[&4]["result"], serde_json::json!([".kantei.toml"]));
    let page = replies[&5]["result"].as_str().unwrap();
    assert!(page.starts_with("10: pub const EXPECTED_RESULT_8:"));
    assert!(page.ends_with(
        "309: pub const EXPECTED_RESULT_307: u32 = 307;\n... [truncated to 300 lines] ...\n"
    ));
}

#[test]
fn omitted_rename_hunks_are_readable_without_repeating_the_prefix() {
    let repo = fixture(8);
    let dir = repo.path();
    let mut body = "unchanged record\n".repeat(6000);
    fs::write(dir.join("old.txt"), &body).unwrap();
    run_git(dir, &["add", "old.txt"]);
    run_git(dir, &["commit", "-m", "old name"]);
    run_git(dir, &["mv", "old.txt", "new.txt"]);
    body.push_str(&"例".repeat(24000));
    body.push_str("\nlast record\n");
    fs::write(dir.join("new.txt"), body).unwrap();
    run_git(dir, &["commit", "-am", "rename and append"]);
    // Follow the actual shard cursor. Recomputing a path-limited diff
    // would instead count the unchanged records as additions.
    fs::write(dir.join("bun"), r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *Shard\ Blocking\ Critic*)
    printf '%s\n' "$request" > "$HOME/first"
    offset=0
    while true; do
      next=$(printf '%s\n' "$request" | sed -n 's/.*next offset_bytes=\([0-9][0-9]*\).*/\1/p')
      test -n "$next" || break
      test "$next" -gt "$offset" || exit 1
      offset=$next
      printf '{"type":"tool","id":1,"name":"git_diff","args":{"path":"new.txt","offset_bytes":%s}}\n' "$next"
      IFS= read -r request
      printf '%s\n' "$request" >> "$HOME/pages"
    done;;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#).unwrap();
    review(&repo, &[], 0);
    let first: Value = serde_json::from_slice(&fs::read(dir.join("first")).unwrap()).unwrap();
    let marker = "\n... [diff truncated;";
    let mut text = first["user_input"]
        .as_str()
        .unwrap()
        .split_once(marker)
        .unwrap()
        .0
        .to_owned();
    for row in fs::read_to_string(dir.join("pages")).unwrap().lines() {
        let packet: Value = serde_json::from_str(row).unwrap();
        let page = packet["result"].as_str().unwrap();
        // text(await tools.git_diff(...)) must fit a Code Mode turn.
        assert!(page.len() <= 20 * 1024, "page of {} bytes", page.len());
        text.push_str(page.split(marker).next().unwrap());
    }
    assert!(text.contains("rename from old.txt"));
    assert!(text.contains(&format!("+{}\n+last record", "例".repeat(24000))));
}

#[test]
fn preflight_does_not_spend_critic_or_review_time() {
    let repo = fixture(500);
    let dir = repo.path();
    // Planning reads Rust module declarations. Only the full graph needs
    // the TypeScript blob, so observe that read rather than any ls-tree.
    fs::write(
        dir.join("graph-oid"),
        run_git(dir, &["rev-parse", "HEAD:one.test.ts"]),
    )
    .unwrap();
    // Charge time to graph preparation rather than to inference.
    fs::write(
        dir.join("git"),
        r#"#!/bin/sh
if [ "$3 $4" = "cat-file --batch" ]; then
    batch="$HOME/batch-$$"
    cat > "$batch"
    if grep -Fxq "$(cat "$HOME/graph-oid")" "$batch"; then
        sleep 0.25
        touch "$HOME/prepared"
    fi
    exec < "$batch"
fi
PATH="${PATH#*:}" exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(dir.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let blocked = invoke(&repo, &["--max-truncated-files", "0"]);
    assert_eq!(blocked.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("truncated (limit: 0)"));
    assert!(!dir.join("prepared").exists());
    let report = review(&repo, &["--timeout-secs", "40"], 0);
    assert_eq!(report["coverage"]["stage_diagnostics"][0]["status"], "ok");
    let prepared = dir.join("prepared").metadata().unwrap().modified().unwrap();
    assert_eq!(report["coverage"]["shards_completed"], 2);
    let mut seen = std::collections::HashSet::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        if entry.file_name().to_string_lossy().starts_with("request-") {
            let req: Value = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
            let stage = req["cache_key"]
                .as_str()
                .unwrap()
                .rsplit('-')
                .next()
                .unwrap();
            let budget = match stage {
                "s0" | "s1" | "xbound" => 26_000,
                "advisory" => 40_000,
                _ => continue,
            };
            // Allow all time since prep, including scheduling delays, plus clock granularity.
            let elapsed = entry
                .metadata()
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(prepared)
                .unwrap();
            let remaining = req["config"]["timeout_ms"].as_u64().unwrap();
            assert!(
                remaining <= budget && remaining + elapsed.as_millis() as u64 + 100 >= budget,
                "{stage} got {remaining} ms after {elapsed:?}"
            );
            seen.insert(stage.to_owned());
        }
    }
    assert!(seen.contains("s0") && seen.contains("s1") && seen.contains("xbound"));
    assert!(seen.contains("advisory"));
}

#[test]
fn blocking_critics_take_the_first_six_slots() {
    let repo = fixture(280);
    let dir = repo.path();
    let body = fs::read_to_string(dir.join("two.rs")).unwrap();
    for name in ["three.rs", "four.rs", "five.rs"] {
        fs::write(dir.join(name), &body).unwrap();
        run_git(dir, &["add", name]);
    }
    run_git(dir, &["commit", "--amend", "--no-edit"]);
    // Hold each permit until all six slots have been occupied.
    fs::write(dir.join("bun"), r#"#!/bin/sh
IFS= read -r request
printf '%s\n' "$request" > "$HOME/request-$$"
test -s "$2" || exit 1
printf '%s\t%s\n' "$$" "$2" >> "$HOME/starts"
n=0
while [ "$(wc -l < "$HOME/starts")" -lt 6 ]; do
    n=$((n+1))
    [ "$n" -lt 300 ] || exit 1
    sleep 0.01
done
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#).unwrap();
    let report = review(&repo, &[], 0);
    assert_eq!(report["coverage"]["shards_completed"], 5);
    let starts = fs::read_to_string(dir.join("starts")).unwrap();
    let launches: Vec<_> = starts
        .lines()
        .map(|line| line.split_once('\t').unwrap())
        .collect();
    let bundle = launches[0].1;
    assert!(launches.iter().all(|(_, path)| *path == bundle));
    assert!(
        !std::path::Path::new(bundle).exists(),
        "review left its bundle behind"
    );
    let mut roles: Vec<_> = launches
        .iter()
        .take(6)
        .map(|(pid, _)| {
            let request = fs::read(dir.join(format!("request-{pid}"))).unwrap();
            let req: Value = serde_json::from_slice(&request).unwrap();
            req["cache_key"]
                .as_str()
                .unwrap()
                .rsplit('-')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    roles.sort_unstable();
    assert_eq!(roles, ["s0", "s1", "s2", "s3", "s4", "xbound"]);
}

fn candidate_fixture() -> TempRepo {
    let repo = fixture(20);
    let dir = repo.path();
    fs::write(dir.join("bun"), r#"#!/bin/sh
IFS= read -r request
printf '%s\n' "$request" > "$HOME/request-$$"
case "$request" in
  *Candidate\ \#0:*) cat "$HOME/decision"; exit;;
  *'"severity"'*) cat "$HOME/candidates"; exit;;
  *'"bloat_candidates"'*) if test -f "$HOME/advisory"; then cat "$HOME/advisory"; exit; fi;;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#).unwrap();
    set_candidate(&repo, [1, 1]);
    repo
}

fn candidate(lines: [usize; 2]) -> Value {
    json!({
        "file":"one.rs", "lines":lines, "channel":"cross_file_contract", "category":"correctness",
        "severity":"P1", "summary":"wrong result", "initial_evidence":"caller"
    })
}

fn set_candidate(repo: &TempRepo, lines: [usize; 2]) {
    reply_with_candidates(repo, &json!({"candidates":[candidate(lines)]}).to_string());
}

fn reply_with_candidates(repo: &TempRepo, text: &str) {
    let event = json!({"type":"result","text":text,"tool_calls":0});
    fs::write(repo.path().join("candidates"), format!("{event}\n")).unwrap();
}

fn decide(repo: &TempRepo, response: Value, args: &[&str], exit: i32) -> Value {
    let event = json!({"type":"result","text":response.to_string(),"tool_calls":0});
    fs::write(repo.path().join("decision"), format!("{event}\n")).unwrap();
    review(repo, args, exit)
}

fn hop(file: &str, lines: [usize; 2], symbol: &str) -> Value {
    json!({"file":file, "lines":lines, "symbol":symbol, "step":"returns the wrong value"})
}

fn trace_proof() -> Value {
    json!({
        "decision":"survived", "proof_type":"reachability_trace", "rejection_reason":null,
        "evidence":[hop("driver.rs", [2,2], "main"), hop("one.rs", [1,1], "total")]
    })
}

fn read_transcript(path: &std::path::Path) -> Vec<Value> {
    let data = fs::read_to_string(path).unwrap();
    assert!(!data.contains("api_key"));
    assert!(!data.contains("ambient-token"));
    assert!(!data.contains("turn_state"));
    assert!(!data.contains("fixture-openai-key"));
    assert!(!data.contains("diff --git"));
    assert!(!data.contains("PRIVATE_SCOPE_MARKER"));
    data.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn private_transcript_preserves_the_actual_malformed_reply_and_report_without_cache() {
    let repo = candidate_fixture();
    let output = TempRepo::new("logs");
    let path = output.path().join("review.jsonl");
    fs::write(repo.path().join("scope.md"), "PRIVATE_SCOPE_MARKER").unwrap();
    let args = [
        "--transcript",
        path.to_str().unwrap(),
        "--no-cache",
        "--pr-context",
        "scope.md",
    ];
    let mut bad = candidate([1, 1]);
    bad.as_object_mut().unwrap().remove("severity");
    bad["initial_evidence"] = json!("provider echoed fixture-openai-key");
    let malformed = json!({"candidates":[bad]}).to_string();
    reply_with_candidates(&repo, &malformed);
    let report = review(&repo, &args, 3);
    let entries = read_transcript(&path);
    assert_eq!(entries[0]["command"], "run");
    assert_eq!(entries[0]["head_sha"], report["target"]["head_sha"]);
    let critic = entries
        .iter()
        .find(|e| e["stage"] == "shard_critic_0" && e["event"] == "response")
        .unwrap();
    assert_eq!(critic["source"], "provider");
    assert_eq!(
        critic["text"],
        malformed.replace("fixture-openai-key", "[REDACTED]")
    );
    assert_eq!(entries.last().unwrap()["report"], report);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);

    // A later run must not overwrite the original or start inference.
    take_requests(repo.path());
    let existing = invoke(&repo, &args);
    assert_eq!(existing.status.code(), Some(2));
    assert_eq!(read_transcript(&path), entries);
    assert!(take_requests(repo.path()).is_empty());
}

#[test]
fn session_rechecks_prior_blockers_even_if_critics_find_nothing() {
    let repo = candidate_fixture();
    let state = TempRepo::new("session");
    let run = |r: &TempRepo, args: &[&str], code: i32| {
        let output = inference_command(r, "run", args)
            .env("XDG_STATE_HOME", state.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        if code == 2 {
            return Value::Null;
        }
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let answer = |reply: Value| {
        let event = json!({"type":"result","text":reply.to_string(),"tool_calls":0});
        fs::write(repo.path().join("decision"), format!("{event}\n")).unwrap();
    };
    answer(trace_proof());
    let initial = run(&repo, &[], 1);
    let id = initial["session_id"].as_str().unwrap();
    let flags = ["--rereview", id];
    let rollouts = state.path().join("kantei/rollouts");
    let diagnostic = rollouts.join("diagnostic.jsonl");
    let custom = run(&repo, &["--transcript", diagnostic.to_str().unwrap()], 1);
    assert!(custom["session_id"].is_null());
    take_requests(repo.path());
    run(&repo, &flags, 2);
    run(&repo, &["--rereview", "../escape"], 2);
    run(&repo, &["--rereview", id, "--base", "HEAD^"], 2);
    run(&fixture(20), &flags, 2);
    assert!(take_requests(repo.path()).is_empty());

    let dir = repo.path();
    fs::write(
        dir.join("one.rs"),
        "// moved\npub fn total() -> u32 { 20 }\n",
    )
    .unwrap();
    run_git(dir, &["commit", "-m", "attempt", "one.rs"]);
    run(&repo, &["--rereview", "diagnostic"], 2);
    assert!(take_requests(dir).is_empty());
    reply_with_candidates(&repo, r#"{"candidates":[]}"#);
    let mut moved = trace_proof();
    moved["evidence"][1]["lines"] = json!([2, 2]);
    answer(moved);
    let still = run(&repo, &flags, 1);
    assert_eq!(still["target"]["base_sha"], initial["target"]["head_sha"]);
    assert_eq!(still["blocking_findings"][0]["lines"], json!([2, 2]));
    assert_eq!(still["rereview"]["checks"][0]["outcome"], "F-001");
    assert_ne!(still["session_id"], id);
    let requests = take_requests(dir);
    assert!(requests.iter().any(|r| {
        let input = r["stage_input"].as_str().unwrap_or_default();
        input.contains("wrong result")
            && input.contains("driver.rs")
            && input.contains("returns the wrong value")
    }));
    assert!(
        !requests
            .iter()
            .any(|r| r["user_input"].as_str().unwrap().contains("two.rs"))
    );
    answer(
        json!({"decision":"rejected","rejection_reason":"unverified_trace","notes":"missing evidence"}),
    );
    // Legacy default rollouts used a timestamp, short head and PID.
    let mut rows = read_transcript(&diagnostic);
    let start = &mut rows[0];
    start.as_object_mut().unwrap().remove("session_id");
    start.as_object_mut().unwrap().remove("repository");
    let legacy = format!(
        "{}-run-{:.12}-42",
        start["started_at"].as_str().unwrap().replace(':', "-"),
        start["head_sha"].as_str().unwrap()
    );
    let end = rows.last_mut().unwrap();
    end["report"].as_object_mut().unwrap().remove("session_id");
    fs::write(
        rollouts.join(format!("{legacy}.jsonl")),
        format!("{}\n{}\n", rows.first().unwrap(), rows.last().unwrap()),
    )
    .unwrap();
    let partial = run(&repo, &["--rereview", &legacy], 3);
    assert_eq!(partial["rereview"]["checks"][0]["outcome"], "unverified");
    run(
        &repo,
        &["--rereview", partial["session_id"].as_str().unwrap()],
        2,
    );
    fs::write(dir.join("one.rs"), "pub fn total() -> u32 { 0 }\n").unwrap();
    run_git(dir, &["add", "one.rs"]);
    answer(
        json!({"decision":"rejected","rejection_reason":"unreachable","notes":"total now always returns 0"}),
    );
    let fixed = run(
        &repo,
        &[
            "--staged",
            "--rereview",
            still["session_id"].as_str().unwrap(),
        ],
        0,
    );
    assert_eq!(fixed["rereview"]["checks"][0]["outcome"], "R-001");
    assert_eq!(
        fixed["rejected_findings"][0]["notes"],
        "total now always returns 0"
    );
}

#[test]
fn default_rollouts_record_the_contract_usage_and_malformed_answer_in_private_state() {
    let repo = fixture(5);
    let home = TempRepo::new("state-home");
    let state = home.path().join("state");
    fs::write(repo.path().join("bun"), r#"#!/bin/sh
IFS= read -r request
echo '{"type":"usage","usage":{"input_tokens":200,"input_tokens_details":{"cached_tokens":120},"output_tokens":8}}'
echo '{"type":"result","text":"malformed fixture-openai-key","tool_calls":0}'
"#).unwrap();

    for command in ["run", "challenge"] {
        let mut cmd = inference_command(&repo, command, &["--format", "json"]);
        cmd.env("HOME", home.path());
        let root = if command == "run" {
            cmd.env("XDG_STATE_HOME", &state).arg("--no-cache");
            state.clone()
        } else {
            cmd.env("XDG_STATE_HOME", "relative");
            home.path().join(".local/state")
        };
        let dir = root.join("kantei/rollouts");
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        assert!(String::from_utf8_lossy(&output.stderr).contains(path.to_str().unwrap()));
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        let rows = read_transcript(&path);
        assert_eq!(rows[0]["command"], command);
        let request = rows
            .iter()
            .find(|r| {
                r["event"] == "request"
                    && r["response_schema"]["properties"]["candidates"].is_object()
            })
            .unwrap();
        assert_eq!(request["service_tier"], "default");
        let stage = &request["stage"];
        let turn = rows
            .iter()
            .find(|r| r["stage"] == *stage && r["event"] == "turn")
            .unwrap();
        assert_eq!(turn["input_tokens"], 200);
        assert_eq!(turn["cached_input_tokens"], 120);
        assert_eq!(turn["output_tokens"], 8);
        assert!(
            rows.iter()
                .any(|r| r["stage"] == *stage && r["text"] == "malformed [REDACTED]")
        );
        assert_eq!(rows.last().unwrap()["report"], report);

        assert_eq!(cmd.output().unwrap().status.code(), Some(3));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(
            cmd.arg("--no-transcript").output().unwrap().status.code(),
            Some(3)
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    }
}

#[test]
fn unavailable_state_does_not_fail_or_write_into_the_reviewed_checkout() {
    let repo = fixture(5);
    let outside = TempRepo::new("outside");
    let alias = outside.path().join("state");
    std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
    let mut cmd = inference_command(&repo, "run", &["--no-cache"]);
    let output = cmd
        .env("XDG_STATE_HOME", alias.join("new"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("outside"));
    assert!(!repo.path().join("new").exists());

    let path = outside.path().join("conflict.jsonl");
    let conflict = cmd
        .arg("--transcript")
        .arg(&path)
        .arg("--no-transcript")
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
    assert!(!path.exists());
}

#[test]
fn transcript_records_cached_and_standalone_results() {
    let repo = fixture(20);
    let output = TempRepo::new("logs");
    let cached = output.path().join("cached.jsonl");
    let standalone = output.path().join("challenge.jsonl");
    review(&repo, &[], 0);
    let report = review(&repo, &["--transcript", cached.to_str().unwrap()], 0);
    assert_eq!(report["usage"]["stage_calls"], 0);
    let entries = read_transcript(&cached);
    assert_eq!(entries.iter().filter(|e| e["source"] == "cache").count(), 2);

    let (proposal, defense) = challenge_replies();
    mock_challenge(&repo, &proposal, &defense);
    let report = inferred_json(
        &repo,
        "challenge",
        &["--transcript", standalone.to_str().unwrap()],
        0,
    );
    let entries = read_transcript(&standalone);
    assert_eq!(entries[0]["command"], "challenge");
    assert_eq!(entries.last().unwrap()["report"], report);
    let replies: Vec<_> = entries.iter().filter_map(|e| e["text"].as_str()).collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(serde_json::from_str::<Value>(replies[1]).unwrap(), defense);
}

#[test]
fn transcript_cannot_write_through_a_checkout_alias_or_replace_decisions() {
    let repo = fixture(20);
    let output = TempRepo::new("logs");
    let alias = output.path().join("alias");
    std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
    let inside = alias.join("untouched.jsonl");
    let invalid = invoke(&repo, &["--transcript", inside.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("outside"));
    assert!(!inside.exists());
    let same = output.path().join("shared");
    let name = same.to_str().unwrap();
    let conflict = invoke(&repo, &["--transcript", name, "--decision-log", name]);
    assert_eq!(conflict.status.code(), Some(2));
    assert!(!same.exists());
    assert!(take_requests(repo.path()).is_empty());
}

#[test]
fn malformed_candidate_keeps_valid_siblings_without_completing_or_caching_the_shard() {
    let repo = candidate_fixture();
    let mut missing = candidate([1, 1]);
    missing.as_object_mut().unwrap().remove("severity");
    let mut invalid = candidate([1, 1]);
    invalid["severity"] = json!("high");
    for bad in [missing, invalid] {
        let response = json!({"candidates":[bad, candidate([1, 1])]});
        reply_with_candidates(&repo, &response.to_string());
        let report = decide(&repo, trace_proof(), &["--decision-log", "log"], 3);
        assert_eq!(report["verdict"], "incomplete");
        assert_eq!(report["coverage"]["shards_completed"], 0);
        let diags = report["coverage"]["stage_diagnostics"].as_array().unwrap();
        let diag = diags
            .iter()
            .find(|d| d["stage"] == "shard_critic_0")
            .unwrap();
        let msg = diag["message"].as_str().unwrap();
        assert!(
            msg.contains("candidates[0]") && msg.contains("severity"),
            "{msg}"
        );
        assert_eq!(report["blocking_findings"].as_array().unwrap().len(), 1);
        assert_eq!(report["blocking_findings"][0]["severity"], "P1");
        assert_eq!(report["blocking_findings"][0]["proof"]["verified"], true);
        assert!(!repo.path().join("log").exists());
    }
    reply_with_candidates(&repo, r#"{"candidates":[]}"#);
    let final_report = review(&repo, &[], 0);
    assert_eq!(final_report["coverage"]["shards_completed"], 1);
    assert_eq!(final_report["usage"]["stage_calls"], 1);
}

fn two_shard_fixture() -> TempRepo {
    let repo = fixture(280);
    fs::write(
        repo.path().join("bun"),
        r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *'"backend":"claude"'*) ;;
  *Candidate\ \#*) cat "$HOME/decision"; exit;;
  *'-s0"'*) cat "$HOME/shard"; exit;;
  *'-s1"'*) cat "$HOME/second"; exit;;
  *'-xbound"'*) cat "$HOME/cross"; exit;;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#,
    )
    .unwrap();
    repo
}

fn critic_reply(candidates: Value) -> String {
    let text = json!({"candidates": candidates}).to_string();
    format!("{}\n", json!({"type":"result","text":text,"tool_calls":0}))
}

#[test]
fn rate_limit_cannot_erase_another_critics_evidence_or_failure() {
    let repo = two_shard_fixture();
    let limited = r#"{"type":"error","message":"HTTP 429"}"#;
    let valid = candidate([1, 1]);
    let partial = critic_reply(json!([valid, {}]));
    let invalid = critic_reply(json!([{}]));
    let complete = critic_reply(json!([valid]));
    let empty = critic_reply(json!([]));
    let flags = [
        "--no-cache",
        "--fallback-backend",
        "claude",
        "--claude-bin",
        "bun",
    ];
    for (shard, cross, blockers) in [
        (partial.as_str(), limited, 1),
        (limited, &partial, 1),
        (limited, &complete, 1),
        (invalid.as_str(), &empty, 0),
    ] {
        write_files(
            repo.path(),
            &[("shard", shard), ("second", limited), ("cross", cross)],
        );
        let report = decide(&repo, trace_proof(), &flags, 3);
        assert_eq!(report["routing"]["backend"], "openai");
        assert_eq!(report["coverage"]["shards_completed"], 0);
        assert_eq!(
            report["blocking_findings"].as_array().unwrap().len(),
            blockers
        );
    }
    write_files(repo.path(), &[("shard", &empty), ("cross", limited)]);
    assert_eq!(review(&repo, &flags, 3)["coverage"]["shards_completed"], 1);
}

#[test]
fn only_one_complete_answer_can_clear_a_shard() {
    let repo = candidate_fixture();
    for text in [
        r#"{"candidates":[]} {"candidates":["#,
        r#"{"candidates":[]} {"candidates":[]}"#,
        "Example: {\"candidates\":[]}\nActual answer:",
    ] {
        reply_with_candidates(&repo, text);
        let report = review(&repo, &["--no-cache"], 3);
        assert_eq!(report["coverage"]["shards_completed"], 0);
    }
    let mut valid = candidate([1, 1]);
    valid["summary"] = json!("expected \"}\" before ```");
    let response = json!({"candidates":[valid]});
    reply_with_candidates(&repo, &format!("```json\n{response}\n```\n"));
    let report = decide(&repo, trace_proof(), &[], 1);
    assert_eq!(report["blocking_findings"][0]["summary"], valid["summary"]);
}

#[test]
fn malformed_cross_boundary_reply_is_not_a_budget_only_warning() {
    let repo = fixture(280);
    fs::write(repo.path().join("bun"), r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *-xbound*) echo '{"type":"result","text":"{}","tool_calls":1,"budget_exhausted":true}';;
  *) printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}';;
esac
"#).unwrap();
    let report = review(&repo, &[], 3);
    assert_eq!(report["coverage"]["shards_completed"], 2);
    let stages = report["coverage"]["stage_diagnostics"].as_array().unwrap();
    assert!(
        stages
            .iter()
            .any(|d| d["stage"] == "xbound_critic" && d["status"] == "error")
    );
}

#[test]
fn falsifier_gets_its_role_and_rules_without_critic_roles() {
    let repo = candidate_fixture();
    let dir = repo.path();
    fs::write(dir.join("AGENTS.md"), "Use the shared entry point.").unwrap();
    run_git(dir, &["add", "AGENTS.md"]);
    run_git(dir, &["commit", "-m", "set project rules"]);
    decide(&repo, trace_proof(), &["--base", "HEAD^^"], 1);
    let prompts = take_requests(dir);
    let request = prompts
        .iter()
        .find(|r| r["response_schema"]["properties"]["proof_type"].is_object())
        .unwrap();
    let location = &request["response_schema"]["properties"]["evidence"]["items"];
    for key in ["file", "lines", "symbol", "step"] {
        assert!(
            location["required"]
                .as_array()
                .unwrap()
                .contains(&json!(key))
        );
    }
    let input = request["user_input"].as_str().unwrap();
    assert_eq!(
        request["role_instructions"],
        include_str!("../prompts/falsifier.md")
    );
    assert!(input.contains("Use the shared entry point."));
    let shard = prompts
        .iter()
        .find(|r| r["role_instructions"] == include_str!("../prompts/blocking.md"))
        .unwrap();
    assert_eq!(request["user_input"], shard["user_input"]);
    assert_eq!(request["cache_key"], shard["cache_key"]);
    assert!(
        request["stage_input"]
            .as_str()
            .unwrap()
            .contains("wrong result")
    );
    assert!(!input.contains("wrong result"));
}

#[test]
fn critic_end_suffix_is_recovered_before_verification_and_advisory_output() {
    let repo = candidate_fixture();
    // The advisory critic can still cite the deleted file at base.
    run_git(repo.path(), &["rm", "two.rs"]);
    let src = fs::read_to_string(repo.path().join("one.rs")).unwrap();
    fs::write(
        repo.path().join("one.rs"),
        src.replace("u32 = 10;", "u32 = 20;"),
    )
    .unwrap();
    run_git(repo.path(), &["commit", "-am", "update constants"]);
    set_candidate(&repo, [12, 13255]);
    let advisory = json!({
        "doc_and_wording_findings":[
            {"file":"two.rs","lines":[12,14255],"summary":"stale"},
            {"file":"one.rs","lines":[12,99999],"summary":"no valid prefix"}
        ],
        "perf_findings":[{"file":"one.rs","lines":[12,1531415926535984u64],
            "kind":"full_pass_rescan","hot_path":"render","summary":"scan","suggested_fix":"cache"}],
        "test_quality_findings":[{"file":"two.rs","lines":[12,1601],
            "kind":"tautological_test","test_name":"test","summary":"tautology","suggested_fix":"delete"}],
        "bloat_candidates":[{"file":"one.rs","lines":[12,171851],
            "kind":"project_rule","rationale":"reuse","estimated_loc_saved":2}]
    });
    let event = json!({"type":"result","text":advisory.to_string(),"tool_calls":0});
    fs::write(repo.path().join("advisory"), format!("{event}\n")).unwrap();
    let mut proof = trace_proof();
    proof["evidence"] = json!([hop("one.rs", [12, 12], "EXPECTED_RESULT_10")]);
    let report = decide(&repo, proof, &[], 1);
    assert!(take_requests(repo.path()).iter().any(|req| {
        req["stage_input"]
            .as_str()
            .and_then(|s| s.split_once("one.rs:12-13"))
            .is_some_and(|(_, tail)| !tail.starts_with(char::is_numeric))
    }));
    assert_eq!(report["blocking_findings"][0]["lines"], json!([12, 13]));
    assert_eq!(
        report["doc_and_wording_findings"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        report["doc_and_wording_findings"][0]["lines"],
        json!([12, 14])
    );
    assert_eq!(report["perf_findings"][0]["lines"], json!([12, 15]));
    assert_eq!(report["test_quality_findings"][0]["lines"], json!([12, 16]));
    assert!(
        report["bloat_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["source"] == "advisory_critic" && row["lines"] == json!([12, 17]))
    );
}

#[test]
fn verified_trace_must_cover_a_real_head_location() {
    let repo = candidate_fixture();
    for (lines, evidence) in [
        ([90, 91], hop("driver.rs", [2, 2], "main")),
        ([1, 22], hop("one.rs", [1, 1], "total")),
        ([1, 12255], hop("one.rs", [1, 1], "total")),
        ([1, 1], hop("one.rs", [1, 3255], "total")),
        ([0, 1], hop("one.rs", [1, 1], "total")),
        ([2, 1], hop("one.rs", [1, 2], "total")),
        ([1, 1], hop("driver.rs", [2, 2], "main")),
        ([1, 1], hop("one.rs", [12, 12], "EXPECTED_RESULT_10")),
        ([1, 1], hop("one.rs", [1, 1], "state")),
        ([1, 1], hop("one.rs", [1, 1], "")),
        ([1, 1], hop("one.rs", [1, 1], "error()")),
    ] {
        set_candidate(&repo, lines);
        let mut proof = trace_proof();
        proof["evidence"] = json!([evidence]);
        let report = decide(&repo, proof, &["--no-cache"], 0);
        assert_eq!(
            report["rejected_findings"][0]["rejection_reason"], "unverified_trace",
            "{lines:?} {evidence}"
        );
    }
    // A blocker caused by deletion must be reported on a surviving caller.
    run_git(repo.path(), &["rm", "one.rs"]);
    run_git(repo.path(), &["commit", "-m", "drop implementation"]);
    let mut proof = trace_proof();
    proof["evidence"] = json!([hop("driver.rs", [2, 2], "main")]);
    let report = decide(&repo, proof, &["--no-cache"], 0);
    assert_eq!(
        report["rejected_findings"][0]["rejection_reason"],
        "unverified_trace"
    );
}

#[test]
fn invalid_span_cannot_suppress_a_valid_cross_boundary_finding() {
    let repo = two_shard_fixture();
    let mut valid = candidate([1, 1]);
    valid["file"] = json!("./one.rs");
    write_files(
        repo.path(),
        &[
            ("cross", &critic_reply(json!([valid]))),
            ("second", &critic_reply(json!([]))),
        ],
    );
    for invalid in [[2, 1], [1, 282], [0, 1]] {
        write_files(
            repo.path(),
            &[("shard", &critic_reply(json!([candidate(invalid)])))],
        );
        let report = decide(&repo, trace_proof(), &["--no-cache"], 1);
        assert_eq!(report["coverage"]["shards_completed"], 2);
        assert_eq!(report["blocking_findings"][0]["lines"], json!([1, 1]));
        assert_eq!(
            report["rejected_findings"][0]["rejection_reason"],
            "unverified_trace"
        );
    }
}

#[test]
fn trace_checks_local_fields_and_bindings_in_the_pinned_span() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(
        dir,
        &[(
            "one.rs",
            concat!(
                "pub fn total() -> u32 {\n",
                "    let row = client::current();\n",
                "    let hint = \"cache_key\";\n",
                "    // wrong_name\n",
                "    let file_path_hint = hint.len();\n",
                "    let byte_count = row\n",
                "        .file_path.len();\n",
                "    (file_path_hint + byte_count) as u32\n",
                "}\n",
                "fn other() { let unrelated = 0; }\n",
            ),
        )],
    );
    run_git(dir, &["commit", "-am", "count path bytes"]);
    write_files(
        dir,
        &[("one.rs", "pub fn total() { let wrong_name = 0; }\n")],
    );
    for (lines, symbol, exit) in [
        ([1, 9], "file_path", 1),
        ([1, 1], "file_path", 1),
        ([6, 7], "row.file_path", 1),
        ([6, 6], "byte_count", 1),
        ([1, 5], "file_path", 0),
        ([1, 9], "wrong_name", 0),
        ([1, 9], "cache_key", 0),
        ([1, 9], "unrelated", 0),
        ([6, 7], "other.file_path", 0),
        ([7, 7], "row.file_path", 0),
        ([1, 90], "file_path", 0),
    ] {
        let mut proof = trace_proof();
        proof["evidence"]
            .as_array_mut()
            .unwrap()
            .push(hop("one.rs", lines, symbol));
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn trace_allows_named_definition_start_but_not_other_nonoverlapping_lines() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(
        dir,
        &[(
            "one.rs",
            concat!(
                "pub fn total() -> u32 {\n",
                "    let row = current(); log(row.file_count);\n",
                "    row.file_count\n",
                "}\n",
                "fn other() {}\n",
            ),
        )],
    );
    run_git(dir, &["commit", "-am", "use the current count"]);
    set_candidate(&repo, [3, 3]);
    for (lines, symbol, exit) in [
        ([1, 1], "total", 1),
        ([1, 1], "row", 1),
        ([1, 1], "row.file_count", 1),
        ([1, 1], "log", 0),
        ([3, 3], "other", 0),
        ([1, 2], "total", 0),
        ([2, 2], "total", 0),
        ([1, 1], "", 0),
        ([5, 5], "other", 0),
    ] {
        let mut proof = trace_proof();
        proof["evidence"] = json!([hop("one.rs", lines, symbol)]);
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn trace_checks_svelte_script_and_template_expressions_outside_the_graph() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(
        dir,
        &[
            (".kagami.toml", "ignore = ['Row.svelte']\n"),
            (
                "Row.svelte",
                concat!(
                    "<script lang=\"ts\">\n",
                    "  const value: number = row.count;\n",
                    "  const label = 'row.title';\n",
                    "</script>\n",
                    "<!-- <script>row.old</script> -->\n",
                    "<div title=\"{row.title}\">row.description {\n",
                    "  row\n",
                    "    .detail}</div>\n",
                    "<style> .row { color:green } </style>\n",
                    "<div title=\"<script>row.tip</script>\"></div>\n",
                    "{#each rows as row (row.key)}<b>{row.name}</b>{/each}\n",
                ),
            ),
        ],
    );
    run_git(dir, &["add", ".kagami.toml", "Row.svelte"]);
    run_git(dir, &["commit", "-m", "show a row"]);
    for (lines, symbol, exit) in [
        ([2, 2], "row.count", 1),
        ([6, 6], "row.title", 1),
        ([7, 8], "row.detail", 1),
        ([8, 8], "row.detail", 0),
        ([3, 3], "row.title", 0),
        ([5, 5], "row.old", 0),
        ([6, 6], "row.description", 0),
        ([9, 9], "color", 0),
        ([10, 10], "row.tip", 0),
        ([11, 11], "row.key", 1),
        ([11, 11], "row.name", 1),
    ] {
        let mut proof = trace_proof();
        proof["evidence"][0] = hop("Row.svelte", lines, symbol);
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn trace_verifies_symbols_even_when_kagami_ignores_the_source() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(
        dir,
        &[
            (".kagami.toml", "ignore = ['one.rs']\n"),
            ("one.rs", "pub fn total() -> u32 { row.state }\n"),
        ],
    );
    run_git(dir, &["add", ".kagami.toml", "one.rs"]);
    run_git(dir, &["commit", "-m", "exclude generated code from graph"]);
    for (field, exit) in [("row.missing", 0), ("row.state", 1)] {
        let mut proof = trace_proof();
        proof["evidence"][1] = hop("one.rs", [1, 1], field);
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn trace_checks_just_settings_and_variables_without_weakening_recipe_proof() {
    let repo = candidate_fixture();
    let dir = repo.path();
    let file = "Justfile";
    let source = "set shell := [\"sh\", \"-c\"]\nbuild-dir := 'target'\ncheck:\n    echo ok\n";
    write_files(dir, &[(file, source)]);
    run_git(dir, &["add", file]);
    run_git(dir, &["commit", "-m", "configure build shell"]);
    write_files(dir, &[(file, "set dotenv-load\n")]);
    for (line, symbol, exit) in [
        (1, "", 1),
        (1, "shell", 1),
        (1, "dotenv-load", 0),
        (2, "build-dir", 1),
        (2, "dir", 0),
        (2, "shell", 0),
        (3, "check", 1),
        (4, "", 0),
    ] {
        let lines = [line, line];
        let mut cand = candidate(lines);
        cand["file"] = json!(file);
        reply_with_candidates(&repo, &json!({"candidates":[cand]}).to_string());
        let mut proof = trace_proof();
        proof["evidence"] = json!([hop(file, lines, symbol)]);
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn trace_verifies_qualified_uses_in_rust_macros() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(
        dir,
        &[(
            "one.rs",
            concat!(
                "pub fn total() {\n",
                "    println!(\"other.proof.verified {}\", f.proof\n",
                "        .verified);\n",
                "}\n",
            ),
        )],
    );
    run_git(dir, &["commit", "-am", "log proof status"]);
    set_candidate(&repo, [3, 3]);
    for (lines, symbol, exit) in [
        ([2, 3], "f.proof.verified", 1),
        ([3, 3], "f.proof.verified", 0),
        ([2, 3], "other.proof.verified", 0),
        ([2, 3], "proof.verified", 0),
    ] {
        let mut proof = trace_proof();
        proof["evidence"] = json!([hop("one.rs", lines, symbol)]);
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn only_explicit_trace_locations_are_checked() {
    let repo = candidate_fixture();
    let mut proof = trace_proof();
    proof["evidence"][1]["step"] =
        json!("misreads a citation such as Component.svelte:3 (row.status)");
    let report = decide(&repo, proof.clone(), &[], 1);
    let verified = report["blocking_findings"][0]["proof"]["evidence"]
        .as_str()
        .unwrap();
    assert!(verified.contains("one.rs:1 (total) misreads a citation"));
    assert!(verified.contains("checked 2 hop(s), 2 symbol(s) verified"));
    proof["evidence"][0] = hop("Component.svelte", [3, 3], "row.status");
    let rejected = decide(&repo, proof, &[], 0);
    assert_eq!(
        rejected["rejected_findings"][0]["rejection_reason"],
        "unverified_trace"
    );
}

#[test]
fn qualified_typescript_fields_cannot_disappear_into_line_only_proof() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(
        dir,
        &[(
            "view.ts",
            "export function view(row: Row) { return row?.state ?? row.$fallback; }\n",
        )],
    );
    run_git(dir, &["add", "view.ts"]);
    run_git(dir, &["commit", "-m", "use optional state"]);
    for (field, exit) in [
        ("row?.missing", 0),
        ("row?.state", 1),
        ("row.$missing", 0),
        ("row.$fallback", 1),
    ] {
        let mut proof = trace_proof();
        proof["evidence"][0] = hop("view.ts", [1, 1], field);
        decide(&repo, proof, &["--no-cache"], exit);
    }
}

#[test]
fn sparse_falsifier_responses_keep_their_verdicts() {
    let repo = candidate_fixture();
    let decide = |response, args: &[&str], exit| decide(&repo, response, args, exit);
    let rejection = decide(
        serde_json::json!({
            "decision":"rejected", "notes":null, "proof_type":null, "evidence":null,
            "rejection_reason":"intentional_pr_scope"
        }),
        &[],
        0,
    );
    assert_eq!(
        rejection["rejected_findings"][0]["rejection_reason"],
        "intentional_pr_scope"
    );

    let trace = decide(trace_proof(), &[], 1);
    assert_eq!(
        trace["blocking_findings"][0]["proof"]["type"],
        "reachability_trace"
    );
    assert_eq!(trace["blocking_findings"][0]["proof"]["verified"], true);
    let uncited = decide(
        serde_json::json!({
            "decision":"survived", "proof_type":"reachability_trace",
            "evidence":"caller receives the wrong value"
        }),
        &[],
        3,
    );
    assert_eq!(
        uncited["rejected_findings"][0]["rejection_reason"],
        "unverified_trace"
    );

    let invalid = decide(
        serde_json::json!({
            "decision":"survived", "proof_type":"unknown", "evidence":[]
        }),
        &[],
        3,
    );
    assert!(
        invalid["rejected_findings"][0]["notes"]
            .as_str()
            .unwrap()
            .contains("proof_type")
    );
}

#[test]
fn divergent_head_never_enters_review_or_advances_the_growth_baseline() {
    let repo = fixture(20);
    let dir = repo.path();
    let add_change = |lines: usize| {
        write_files(dir, &[("feature.rs", &"// feature\n".repeat(lines))]);
        run_git(dir, &["add", "feature.rs"]);
        run_git(dir, &["commit", "-m", "feature"]);
    };
    add_change(30);
    let first = review(&repo, &["--decision-log", "log"], 0);
    let base = first["target"]["base_sha"].as_str().unwrap();
    let head = first["target"]["head_sha"].as_str().unwrap();
    let args = ["--base", base, "--decision-log", "log"];
    let saved = fs::read(dir.join("log")).unwrap();
    take_requests(dir);

    run_git(dir, &["checkout", "--detach", "HEAD~2"]);
    add_change(29);
    let out = invoke(&repo, &args);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains(base) && error.contains(&run_git(dir, &["rev-parse", "HEAD"])));
    assert!(out.stdout.is_empty());
    assert!(take_requests(dir).is_empty());
    assert_eq!(fs::read(dir.join("log")).unwrap(), saved);

    // The next valid round compares against +30, not a reverse diff.
    run_git(dir, &["checkout", "--detach", head]);
    add_change(29);
    let report = review(&repo, &args, 0);
    assert_eq!(
        report["diff_metrics"]["round_change"]["prod_net_loc_delta"],
        -1
    );
    assert_eq!(report["verdict"], "clean");
}

#[test]
fn growth_uses_adjacent_rounds_and_counts_same_file_rewrites_separately() {
    let repo = candidate_fixture();
    let dir = repo.path();
    let replace = |file: &str, prefix: &str, count: usize| {
        let body = (0..count)
            .map(|n| format!("pub const {prefix}_{n}: u32 = {n};\n"))
            .collect::<String>();
        write_files(dir, &[(file, &body)]);
        run_git(dir, &["commit", "-am", prefix]);
    };
    let first_body = format!("pub fn total() -> u32 {{ 1 }}\n{}", "// first\n".repeat(19));
    write_files(dir, &[("one.rs", &first_body)]);
    run_git(dir, &["commit", "-am", "first"]);
    let first = decide(&repo, trace_proof(), &["--decision-log", "log"], 1);
    let base = first["target"]["base_sha"].as_str().unwrap();
    let args = ["--base", base, "--decision-log", "log"];
    // Gross additions grow by 115%, net by exactly 15%. Neither replacing
    // 20 lines nor reaching (not exceeding) the limit should pause fixes.
    replace("two.rs", "SECOND", 23);
    let second = review(&repo, &args, 1);
    let delta = &second["diff_metrics"]["round_change"];
    assert_eq!(delta["prior_prod_lines_added"], 20);
    assert_eq!(delta["prod_net_loc_delta"], 3);
    assert_eq!(delta["replacement_lines"], 20);
    assert_eq!(delta["redesign_required"], false);
    assert_eq!(second["verdict"], "blocking");

    // +6 is over 15% of the first +20, but not of the preceding +43.
    replace("two.rs", "THIRD", 29);
    let third = review(&repo, &args, 1);
    let delta = &third["diff_metrics"]["round_change"];
    assert_eq!(delta["prior_prod_lines_added"], 43);
    assert_eq!(delta["prod_net_loc_delta"], 6);
    assert_eq!(delta["replacement_lines"], 23);
    assert_eq!(delta["repeated_rewrites"], json!(["two.rs"]));
    assert_eq!(third["verdict"], "blocking");
}

#[test]
fn growth_after_a_clean_round_pauses_with_or_without_new_blockers() {
    let repo = candidate_fixture();
    reply_with_candidates(&repo, r#"{"candidates":[]}"#);
    let first = review(&repo, &["--decision-log", "log"], 0);
    let log = fs::read(repo.path().join("log")).unwrap();
    let base = first["target"]["base_sha"].as_str().unwrap();
    write_files(repo.path(), &[("two.rs", &"// added\n".repeat(90))]);
    run_git(repo.path(), &["commit", "-am", "expand"]);
    let report = review(&repo, &["--base", base, "--decision-log", "log"], 1);
    let change = &report["diff_metrics"]["round_change"];
    assert_eq!(change["prod_net_loc_delta"], 70);
    assert_eq!(change["prior_blockers"], 0);
    assert_eq!(change["redesign_required"], true);
    assert_eq!(report["blocking_findings"], json!([]));
    assert_eq!(report["verdict"], "redesign_required");

    fs::write(repo.path().join("log"), log).unwrap();
    set_candidate(&repo, [1, 1]);
    let args = ["--base", base, "--decision-log", "log", "--no-cache"];
    let blocking = decide(&repo, trace_proof(), &args, 1);
    assert_eq!(blocking["blocking_findings"][0]["summary"], "wrong result");
    assert_eq!(blocking["verdict"], "redesign_required");
}

#[test]
fn private_review_inputs_cannot_enter_the_reviewed_snapshots() {
    let repo = fixture(2);
    let dir = repo.path();
    let log = r#"{"schema_version":"kantei.decision-log.v1","rounds":0,"entries":[]}"#;
    write_files(dir, &[("private/log", log)]);
    let out = invoke(&repo, &["--working-tree", "--decision-log", "private/log"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--decision-log is in the review"));
    // Even an unchanged file can be read by the reviewer's lookup tools.
    run_git(dir, &["add", "private/log"]);
    run_git(dir, &["commit", "-m", "accidentally tracked log"]);
    run_git(dir, &["commit", "--allow-empty", "-m", "unchanged log"]);
    let tracked = invoke(
        &repo,
        &["--repo", "private", "--decision-log", "private/log"],
    );
    assert_eq!(tracked.status.code(), Some(2), "{tracked:?}");
    assert_eq!(fs::read_to_string(dir.join("private/log")).unwrap(), log);
    assert!(
        !fs::read_dir(dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("request-"))
    );
}

#[test]
fn growth_after_a_blocking_round_runs_both_assessments_and_keeps_new_blockers() {
    let repo = candidate_fixture();
    let dir = repo.path();
    let first = decide(&repo, trace_proof(), &["--decision-log", "log"], 1);
    assert_eq!(first["blocking_findings"][0]["summary"], "wrong result");
    let base = first["target"]["base_sha"].as_str().unwrap();
    write_files(dir, &[("fix.rs", &"// expanded\n".repeat(20))]);
    run_git(dir, &["add", "fix.rs"]);
    run_git(dir, &["commit", "-m", "expand"]);
    let log = fs::read(dir.join("log")).unwrap();
    let args = ["--base", base, "--decision-log", "log"];
    let report = review(&repo, &args, 1);
    assert_eq!(report["verdict"], "redesign_required");
    assert_eq!(report["diff_metrics"]["round_change"]["prior_blockers"], 1);
    assert_eq!(report["blocking_findings"][0]["summary"], "wrong result");
    assert_eq!(report["coverage"]["shards_completed"], 1);
    assert_eq!(
        report["approach_meta"]["gate"]["reasons"],
        json!(["fix_growth"])
    );
    let (mut advisory, mut challenger) = (false, false);
    for file in fs::read_dir(dir).unwrap().flatten() {
        if file.file_name().to_string_lossy().starts_with("request-") {
            let request: Value = serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
            let prompt = request["role_instructions"].as_str().unwrap();
            // Read the metrics object independently of surrounding text
            // and layout.
            let Some((prefix, _)) = prompt.split_once("\"prior_blockers\"") else {
                continue;
            };
            assert!(prompt.contains(include_str!("../prompts/growth.md")));
            let start = prefix.rfind('{').unwrap();
            let mut objects =
                serde_json::Deserializer::from_str(&prompt[start..]).into_iter::<Value>();
            let growth = objects.next().unwrap().unwrap();
            assert_eq!(growth["prod_net_loc_delta"], 20);
            assert_eq!(growth["prior_blockers"], 1);
            let schema = &request["response_schema"]["properties"];
            advisory |= schema["bloat_candidates"].is_object();
            challenger |=
                schema["candidates"]["items"]["properties"]["proposed_alternative"].is_object();
        }
    }
    assert!(advisory && challenger);

    // An interrupted review must not advance the log.
    fs::write(dir.join("log"), &log).unwrap();
    let invalid = json!({"decision":"survived","proof_type":"unknown"});
    let mut disabled = args.to_vec();
    disabled.extend(["--no-approach", "--no-cache"]);
    let incomplete = decide(&repo, invalid, &disabled, 3);
    assert_eq!(incomplete["verdict"], "incomplete");
    assert_eq!(incomplete["approach_meta"]["status"], "disabled");
    assert_eq!(fs::read(dir.join("log")).unwrap(), log);
}

#[test]
fn legacy_growth_is_labeled_and_reviewed_even_without_a_new_blocker() {
    let repo = fixture(20);
    let log = json!({"schema_version":"kantei.decision-log.v1","rounds":1,
        "baseline_prod_loc_added":20,"last_verdict":"blocking","entries":[]});
    fs::write(repo.path().join("log"), log.to_string()).unwrap();
    let out = invoke(&repo, &["--decision-log", "log", "--format", "markdown"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let md = String::from_utf8(out.stdout).unwrap();
    assert!(md.contains("verdict: RedesignRequired"));
    assert!(md.contains("net unavailable"));
    assert!(md.contains("Stop automatic fixes"));
    assert!(md.contains("1/1 shards"));
}

#[test]
fn rolling_back_the_entire_diff_records_the_resolved_round() {
    let repo = candidate_fixture();
    let dir = repo.path();
    write_files(dir, &[("one.rs", "pub fn total() -> u32 { 2 }\n")]);
    run_git(dir, &["commit", "-am", "bug"]);
    let first = decide(&repo, trace_proof(), &["--decision-log", "log"], 1);
    let base = first["target"]["base_sha"].as_str().unwrap();
    run_git(dir, &["revert", "--no-edit", "HEAD"]);
    let report = review(&repo, &["--base", base, "--decision-log", "log"], 0);
    assert_eq!(report["usage"]["stage_calls"], 0);
    let saved: Value = serde_json::from_slice(&fs::read(dir.join("log")).unwrap()).unwrap();
    assert_eq!(saved["rounds"], 2);
    assert_eq!(saved["last_verdict"], "clean");
}

#[test]
fn claude_checkpoints_follow_the_model_behind_the_alias() {
    let repo = fixture(8);
    let dir = repo.path();
    fs::write(dir.join("bun"), r#"#!/bin/sh
IFS= read -r request
test -z "$ANTHROPIC_AUTH_TOKEN$ANTHROPIC_API_KEY" || exit 1
case "$request" in
  *'"api_key":"test"'*) ;;
  *) exit 1;;
esac
case "$request" in
  *'"CLAUDE_CODE_USE_VERTEX":"1"'*) model=vertex;;
  *'"ANTHROPIC_DEFAULT_OPUS_MODEL":"second"'*) model=second;;
  *'"ANTHROPIC_DEFAULT_OPUS_MODEL":"first"'*) model=first;;
  *) exit 1;;
esac
printf '{"type":"result","text":"{\\"candidates\\":[],\\"bloat_candidates\\":[],\\"doc_and_wording_findings\\":[{\\"file\\":\\"one.rs\\",\\"lines\\":[1,1],\\"summary\\":\\"%s\\"}],\\"perf_findings\\":[],\\"test_quality_findings\\":[]}","tool_calls":0}\n' "$model"
"#).unwrap();
    let run = |alias: &str, vertex: &str, expected: &str, calls: usize| {
        let settings = serde_json::json!({
            "model": "opus",
            "env": {
                "ANTHROPIC_API_KEY": "test",
                "ANTHROPIC_DEFAULT_OPUS_MODEL": alias,
                "CLAUDE_CODE_USE_VERTEX": vertex,
            }
        });
        write_files(
            dir,
            &[(".claude/review.settings.json", &settings.to_string())],
        );
        let report = review(
            &repo,
            &["--backend", "claude", "--claude-bin", "bun", "-p", "review"],
            0,
        );
        assert_eq!(report["doc_and_wording_findings"][0]["summary"], expected);
        assert_eq!(report["usage"]["stage_calls"], calls);
    };
    run("first", "0", "first", 2);
    run("first", "0", "first", 0);
    run("second", "0", "second", 2);
    run("second", "1", "vertex", 2);
}

#[test]
fn test_only_diff_needs_a_completed_advisory_review() {
    let repo = fixture(20);
    let dir = repo.path();
    write_files(
        dir,
        &[("one.test.ts", "const TEST_ONLY_EXPECTATION = 8;\n")],
    );
    run_git(dir, &["commit", "-am", "change test only"]);
    fs::write(
        dir.join("bun"),
        r#"#!/bin/sh
IFS= read -r request
if test -f "$HOME/advisory"; then
  cat "$HOME/advisory"
else
  echo '{"type":"error","message":"HTTP 403 Forbidden"}'
  exit 1
fi
"#,
    )
    .unwrap();

    let failed = review(&repo, &[], 3);
    assert_eq!(failed["verdict"], "incomplete");
    assert_eq!(failed["coverage"]["shards_total"], 0);
    assert_eq!(failed["usage"]["interrupted_calls"], 1);

    let reply = |text: &str| {
        let msg = serde_json::json!({"type":"result", "text":text, "tool_calls":0});
        fs::write(dir.join("advisory"), format!("{msg}\n")).unwrap();
    };
    reply(r#"{"doc_and_wording_findings":[],"perf_findings":[],"test_quality_findings":[]}"#);
    assert_eq!(review(&repo, &[], 3)["verdict"], "incomplete");
    reply(
        r#"{"doc_and_wording_findings":[],"perf_findings":[],"test_quality_findings":[],"bloat_candidates":[]}"#,
    );
    assert_eq!(review(&repo, &[], 0)["verdict"], "clean");
    assert_eq!(review(&repo, &[], 0)["usage"]["stage_calls"], 0);
}

#[test]
fn invalid_or_incomplete_advisory_replies_are_not_cached() {
    let repo = fixture(20);
    fs::write(
        repo.path().join("bun"),
        r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *'"bloat_candidates"'*) cat "$HOME/advisory"; exit;;
  *) text='{\"candidates\":[]}';;
esac
printf '{"type":"result","text":"%s","tool_calls":0}\n' "$text"
"#,
    )
    .unwrap();
    let reply = |text: &str, exhausted: bool| {
        let msg = serde_json::json!({
            "type": "result", "text": text, "tool_calls": 0, "budget_exhausted": exhausted
        });
        fs::write(repo.path().join("advisory"), format!("{msg}\n")).unwrap();
    };
    reply("not JSON", false);
    let report = review(&repo, &[], 0);
    let rows = report["coverage"]["stage_diagnostics"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|d| d["stage"] == "advisory_critic" && d["status"] == "error")
    );

    // Keep successful peers, but ask again after invalid, partial or
    // exhausted output. The tolerant parser accepts a missing channel.
    reply(r#"{"perf_findings":[]}"#, false);
    assert_eq!(review(&repo, &[], 0)["usage"]["stage_calls"], 1);
    let complete = r#"{"doc_and_wording_findings":[{"file":"one.rs","lines":[1,1],"summary":"stale"}],"perf_findings":[],"test_quality_findings":[],"bloat_candidates":[]}"#;
    for exhausted in [true, false] {
        reply(complete, exhausted);
        let retry = review(&repo, &[], 0);
        assert_eq!(retry["usage"]["stage_calls"], 1);
        assert_eq!(retry["bloat_candidates"], report["bloat_candidates"]);
    }
    let warm = review(&repo, &[], 0);
    assert_eq!(warm["usage"]["stage_calls"], 0);
    assert_eq!(warm["doc_and_wording_findings"][0]["summary"], "stale");
    assert_eq!(warm["bloat_candidates"], report["bloat_candidates"]);
    let stages = warm["coverage"]["stage_diagnostics"].as_array().unwrap();
    assert_eq!(
        stages
            .iter()
            .filter(|d| d["message"] == "reused from stage cache")
            .count(),
        2
    );

    assert_eq!(
        review(&repo, &["--max-critic-steps", "4"], 0)["usage"]["stage_calls"],
        1
    );
    assert_eq!(review(&repo, &["--no-cache"], 0)["usage"]["stage_calls"], 2);
}

#[test]
fn interrupted_turns_keep_usage_without_guessing_cache_hits() {
    let repo = fixture(280);
    fs::write(repo.path().join("bun"), r#"#!/bin/sh
IFS= read -r request
case "$request" in
  *Shard\ Blocking\ Critic*)
    echo '{"type":"usage","usage":{"inputTokens":100,"inputTokensDetails":{"cachedTokens":50}}}'
    echo '{"type":"error","message":"interrupted"}'
    exit 1;;
  *Advisory\ Critic*)
    echo '{"type":"usage","usage":{"input_tokens":25,"input_tokens_details":{"cached_tokens":0}}}';;
  *)
    echo '{"type":"usage","usage":{"input_tokens":10}}'
    echo '{"type":"usage","cumulative":true,"usage":{"input_tokens":80,"input_tokens_details":{"cached_tokens":30}}}';;
esac
printf '%s\n' '{"type":"result","text":"{\"candidates\":[],\"bloat_candidates\":[],\"doc_and_wording_findings\":[],\"perf_findings\":[],\"test_quality_findings\":[]}","tool_calls":0}'
"#).unwrap();
    let report = review(&repo, &[], 3);
    let usage = &report["usage"];
    assert_eq!(usage["interrupted_calls"], 2);
    assert_eq!(usage["input_tokens"], 305);
    assert_eq!(usage["cached_input_tokens"], 130);
    assert_eq!(usage["cache_unreported_input_tokens"], 0);
    let rows = report["coverage"]["stage_diagnostics"].as_array().unwrap();
    let stage = |name: &str| rows.iter().find(|d| d["stage"] == name).unwrap();
    assert_eq!(stage("shard_critic_0")["status"], "error");
    assert_eq!(stage("shard_critic_0")["cache_hit_pct"], 50.0);
    assert_eq!(stage("advisory_critic")["cache_hit_pct"], 0.0);
}

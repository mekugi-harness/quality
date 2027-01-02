#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

mod support;
use support::{commit, git, isolated};

fn event(dir: &Path, root: &Path, kind: &str) -> Option<Value> {
    let payload = json!({"hook_event_name":kind,"session_id":"check","cwd":root,
        "transcript_path":dir.join("session.jsonl"),"source":if kind=="SessionStart" {"startup"}else{""}});
    send(dir, payload)
}

fn send(dir: &Path, event: Value) -> Option<Value> {
    let mut child = isolated(env!("CARGO_BIN_EXE_kagami"))
        .args(["hook", "--wait"])
        .env("TOGI_BIN", dir.join("missing-togi"))
        .env("XDG_STATE_HOME", dir)
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{event}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    (!out.stdout.is_empty()).then(|| serde_json::from_slice(&out.stdout).unwrap())
}

#[test]
fn antigravity_uses_successful_editor_receipts_and_continues_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let root = dir.join("repo");
    assert!(
        isolated("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    let file = root.join("main.go");
    fs::write(&file, "package main\nfunc main() {}\nfunc old() {}\n").unwrap();
    let event = |kind: &str| {
        json!({"hookEventName":kind,"conversationId":"test-session",
        "cwd":root,"workspacePaths":[root],"transcriptPath":dir.join("missing.jsonl")})
    };
    let post = |tool: &str, name: &str, error: &str| {
        let mut e = event("PostToolUse");
        e["toolCall"] = json!({"name":tool,"args":{"Path":root.join(name)}});
        e["error"] = json!(error);
        e["result"] = json!("completed");
        assert!(send(dir, e).is_none());
    };
    let mut stop = event("Stop");
    stop["terminationReason"] = json!("NO_TOOL_CALL");
    assert!(send(dir, event("SessionStart")).is_none());
    fs::write(
        &file,
        "package main\nfunc main() {}\nfunc old() {}\nfunc added() {}\n",
    )
    .unwrap();
    for (name, symbol) in [
        ("second.go", "other"),
        ("failed.go", "failed"),
        ("shell.go", "shellOnly"),
    ] {
        fs::write(
            root.join(name),
            format!("package main\nfunc {symbol}() {{}}\n"),
        )
        .unwrap();
    }
    post("edit_file", "main.go", "");
    post("write_file", "second.go", "");
    post("edit_file", "failed.go", "permission denied");
    post("run_command", "shell.go", "");
    let mut interrupted = stop.clone();
    interrupted["terminationReason"] = json!("CANCELLED");
    assert!(send(dir, interrupted).is_none());
    let first = send(dir, stop.clone()).expect("new defects must continue AGY");
    assert_eq!(first["decision"], "continue");
    let reason = first["reason"].as_str().unwrap();
    for name in ["added", "other"] {
        assert!(reason.contains(name), "{reason}");
    }
    for name in ["old", "failed", "shellOnly"] {
        assert!(!reason.contains(name), "{reason}");
    }
    assert!(send(dir, stop.clone()).is_none());
    fs::write(&file, "package main\nfunc main() {}\nfunc later() {}\n").unwrap();
    assert!(send(dir, stop.clone()).is_none());
    // Togi fails after Kagami advances. A second edit of the same path
    // must still be visible to Kagami when the other scanner is disabled.
    let configure = |args: &[&str]| {
        assert!(
            isolated("git")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    configure(&["config", "baseline.togiBuild", "."]);
    post("edit_file", "main.go", "");
    assert!(
        send(dir, stop.clone()).unwrap()["reason"]
            .as_str()
            .unwrap()
            .contains("later")
    );
    configure(&["config", "--unset", "baseline.togiBuild"]);
    fs::write(
        &file,
        "package main\nfunc main() {}\nfunc later() {}\nfunc newest() {}\n",
    )
    .unwrap();
    post("edit_file", "main.go", "");
    let retry = send(dir, stop.clone()).expect("edit after partial failure");
    let reason = retry["reason"].as_str().unwrap();
    assert!(
        reason.contains("newest") && !reason.contains("later"),
        "{reason}"
    );
    assert!(send(dir, stop).is_none());
}

#[test]
fn stop_checks_completed_edits_across_visits_and_refreshes_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let log = dir.join("session.jsonl");
    fs::write(&log, "").unwrap();
    let roots = [dir.join("one"), dir.join("two")];
    for (i, root) in roots.iter().enumerate() {
        assert!(
            isolated("git")
                .arg("init")
                .arg("-q")
                .arg(root)
                .status()
                .unwrap()
                .success()
        );
        let path = root.join("main.go");
        fs::write(&path, "package main\nfunc main() {}\nfunc old() {}\n").unwrap();
        assert!(
            event(
                dir,
                root,
                if i == 0 { "SessionStart" } else { "CwdChanged" }
            )
            .is_none()
        );
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "func fresh{i}() {{}}\nfunc unrelated{i}() {{}}").unwrap();
        if i == 0 {
            for args in [
                vec!["add", "main.go"],
                vec![
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.org",
                    "commit",
                    "-qm",
                    "first",
                ],
            ] {
                assert!(
                    isolated("git")
                        .current_dir(root)
                        .args(args)
                        .status()
                        .unwrap()
                        .success()
                );
            }
        }
        let receipt = if i == 0 {
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output",
                "output":[{"text":"M main.go (+1/-0 L4)"}]}})
        } else {
            json!({"type":"event_msg","payload":{"type":"patch_apply_end","success":true,
                "changes":{"main.go":{}}}})
        };
        let failed = json!({"type":"event_msg","payload":{"type":"patch_apply_end","success":false,
            "changes":{"other.go":{}}}});
        fs::write(root.join("other.go"), "package main\nfunc foreign() {}\n").unwrap();
        let mut out = fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(out, "{receipt}\n{failed}").unwrap();
    }
    let block = event(dir, dir, "Stop").unwrap();
    assert_eq!(block["decision"], "block");
    let reason = block["reason"].as_str().unwrap();
    assert!(
        reason.contains("fresh0") && reason.contains("fresh1"),
        "{reason}"
    );
    for excluded in ["unrelated0", "old", "foreign"] {
        assert!(!reason.contains(excluded), "{reason}");
    }
    assert!(event(dir, dir, "Stop").is_none());
}

fn checkout(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    for (path, contents) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    }
    commit(&root);
    fs::write(dir.path().join("session.jsonl"), "").unwrap();
    (dir, root)
}

fn record(dir: &Path, row: Value) {
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("session.jsonl"))
        .unwrap();
    writeln!(log, "{row}").unwrap();
}

fn receipt(dir: &Path, text: &str) {
    record(
        dir,
        json!({"type":"response_item","payload":{"type":"custom_tool_call_output",
        "success":true,"output":[{"text":text}]}}),
    );
}

const EXPORT: &str = "export function exportCsv() { return 42; }\n";
const MENU: &str = "import * as commands from './commands';\ncommands['exportCsv']();\n";
const TIP: &str = "const tip = 'Try exportCsv to save this view.';\n";

#[test]
fn stop_uses_the_same_selection_as_dead_even_when_git_sees_other_inputs() {
    // The Git capture can include a file hidden by .ignore, or lack a
    // local-only Cargo manifest, allowlist or test-path configuration.
    for (path, contents) in [
        (".ignore", "app/fixtures.rs\n"),
        (".deadcode-allowlist", "extension\n"),
        (".kagami.toml", "test_paths = ['app/fixtures.rs']\n"),
        (
            "Cargo.toml",
            "[package]\nname='app'\n[[bin]]\nname='app'\npath='app/entry.rs'\n",
        ),
    ] {
        let (state, root) = checkout(&[
            (".gitignore", &format!("{path}\n")),
            (
                "app/entry.rs",
                "#[cfg(test)]\nmod fixtures;\nfn main() {}\n",
            ),
            ("app/fixtures.rs", ""),
        ]);
        let dir = state.path();
        fs::write(root.join(path), contents).unwrap();
        assert!(event(dir, &root, "SessionStart").is_none());
        fs::write(root.join("app/fixtures.rs"), "pub fn extension() {}\n").unwrap();
        receipt(dir, "M app/fixtures.rs (+1/-0 L1)");
        fs::write(
            root.join("app/entry.rs"),
            "#[cfg(test)]\nmod fixtures;\nfn main() {}\nfn orphan() {}\n",
        )
        .unwrap();
        receipt(dir, "M app/entry.rs (+1/-0 L4)");
        let first = event(dir, &root, "Stop").unwrap();
        let reason = first["reason"].as_str().unwrap();
        assert!(
            reason.contains("orphan") && !reason.contains("extension"),
            "{path}: {reason}"
        );
        assert!(event(dir, &root, "Stop").is_none());
    }
}

#[test]
fn stop_compares_the_dirty_capture_not_head_and_reports_a_regression_again() {
    let (state, root) = checkout(&[
        ("commands.ts", "export {};\n"),
        ("menu.ts", MENU),
        ("tip.ts", TIP),
        ("guide.ts", "const other = 'try foreignExport';"),
    ]);
    let dir = state.path();
    let commands = root.join("commands.ts");
    fs::write(
        &commands,
        format!("{EXPORT}\n\nexport function foreignExport() {{}}\n"),
    )
    .unwrap();
    assert!(event(dir, &root, "SessionStart").is_none());
    // Eviction of the analysis cache must not erase session evidence.
    fs::rename(dir.join("cache"), dir.join("evicted")).unwrap();
    // A concurrent change outside the receipt's range is not our edit.
    git(&root, &["restore", "commands.ts"]);
    receipt(dir, "M commands.ts (+1/-1 L1)");
    let first = event(dir, &root, "Stop").unwrap();
    assert_eq!(first["decision"], "block", "{first}");
    let reason = first["reason"].as_str().unwrap();
    for needle in [
        "exportCsv",
        "commands.ts:1",
        "menu.ts:2",
        "missing export",
        "tip.ts:1",
        "Inferred",
    ] {
        assert!(reason.contains(needle), "{reason}");
    }
    assert!(!reason.contains("foreignExport"), "{reason}");
    assert!(event(dir, &root, "Stop").is_none());

    fs::write(&commands, EXPORT).unwrap();
    receipt(dir, "M commands.ts (+1/-1 L1)");
    assert!(event(dir, &root, "Stop").is_none());
    fs::write(&commands, "export {};\n").unwrap();
    receipt(dir, "M commands.ts (+1/-1 L1)");
    let repeated = event(dir, &root, "Stop").expect("a regression is a new event");
    assert_eq!(repeated["decision"], "block", "{repeated}");
    assert!(repeated["reason"].as_str().unwrap().contains("menu.ts:2"));
}

#[test]
fn claude_gets_an_advisory_once_for_a_string_without_a_reference_edge() {
    let (state, root) = checkout(&[
        ("commands.ts", EXPORT),
        ("tip.ts", TIP),
        ("more.ts", "const next = 'Try exportCsv now';"),
        ("elsewhere.ts", "export function otherCommand(){}"),
        ("elsewhere_tip.ts", "const tip = 'otherCommand';"),
    ]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    for (id, path, failed) in [
        ("ok", "commands.ts", false),
        ("failed", "elsewhere.ts", true),
    ] {
        fs::write(root.join(path), "export {};").unwrap();
        record(
            dir,
            json!({"type":"assistant","cwd":root,"message":{"content":[
            {"type":"tool_use","name":"Edit","id":id,"input":{"file_path":path}}]}}),
        );
        record(
            dir,
            json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":id,"is_error":failed}]}}),
        );
    }
    let first = event(dir, &root, "Stop").unwrap();
    assert!(first.get("decision").is_none(), "{first}");
    let message = first["systemMessage"].as_str().unwrap();
    assert!(
        message.contains("exportCsv") && message.contains("tip.ts:1"),
        "{message}"
    );
    assert!(message.contains("more.ts:1"), "{message}");
    assert_eq!(message.matches("string mentions").count(), 1, "{message}");
    assert!(!message.contains("otherCommand"), "{message}");
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn stop_does_not_block_on_optional_access_or_a_negative_export_assertion() {
    let (state, root) = checkout(&[
        ("commands.js", EXPORT),
        ("tip.js", TIP),
        (
            "legacy.js",
            "import * as api from './commands.js';\nexport const run = () => api['exportCsv']?.() ?? 'local';",
        ),
        ("check.test.js", "export {};"),
    ]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    fs::write(root.join("commands.js"), "export {};").unwrap();
    fs::write(
        root.join("check.test.js"),
        "import * as api from './commands.js';\nexpect(api.exportCsv).toBeUndefined();",
    )
    .unwrap();
    receipt(
        dir,
        "M commands.js (+1/-1 L1)\nM check.test.js (+2/-1 L1-L2)",
    );
    let feedback = event(dir, &root, "Stop").unwrap();
    assert!(feedback.get("decision").is_none(), "{feedback}");
    let text = feedback["systemMessage"].as_str().unwrap();
    assert!(text.contains("tip.js:1"), "{text}");
    assert!(
        !text.contains("legacy.js") && !text.contains("check.test.js"),
        "{text}"
    );
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn partial_coverage_does_not_interrupt_or_discard_the_last_good_comparison() {
    let (state, root) = checkout(&[("commands.ts", EXPORT), ("menu.ts", MENU)]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    fs::remove_file(root.join("commands.ts")).unwrap();
    receipt(dir, "D commands.ts (+0/-1)");
    fs::write(root.join("broken.ts"), [0xff, 0xff]).unwrap();
    let incomplete = event(dir, &root, "Stop").unwrap();
    assert!(incomplete.get("decision").is_none(), "{incomplete}");
    let warning = incomplete["systemMessage"].as_str().unwrap();
    assert!(
        warning.contains("Partial")
            && warning.contains("broken.ts")
            && warning.contains("menu.ts:2"),
        "{incomplete}"
    );
    assert!(event(dir, &root, "Stop").is_none());
    // No new transcript event: retry the failed comparison, not other scans.
    fs::remove_file(root.join("broken.ts")).unwrap();
    let block = event(dir, &root, "Stop").unwrap();
    assert_eq!(block["decision"], "block", "{block}");
    assert!(
        block["reason"].as_str().unwrap().contains("missing module"),
        "{block}"
    );
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn committed_rename_checks_the_old_path_and_never_attributes_a_foreign_consumer() {
    let (state, root) = checkout(&[("commands.ts", EXPORT), ("menu.ts", MENU)]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    git(&root, &["mv", "commands.ts", "actions.ts"]);
    commit(&root);
    receipt(dir, "R commands.ts -> actions.ts (+0/-0)");
    let block = event(dir, &root, "Stop").unwrap();
    assert_eq!(block["decision"], "block", "{block}");
    assert!(
        block["reason"].as_str().unwrap().contains("menu.ts:2"),
        "{block}"
    );

    fs::write(root.join("actions.ts"), "export {};").unwrap();
    fs::write(
        root.join("menu.ts"),
        MENU.replace("./commands", "./actions"),
    )
    .unwrap();
    receipt(dir, "M actions.ts (+1/-1 L1)");
    let advisory = event(dir, &root, "Stop").unwrap();
    assert!(advisory.get("decision").is_none(), "{advisory}");
    assert!(
        advisory["systemMessage"]
            .as_str()
            .unwrap()
            .contains("menu.ts:2"),
        "{advisory}"
    );
}

#[test]
fn antigravity_delivers_a_verified_leftover_from_an_untouched_guide() {
    let (state, root) = checkout(&[
        ("guide.md", "# Notes\n\n## Export rows\n"),
        ("intro.md", "[See export](guide.md#export-rows)\n"),
    ]);
    let dir = state.path();
    let event = |kind: &str| json!({"hookEventName":kind,"conversationId":"docs","cwd":root});
    assert!(send(dir, event("SessionStart")).is_none());
    fs::write(root.join("guide.md"), "# Notes\n").unwrap();
    let mut post = event("PostToolUse");
    post["toolCall"] = json!({"name":"edit_file","args":{"Path":"guide.md"}});
    assert!(send(dir, post).is_none());
    let mut stop = event("Stop");
    stop["terminationReason"] = json!("NO_TOOL_CALL");
    let first = send(dir, stop.clone()).unwrap();
    assert_eq!(first["decision"], "continue", "{first}");
    assert!(
        first["reason"].as_str().unwrap().contains("intro.md:1"),
        "{first}"
    );
    assert!(send(dir, stop).is_none());
}

#[test]
fn stop_traces_a_lost_edge_in_an_untouched_file_without_interrupting() {
    let (state, root) = checkout(&[
        ("main.go", "package main\nfunc main() { deliver() }\n"),
        (
            "helper.go",
            "package main\nfunc deliver() {}\nfunc historical() {}\n",
        ),
    ]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    fs::write(root.join("main.go"), "package main\nfunc main() {}\n").unwrap();
    receipt(dir, "M main.go (+1/-1 L2)");
    let result = event(dir, &root, "Stop").unwrap();
    assert!(result.get("decision").is_none(), "{result}");
    let message = result["systemMessage"].as_str().unwrap();
    assert!(
        message.contains("main.go:2")
            && message.contains("helper.go:2")
            && message.contains("deliver"),
        "{message}"
    );
    assert!(!message.contains("historical"));
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn stop_uses_the_configured_root_list_even_without_a_source_extension() {
    let (state, root) = checkout(&[
        ("main.go", "package main\nfunc main(){}\nfunc serve(){}\n"),
        (".kagami.toml", "[dead]\nallowlist = './rules/roots.list'\n"),
        ("rules/roots.list", "# keep\nserve\n"),
        ("other/roots.list", "x\n"),
    ]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    fs::write(root.join("rules/roots.list"), "# keep\n").unwrap();
    fs::write(root.join("other/roots.list"), "y\n").unwrap();
    receipt(dir, "M other/roots.list (+1/-1 L1)");
    assert!(event(dir, &root, "Stop").is_none());

    receipt(dir, "M rules/roots.list (+0/-1 L2)");
    let result = event(dir, &root, "Stop").unwrap();
    assert!(result.get("decision").is_none(), "{result}");
    let message = result["systemMessage"].as_str().unwrap();
    assert!(
        message.contains("rules/roots.list:2") && message.contains("main.go:3"),
        "{message}"
    );
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn missing_and_truncated_transcripts_warn_once_then_resume_from_the_new_window() {
    let (state, root) = checkout(&[("commands.ts", EXPORT), ("menu.ts", MENU)]);
    let dir = state.path();
    let log = dir.join("session.jsonl");
    record(dir, json!({"type":"other","text":"initial history"}));
    assert!(event(dir, &root, "SessionStart").is_none());
    fs::remove_file(&log).unwrap();
    let missing = event(dir, &root, "Stop").unwrap();
    assert!(missing.get("decision").is_none(), "{missing}");
    assert!(
        missing["systemMessage"]
            .as_str()
            .unwrap()
            .contains("transcript"),
        "{missing}"
    );
    assert!(event(dir, &root, "Stop").is_none());
    fs::write(log, "").unwrap();
    let reset = event(dir, &root, "Stop").unwrap();
    assert!(reset.get("decision").is_none(), "{reset}");
    assert!(
        reset["systemMessage"]
            .as_str()
            .unwrap()
            .contains("window reset"),
        "{reset}"
    );
    assert!(event(dir, &root, "Stop").is_none());
    fs::remove_file(root.join("commands.ts")).unwrap();
    receipt(dir, "D commands.ts (+0/-1)");
    let block = event(dir, &root, "Stop").unwrap();
    assert_eq!(block["decision"], "block", "{block}");
    assert!(
        block["reason"].as_str().unwrap().contains("menu.ts:2"),
        "{block}"
    );
}

#[test]
fn a_checkout_first_seen_after_an_edit_is_not_backdated_to_head() {
    let (state, root) = checkout(&[("commands.ts", EXPORT), ("menu.ts", MENU)]);
    let dir = state.path();
    assert!(event(dir, dir, "SessionStart").is_none());
    fs::remove_file(root.join("commands.ts")).unwrap();
    receipt(dir, "D repo/commands.ts (+0/-1)");
    let note = event(dir, dir, "Stop").unwrap();
    assert!(note.get("decision").is_none(), "{note}");
    assert!(
        note["systemMessage"]
            .as_str()
            .unwrap()
            .contains("No pre-edit source capture"),
        "{note}"
    );
    assert!(event(dir, dir, "Stop").is_none());
}

#[test]
fn grouped_test_references_expand_the_actual_capture_after_a_commit() {
    let (state, root) = checkout(&[
        ("Cargo.toml", "[package]\nname='fixture'\nversion='1.0.0'"),
        (
            "src/lib.rs",
            "pub enum Server { Local, Hosted { id: u8 } }\n",
        ),
        (
            "tests/clients.rs",
            "use fixture::Server;\n#[test] fn check() {\n    let a = Server::Hosted { id: 1 };\n    let b = Server::Hosted { id: 2 };\n    let c = Server::Hosted { id: 3 };\n    let d = Server::Hosted { id: 4 };\n}\n",
        ),
        (
            "tests/other.rs",
            "use fixture::Server;\n#[test] fn more() {\n    let a = Server::Hosted { id: 5 };\n    let b = Server::Hosted { id: 6 };\n    let c = Server::Hosted { id: 7 };\n    let d = Server::Hosted { id: 8 };\n}\n",
        ),
    ]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());
    fs::write(root.join("src/lib.rs"), "pub enum Server { Local }\n").unwrap();
    commit(&root);
    receipt(dir, "M src/lib.rs (+1/-1 L1)");
    let message = event(dir, &root, "Stop").unwrap();
    let note = message["systemMessage"].as_str().unwrap();
    for text in [
        "Server::Hosted",
        "8 test references in 2 files",
        "clients.rs:3,4,5,6",
        "other.rs:3,4,5,6",
    ] {
        assert!(note.contains(text), "{note}");
    }
    let detail = note
        .split_once("`cat ")
        .unwrap()
        .1
        .split_once('`')
        .unwrap()
        .0;
    let path = Path::new(detail);
    assert!(path.starts_with(dir.join("baseline-gate")), "{detail}");
    let expanded = fs::read_to_string(path).unwrap();
    assert_eq!(expanded.matches("construction in").count(), 8, "{expanded}");
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn post_tool_use_checks_worktree_merge_to_main_immediately() {
    let (state, root) = checkout(&[(
        "main.go",
        "package main
func main() {}
",
    )]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());

    let wt = root.join(".worktrees/feat");
    git(
        &root,
        &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
    );
    assert!(event(dir, &wt, "CwdChanged").is_none());

    // Normal command and worktree-only commit must not trigger PostToolUse.
    fs::write(
        wt.join("main.go"),
        "package main
func main() {}
func leaked() {}
",
    )
    .unwrap();
    receipt(dir, "M main.go (+1/-0 L3)");
    assert!(event(dir, &wt, "PostToolUse").is_none());
    commit(&wt);
    assert!(event(dir, &wt, "PostToolUse").is_none());

    // Fast-forward merge into the primary checkout triggers immediately,
    // even while cwd is still inside the worktree before CwdChanged.
    git(&root, &["merge", "--ff-only", "-q", "feat"]);
    let block = event(dir, &wt, "PostToolUse").unwrap();
    assert_eq!(block["decision"], "block");
    let reason = block["reason"].as_str().unwrap();
    assert!(reason.contains("leaked"), "{reason}");

    // Baseline advanced: neither another PostToolUse nor Stop after cleanup
    // double-reports main.
    assert!(event(dir, &wt, "PostToolUse").is_none());
    assert!(event(dir, &root, "CwdChanged").is_none());
    git(&root, &["worktree", "remove", wt.to_str().unwrap()]);
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn post_tool_use_checks_no_ff_merge_and_ignores_foreign_commits() {
    let (state, root) = checkout(&[
        (
            "main.go",
            "package main
func main() {}
",
        ),
        (
            "other.go",
            "package main
",
        ),
    ]);
    let dir = state.path();
    assert!(event(dir, &root, "SessionStart").is_none());

    let wt = root.join(".worktrees/feat");
    git(
        &root,
        &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
    );
    assert!(event(dir, &wt, "CwdChanged").is_none());

    // A foreign commit on main must not block, and must refresh main's HEAD.
    fs::write(
        root.join("other.go"),
        "package main
func foreign() {}
",
    )
    .unwrap();
    commit(&root);
    assert!(event(dir, &wt, "PostToolUse").is_none());
    assert!(event(dir, &wt, "PostToolUse").is_none());

    // A --no-ff merge of our worktree branch still attributes the edit and blocks.
    fs::write(
        wt.join("main.go"),
        "package main
func main() {}
func deadInMerge() {}
",
    )
    .unwrap();
    receipt(dir, "M main.go (+1/-0 L3)");
    commit(&wt);
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "merge",
            "--no-ff",
            "-q",
            "-m",
            "merge feat",
            "feat",
        ],
    );
    let block = event(dir, &wt, "PostToolUse").unwrap();
    assert_eq!(block["decision"], "block");
    let reason = block["reason"].as_str().unwrap();
    assert!(reason.contains("deadInMerge"), "{reason}");
    assert!(!reason.contains("foreign"), "{reason}");
    assert!(event(dir, &root, "CwdChanged").is_none());
    git(&root, &["worktree", "remove", wt.to_str().unwrap()]);
    assert!(event(dir, &root, "Stop").is_none());
}

#[test]
fn post_tool_use_preserves_other_root_visits_for_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("session.jsonl"), "").unwrap();
    let one = dir.join("one");
    let two = dir.join("two");
    for root in [&one, &two] {
        fs::create_dir(root).unwrap();
        git(root, &["init", "-q"]);
        fs::write(
            root.join("main.go"),
            "package main
func main() {}
",
        )
        .unwrap();
        commit(root);
    }
    assert!(event(dir, &one, "SessionStart").is_none());
    assert!(event(dir, &two, "CwdChanged").is_none());

    // Uncommitted edit in two, then a direct commit in one.
    fs::write(
        two.join("main.go"),
        "package main
func main() {}
func fromTwo() {}
",
    )
    .unwrap();
    receipt(dir, "M main.go (+1/-0 L3)");
    assert!(event(dir, &one, "CwdChanged").is_none());
    fs::write(
        one.join("main.go"),
        "package main
func main() {}
func fromOne() {}
",
    )
    .unwrap();
    receipt(dir, "M main.go (+1/-0 L3)");
    commit(&one);

    // PostToolUse reports one immediately without dropping two's visit.
    let post = event(dir, &one, "PostToolUse").unwrap();
    assert_eq!(post["decision"], "block");
    let post_reason = post["reason"].as_str().unwrap();
    assert!(post_reason.contains("fromOne"), "{post_reason}");
    assert!(!post_reason.contains("fromTwo"), "{post_reason}");

    // Stop still catches the uncommitted edit in two and does not repeat one.
    let stop = event(dir, &one, "Stop").unwrap();
    assert_eq!(stop["decision"], "block");
    let stop_reason = stop["reason"].as_str().unwrap();
    assert!(stop_reason.contains("fromTwo"), "{stop_reason}");
    assert!(!stop_reason.contains("fromOne"), "{stop_reason}");
    assert!(event(dir, &one, "Stop").is_none());
}

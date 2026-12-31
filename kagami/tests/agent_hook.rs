#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn isolated(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("KAGAMI_BIN")
        .env_remove("TOGI_BIN");
    cmd
}

fn event(dir: &Path, root: &Path, kind: &str) -> Option<Value> {
    let mut child = isolated(env!("CARGO_BIN_EXE_kagami"))
        .args(["hook", "--wait"])
        .env("XDG_STATE_HOME", dir)
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let event = json!({"hook_event_name":kind,"session_id":"check","cwd":root,
        "transcript_path":dir.join("session.jsonl"),"source":if kind=="SessionStart" {"startup"}else{""}});
    writeln!(child.stdin.take().unwrap(), "{event}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    (!out.stdout.is_empty()).then(|| serde_json::from_slice(&out.stdout).unwrap())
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

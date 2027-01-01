#![cfg(feature = "cli")]

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

mod support;
use support::isolated;
#[path = "agent_analysis/dead.rs"]
mod dead;
#[path = "agent_analysis/impact.rs"]
mod impact;
#[path = "agent_analysis/leftovers.rs"]
mod leftovers;
#[path = "agent_analysis/reuse.rs"]
mod reuse;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (path, text) in files {
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    dir
}

fn cli(root: &Path) -> Command {
    let mut cmd = isolated(env!("CARGO_BIN_EXE_kagami"));
    cmd.current_dir(root).args(["--cache-dir", ".kagami"]);
    cmd
}

fn run(root: &Path, args: &[&str]) -> String {
    let out = cli(root).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn json(root: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&run(root, &[&["--format", "json"][..], args].concat())).unwrap()
}

#[test]
fn misspelled_languages_cannot_look_like_a_complete_search() {
    let dir = project(&[("main.ts", "function unused() {}")]);
    for cmd in [&["dead"][..], &["similar"], &["similar", "--reuse"]] {
        for value in ["typsecript", "ts,typsecript"] {
            let out = cli(dir.path())
                .args(cmd)
                .args(["--lang", value])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2), "{cmd:?} {value}");
            assert!(out.stdout.is_empty());
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains("--lang") && err.contains("typsecript"),
                "{err}"
            );
        }
    }
    let valid = run(dir.path(), &["dead", "--lang", "rs, TypeScript"]);
    assert!(valid.contains("unused"), "{valid}");
}

use crate::common::TempRepo;
use serde_json::Value;
use std::fs;
use std::process::Command;

pub fn provider_command(repo: &TempRepo, command: &str) -> Command {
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
        .args([command, "--base-url", "http://127.0.0.1:1"]);
    cmd
}

pub fn take_requests(dir: &std::path::Path) -> Vec<Value> {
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

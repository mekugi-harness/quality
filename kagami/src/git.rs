//! Read-only Git commands scoped to the selected checkout.
use anyhow::{Context, Result, ensure};
use std::path::Path;
use std::process::Command;

pub fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .args(["--literal-pathspecs", "--no-optional-locks"])
        // Never lazy-fetch objects while inspecting a partial clone.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
    cmd
}

pub fn bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = command(root).args(args).output().context("run git")?;
    ensure!(
        out.status.success(),
        "git {}: {}",
        args[0],
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}

pub fn text(root: &Path, args: &[&str]) -> Result<String> {
    let mut text = String::from_utf8(bytes(root, args)?)?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(text)
}

use std::path::Path;
use std::process::Command;

pub fn isolated(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "0")
        .env_remove("KAGAMI_BIN")
        .env_remove("TOGI_BIN");
    cmd
}

pub fn git(root: &Path, args: &[&str]) -> String {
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

pub fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "fixture"]);
}

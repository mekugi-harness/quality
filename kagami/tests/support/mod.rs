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

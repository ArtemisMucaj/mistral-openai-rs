//! `login` starts the sign-in of the agent it is given.

use std::process::Command;

#[test]
fn signs_in_to_the_named_agent() {
    for (account, expected) in [
        (None, "--setup"),
        (Some("vibe"), "--setup"),
        (Some("claude"), "auth login --claudeai"),
    ] {
        let home = tempfile::tempdir().unwrap();
        // `echo` stands in for both agents and prints what it is given.
        let output = Command::new(env!("CARGO_BIN_EXE_mistral-openai-rs"))
            .arg("login")
            .args(account)
            .args(["--agent=echo", "--claude=echo", "--home"])
            .arg(home.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    }
}

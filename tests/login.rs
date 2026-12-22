//! `login` starts the sign-in of the agent it is given.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn signs_in_to_the_named_agent() {
    // Stand-ins for both agents, which print how they are called.
    let folder = tempfile::tempdir().unwrap();
    for name in ["vibe-acp", "claude"] {
        let path = folder.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho {name} \"$@\"\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }
    for (account, expected) in [
        (None, "vibe-acp --setup"),
        (Some("vibe"), "vibe-acp --setup"),
        (Some("claude"), "claude auth login --claudeai"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_mistral-openai-rs"))
            .arg("login")
            .args(account)
            .arg("--home")
            .arg(folder.path())
            .env("PATH", folder.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    }
}

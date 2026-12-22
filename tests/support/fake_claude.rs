//! A server whose Claude backend runs `fake_claude.py`.

use std::sync::Arc;
use std::time::Duration;

use mistral_openai_rs::connector::claude::{ClaudeAgent, Settings};
use serde_json::Value;
use tempfile::TempDir;

use super::{serve_agent, Server};

pub struct FakeClaude {
    pub server: Server,
    pub folder: TempDir,
}

/// `scenario` holds words that `fake_claude.py` looks for.
pub async fn serve(scenario: &str) -> FakeClaude {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("scenario"), scenario).unwrap();
    let command = folder.path().join("claude");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_claude.py");
    std::os::unix::fs::symlink(script, &command).unwrap();
    serve_command(command.to_str().unwrap(), folder).await
}

/// `command` may also be the real CLI.
pub async fn serve_command(command: &str, folder: TempDir) -> FakeClaude {
    let agent = ClaudeAgent::new(Settings {
        command: command.to_owned(),
        home: folder.path().join("home"),
        inventory: env!("CARGO_BIN_EXE_mistral-openai-rs").into(),
    });
    let server = serve_agent(Arc::new(agent), Duration::from_secs(60), None).await;
    FakeClaude { server, folder }
}

impl FakeClaude {
    /// What the CLI saw, one entry per run that reached the model.
    pub fn log(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.folder.path().join("log")).unwrap_or_default();
        log.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

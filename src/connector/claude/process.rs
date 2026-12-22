//! One run of the CLI, and the environment it gets.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::connector::command::isolated;
use crate::domain::RelayError;

/// How long the CLI may stay silent.
const IDLE: Duration = Duration::from_secs(300);
/// Longer than any run takes.
const ABANDONED: Duration = Duration::from_secs(24 * 3600);
const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const MAX_OUTPUT_TOKENS: &str = "32000";
/// How much of the end of stderr is kept for error messages.
const STDERR_KEPT: usize = 2048;
const INHERITED_VARIABLES: &[&str] = &["NODE_EXTRA_CA_CERTS", TOKEN];
const FIXED_VARIABLES: &[(&str, &str)] = &[
    ("DISABLE_AUTOUPDATER", "1"),
    ("DISABLE_AUTO_COMPACT", "1"),
    ("DISABLE_COMPACT", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    // The CLI reads any file that a message names with `@` otherwise.
    ("CLAUDE_CODE_DISABLE_ATTACHMENTS", "1"),
    // Lists every tool up front.
    ("ENABLE_TOOL_SEARCH", "false"),
    ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", MAX_OUTPUT_TOKENS),
    // Descriptions of functions are cut at 2048 characters otherwise.
    ("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", "1000000"),
];

/// The folders the CLI works in.
pub struct Home(PathBuf);

impl Home {
    pub fn new(root: PathBuf) -> Self {
        Self(root)
    }

    /// A private folder for one run, deleted with the returned value.
    pub fn scratch(&self) -> std::io::Result<TempDir> {
        let runs = self.0.join("run");
        std::fs::create_dir_all(&runs)?;
        clear_abandoned(&runs);
        TempDir::new_in(runs)
    }

    /// The same for every run, because the CLI names it in the prompt.
    fn workspace(&self) -> std::io::Result<PathBuf> {
        let path = self.0.join("workspace");
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }

    /// The CLI, ready to run with these arguments.
    pub fn command(&self, program: &str, scratch: &Path) -> std::io::Result<Command> {
        let mut command = isolated(program, INHERITED_VARIABLES);
        command
            .envs(FIXED_VARIABLES.iter().copied())
            .current_dir(self.workspace()?);
        if std::env::var_os(TOKEN).is_some_and(|token| !token.is_empty()) {
            // With a token there is no sign-in to find, so nothing is shared
            // with the user's own settings.
            command.env("CLAUDE_CONFIG_DIR", scratch.join("config"));
        } else if let Some(folder) = std::env::var_os("CLAUDE_CONFIG_DIR") {
            command.env("CLAUDE_CONFIG_DIR", folder);
        }
        Ok(command)
    }
}

/// Delete the folders of a server that was killed, as they hold prompts. Only
/// their age tells them from those of another server that still runs.
fn clear_abandoned(runs: &Path) {
    for folder in std::fs::read_dir(runs).into_iter().flatten().flatten() {
        let modified = folder.metadata().and_then(|data| data.modified());
        let age = modified.ok().and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age > ABANDONED) {
            if let Err(error) = std::fs::remove_dir_all(folder.path()) {
                tracing::debug!(%error, "could not delete an old folder");
            }
        }
    }
}

/// A running CLI. Dropping it kills the process.
pub struct Process {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    line: Vec<u8>,
}

impl Process {
    pub fn spawn(mut command: Command) -> std::io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let missing = || std::io::Error::other("its pipes are missing");
        let output = child.stdout.take().ok_or_else(missing)?;
        let mut stderr = child.stderr.take().ok_or_else(missing)?;
        let tail = tokio::spawn(async move {
            let mut tail = Vec::new();
            let mut chunk = [0; 1024];
            while let Ok(count @ 1..) = stderr.read(&mut chunk).await {
                tail.extend_from_slice(&chunk[..count]);
                let excess = tail.len().saturating_sub(STDERR_KEPT);
                tail.drain(..excess);
            }
            tail
        });
        Ok(Self {
            input: child.stdin.take(),
            output: BufReader::new(output),
            stderr: Some(tail),
            line: Vec::new(),
            child,
        })
    }

    /// Returns whether the CLI still reads its input.
    pub async fn send(&mut self, line: &[u8]) -> Result<bool, RelayError> {
        let Some(input) = &mut self.input else {
            return Ok(false);
        };
        let written = timeout(IDLE, input.write_all(line)).await;
        Ok(written.map_err(|_| silent())?.is_ok())
    }

    pub fn close_input(&mut self) {
        self.input = None;
    }

    /// The next event, or `None` once the CLI has ended.
    ///
    /// Safe to cancel: a line read in part stays in `line`.
    pub async fn event(&mut self) -> Result<Option<Value>, RelayError> {
        loop {
            let read = timeout(IDLE, self.output.read_until(b'\n', &mut self.line)).await;
            let read = read.map_err(|_| silent())?;
            if self.line.is_empty() || read.is_err() {
                return Ok(None);
            }
            let event = serde_json::from_slice(&self.line);
            self.line.clear();
            if let Ok(event) = event {
                return Ok(Some(event));
            }
        }
    }

    /// The end of what the CLI wrote to stderr, without secrets.
    pub async fn complaint(&mut self) -> String {
        self.input = None;
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.start_kill();
        }
        let Some(tail) = self.stderr.take() else {
            return String::new();
        };
        let tail = timeout(Duration::from_secs(1), tail).await;
        let tail = tail.ok().and_then(Result::ok).unwrap_or_default();
        redact(String::from_utf8_lossy(&tail).trim())
    }
}

fn silent() -> RelayError {
    RelayError::Agent(format!("Claude was silent for {} seconds", IDLE.as_secs()))
}

/// Hide anything that looks like a token.
pub fn redact(text: &str) -> String {
    let in_token = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut clean = String::with_capacity(text.len());
    for piece in text.split_inclusive(|c| !in_token(c)) {
        let word = piece.trim_end_matches(|c| !in_token(c));
        if word.len() >= 40 || word.starts_with("sk-ant-") {
            clean.push_str("[redacted]");
            clean.push_str(&piece[word.len()..]);
        } else {
            clean.push_str(piece);
        }
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_tokens_only() {
        assert_eq!(
            redact("bad token 'sk-ant-oat01-abc', sorry"),
            "bad token '[redacted]', sorry"
        );
        assert_eq!(redact(&format!("x={}", "a".repeat(40))), "x=[redacted]");
        assert_eq!(redact("plain words"), "plain words");
    }
}

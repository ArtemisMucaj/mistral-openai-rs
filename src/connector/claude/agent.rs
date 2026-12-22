use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::timeout;

use super::frames::{self, Frame};
use super::inventory::{self, SERVER_NAME};
use super::process::{redact, Home, Process};
use super::turn::{ClaudeTurn, Failure, SIGN_IN};
use crate::application::{Agent, Turn};
use crate::connector::command::{unavailable, unwritable};
use crate::connector::mcp::Functions;
use crate::domain::{Conversation, Model, RelayError};

/// Names that follow the latest model of each family.
const MODELS: &[(&str, &str)] = &[
    ("claude-opus", "opus"),
    ("claude-sonnet", "sonnet"),
    ("claude-haiku", "haiku"),
];
/// The first release known to load a history and stop at a tool call.
const OLDEST_VERSION: (u32, u32, u32) = (2, 1, 280);
/// How many CLIs may run at once. Further turns wait.
const MAX_RUNS: usize = 4;
/// How long a successful check of the CLI holds.
const CHECK_HOLDS: Duration = Duration::from_secs(600);
const CHECK_LIMIT: Duration = Duration::from_secs(30);
const THINKING_FLAG: &str = "--thinking-display";

pub struct Settings {
    /// The `claude` program.
    pub command: String,
    /// Where to keep working files.
    pub home: PathBuf,
    /// This program: it lists the caller's functions to the CLI.
    pub inventory: PathBuf,
}

pub struct ClaudeAgent {
    command: String,
    inventory: PathBuf,
    home: Home,
    runs: Arc<Semaphore>,
    checked: Mutex<Option<Instant>>,
    /// The flag is undocumented, so it is dropped if the CLI refuses it.
    show_thinking: AtomicBool,
}

struct Request<'a> {
    model: &'a str,
    effort: Option<&'a str>,
    show_thinking: bool,
    system: String,
    functions: Arc<Functions>,
}

impl ClaudeAgent {
    pub fn new(settings: Settings) -> Self {
        Self {
            command: settings.command,
            inventory: settings.inventory,
            home: Home::new(settings.home),
            runs: Arc::new(Semaphore::new(MAX_RUNS)),
            checked: Mutex::new(None),
            show_thinking: AtomicBool::new(true),
        }
    }

    fn unavailable(&self, error: &std::io::Error) -> RelayError {
        unavailable(&self.command, error)
    }

    async fn run(&self, request: &Request<'_>, frames: &[Frame]) -> Result<ClaudeTurn, Failure> {
        let permit = Arc::clone(&self.runs)
            .acquire_owned()
            .await
            .map_err(|_| RelayError::AgentExited)?;
        let (command, scratch) = self.prepare(request).map_err(unwritable)?;
        let process = Process::spawn(command).map_err(|error| self.unavailable(&error))?;
        let mut turn = ClaudeTurn::new(process, Arc::clone(&request.functions), scratch, permit);
        turn.begin(frames).await?;
        Ok(turn)
    }

    /// The command for a request, and the folder with the files it reads.
    fn prepare(&self, request: &Request<'_>) -> std::io::Result<(Command, TempDir)> {
        let scratch = self.home.scratch()?;
        let file = |name: &str| scratch.path().join(name);
        std::fs::write(file("system.md"), &request.system)?;
        let mut command = self.home.command(&self.command, scratch.path())?;
        command
            .args(["-p", "--verbose", "--include-partial-messages"])
            .args(["--input-format", "stream-json"])
            .args(["--output-format", "stream-json"])
            .args(["--model", request.model])
            .arg("--system-prompt-file")
            .arg(file("system.md"))
            .args(["--tools", "", "--strict-mcp-config"])
            .args(["--setting-sources", "", "--disable-slash-commands"])
            .args(["--permission-mode", "dontAsk", "--max-turns", "1"])
            .arg("--no-session-persistence");
        if !request.functions.is_empty() {
            let list = request.functions.definitions();
            std::fs::write(file("tools.json"), list.to_string())?;
            let servers = json!({ "mcpServers": { SERVER_NAME: {
                "type": "stdio",
                "command": self.inventory,
                "args": ["list-tools", file("tools.json")],
            }}});
            std::fs::write(file("mcp.json"), servers.to_string())?;
            command.arg("--mcp-config").arg(file("mcp.json"));
        }
        if let Some(effort) = request.effort {
            command.args(["--effort", effort]);
        }
        if request.show_thinking {
            command.args([THINKING_FLAG, "summarized"]);
        }
        Ok((command, scratch))
    }

    /// Look for problems that every request would run into.
    async fn check(&self) -> Result<(), RelayError> {
        let mut checked = self.checked.lock().await;
        if checked.is_some_and(|at| at.elapsed() < CHECK_HOLDS) {
            return Ok(());
        }
        let (version, status) = tokio::try_join!(
            self.ask(&["--version"]),
            self.ask(&["auth", "status", "--json"])
        )?;
        if version_number(&version).is_some_and(|version| version < OLDEST_VERSION) {
            return Err(RelayError::Agent(format!(
                "claude CLI {} is too old: run `claude update`",
                version.trim()
            )));
        }
        let status: Value = serde_json::from_str(&status)
            .map_err(|_| RelayError::Agent("the claude CLI did not say who is signed in".into()))?;
        if status["loggedIn"] == false {
            return Err(RelayError::SignedOut(SIGN_IN.into()));
        }
        let keyed = status["apiKeySource"]
            .as_str()
            .is_some_and(|source| source != "none")
            || matches!(status["authMethod"].as_str(), Some("api_key" | "apikey"));
        if keyed {
            return Err(RelayError::Agent(
                "the claude CLI uses an API key instead of your plan: remove the key from its settings"
                    .into(),
            ));
        }
        *checked = Some(Instant::now());
        Ok(())
    }

    /// What a short command prints. It may well report a failure, such as nobody
    /// being signed in, but it has to say something.
    async fn ask(&self, arguments: &[&str]) -> Result<String, RelayError> {
        let scratch = self.home.scratch().map_err(unwritable)?;
        let mut command = self
            .home
            .command(&self.command, scratch.path())
            .map_err(unwritable)?;
        command.args(arguments).stdin(std::process::Stdio::null());
        let output = timeout(CHECK_LIMIT, command.output())
            .await
            .map_err(|_| {
                let limit = CHECK_LIMIT.as_secs();
                RelayError::Agent(format!("the claude CLI did not answer in {limit} seconds"))
            })?
            .map_err(|error| self.unavailable(&error))?;
        if output.stdout.is_empty() {
            let complaint = redact(String::from_utf8_lossy(&output.stderr).trim());
            return Err(RelayError::Agent(format!(
                "the claude CLI does not work: {complaint}"
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

#[async_trait]
impl Agent for ClaudeAgent {
    async fn start(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
        let functions = Arc::new(inventory::functions(conversation.offered_tools()?));
        let mut frames = frames::render(conversation, &functions)?;
        let mut request = Request {
            show_thinking: self.show_thinking.load(Ordering::Relaxed),
            model: cli_model(conversation.model.as_deref()),
            effort: conversation.effort.as_deref().and_then(cli_effort),
            system: conversation.instructions(),
            functions,
        };
        self.check().await?;
        loop {
            let failure = match self.run(&request, &frames).await {
                Ok(turn) => return Ok(Box::new(turn)),
                Err(failure) => failure,
            };
            let detail = failure.detail.to_lowercase();
            if request.show_thinking && detail.contains(THINKING_FLAG) {
                request.show_thinking = false;
                self.show_thinking.store(false, Ordering::Relaxed);
                tracing::debug!("this claude CLI cannot show its thinking");
            } else if (detail.contains("thinking") || detail.contains("signature"))
                && frames::drop_thoughts(&mut frames)
            {
                tracing::debug!("Claude refused earlier thinking, leaving it out");
            } else {
                if matches!(failure.error, RelayError::SignedOut(_)) {
                    *self.checked.lock().await = None;
                }
                return Err(failure.error);
            }
        }
    }

    async fn models(&self) -> Result<Vec<Model>, RelayError> {
        self.check().await?;
        Ok(MODELS
            .iter()
            .map(|(id, _)| Model {
                id: (*id).to_owned(),
                owner: "anthropic",
            })
            .collect())
    }

    /// Exact model names work too, besides the listed ones.
    fn serves(&self, model: &str) -> bool {
        model.starts_with("claude-")
    }
}

fn cli_model(model: Option<&str>) -> &str {
    let model = model.unwrap_or(MODELS[0].0);
    MODELS
        .iter()
        .find(|(id, _)| *id == model)
        .map_or(model, |(_, alias)| alias)
}

fn cli_effort(effort: &str) -> Option<&str> {
    match effort {
        "none" | "minimal" => Some("low"),
        "low" | "medium" | "high" | "xhigh" | "max" => Some(effort),
        _ => None,
    }
}

fn version_number(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_whitespace().next()?.split('.');
    let mut next = || parts.next()?.parse().ok();
    Some((next()?, next()?, next()?))
}

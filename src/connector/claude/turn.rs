use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::OwnedSemaphorePermit;

use super::frames::Frame;
use super::inventory::{PREFIX, SERVER_NAME};
use super::process::{redact, Process};
use super::reply::Reply;
use crate::application::{ToolResults, Turn};
use crate::domain::{Event, RelayError, Tool, Usage};

pub const SIGN_IN: &str =
    "run `mistral-openai-rs login claude`, or set CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`";
/// The CLI lists these even when all its tools are off. They reach nothing.
const HARMLESS_TOOLS: &[&str] = &["ListMcpResourcesTool", "ReadMcpResourceTool"];

/// Why a run failed.
pub struct Failure {
    pub error: RelayError,
    /// Everything the CLI said about it, to decide whether to try again.
    pub detail: String,
}

impl From<RelayError> for Failure {
    fn from(error: RelayError) -> Self {
        Self {
            error,
            detail: String::new(),
        }
    }
}

pub struct ClaudeTurn {
    process: Process,
    reply: Reply,
    has_tools: bool,
    /// The kind of error the CLI last reported.
    error_kind: Option<String>,
    resets_at: Option<u64>,
    /// Read before the turn was handed over.
    first: Option<Event>,
    /// Holds the files the CLI reads.
    _scratch: TempDir,
    _permit: OwnedSemaphorePermit,
}

impl ClaudeTurn {
    pub fn new(
        process: Process,
        tools: &[Tool],
        scratch: TempDir,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            process,
            reply: Reply::new(tools),
            has_tools: !tools.is_empty(),
            error_kind: None,
            resets_at: None,
            first: None,
            _scratch: scratch,
            _permit: permit,
        }
    }

    /// Send the conversation, then wait until the model starts to answer.
    pub async fn begin(&mut self, frames: &[Frame]) -> Result<(), Failure> {
        for (index, frame) in frames.iter().enumerate() {
            let last = index + 1 == frames.len();
            if !self.process.send(&frame.line(last)).await? {
                return Err(self.failure(&Value::Null).await);
            }
            if !frame.assistant && !last {
                self.acknowledged().await?;
            }
        }
        self.process.close_input();
        self.first = Some(self.advance().await?);
        Ok(())
    }

    /// The CLI reorders messages that arrive before it has recorded the last.
    async fn acknowledged(&mut self) -> Result<(), Failure> {
        loop {
            let event = self.process.event().await?.unwrap_or_default();
            match event["type"].as_str() {
                Some("system") => self.check(&event)?,
                Some("result") if event["is_error"] == true => {
                    return Err(self.failure(&event).await)
                }
                Some("result") if event["num_turns"].as_u64().unwrap_or(0) > 0 => {
                    return Err(RelayError::Agent(
                        "this claude CLI cannot load a history: run `claude update`".into(),
                    )
                    .into());
                }
                Some("result") => return Ok(()),
                Some(_) => {}
                None => return Err(self.failure(&event).await),
            }
        }
    }

    async fn advance(&mut self) -> Result<Event, Failure> {
        loop {
            let event = self.process.event().await?.unwrap_or_default();
            match event["type"].as_str() {
                Some("stream_event") => {
                    if let Some(event) = self.reply.absorb(&event["event"]) {
                        return Ok(event);
                    }
                }
                Some("system") => self.check(&event)?,
                Some("assistant") => {
                    let error = event["error"]
                        .as_str()
                        .or_else(|| event["message"]["error"].as_str());
                    if let Some(error) = error {
                        self.error_kind = Some(error.to_owned());
                    }
                }
                Some("rate_limit_event") => {
                    self.resets_at = event["rate_limit_info"]["resetsAt"].as_u64();
                }
                Some("result") => {
                    // The CLI refuses to run a call, then stops at its turn limit.
                    let called = self.reply.called() && event["subtype"] == "error_max_turns";
                    if self.error_kind.is_some() || (event["is_error"] == true && !called) {
                        return Err(self.failure(&event).await);
                    }
                    return self.reply.finish(usage(&event["usage"])).ok_or_else(|| {
                        RelayError::Agent("Claude finished without a reply".into()).into()
                    });
                }
                Some(_) => {}
                None => return Err(self.failure(&event).await),
            }
        }
    }

    /// Refuse to go on if the CLI could run something by itself.
    fn check(&self, event: &Value) -> Result<(), RelayError> {
        if event["subtype"] != "init" {
            return Ok(());
        }
        let own = event["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|name| !name.starts_with(PREFIX) && !HARMLESS_TOOLS.contains(name));
        if let Some(own) = own {
            return Err(RelayError::Agent(format!(
                "the claude CLI turned on its own tool {own}, stopping"
            )));
        }
        let connected = event["mcp_servers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|server| server["name"] == SERVER_NAME && server["status"] == "connected");
        if self.has_tools && !connected {
            return Err(RelayError::Agent(
                "the claude CLI could not load the caller's functions".into(),
            ));
        }
        Ok(())
    }

    /// `result` is null when the CLI ended without one.
    async fn failure(&mut self, result: &Value) -> Failure {
        let complaint = self.process.complaint().await;
        let said = redact(result["result"].as_str().unwrap_or_default());
        let detail = format!("{said} {complaint}").trim().to_owned();
        let error = match self.error_kind.as_deref() {
            Some("rate_limit") => RelayError::RateLimited(self.limit_message()),
            Some("authentication_failed") => RelayError::SignedOut(SIGN_IN.into()),
            Some("model_not_found") => RelayError::UnknownModel(detail.clone()),
            Some("invalid_request") if detail.to_lowercase().contains("too long") => {
                RelayError::ContextTooLong(detail.clone())
            }
            Some("invalid_request") => RelayError::InvalidRequest(detail.clone()),
            _ if detail.is_empty() => RelayError::AgentExited,
            _ => RelayError::Agent(detail.clone()),
        };
        Failure { error, detail }
    }

    fn limit_message(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_secs());
        match self.resets_at.and_then(|at| at.checked_sub(now)) {
            Some(left) => format!(
                "Claude plan limit reached, it resets in {}h{:02}",
                left / 3600,
                left % 3600 / 60
            ),
            None => "Claude plan limit reached".into(),
        }
    }
}

#[async_trait]
impl Turn for ClaudeTurn {
    async fn next(&mut self) -> Result<Event, RelayError> {
        if let Some(first) = self.first.take() {
            return Ok(first);
        }
        self.advance().await.map_err(|failure| failure.error)
    }

    /// Never needed: this turn is over once it reports calls.
    fn submit(&mut self, _results: ToolResults) {}
}

fn usage(usage: &Value) -> Option<Usage> {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cached = count("cache_read_input_tokens");
    usage.is_object().then(|| Usage {
        input_tokens: count("input_tokens") + count("cache_creation_input_tokens") + cached,
        output_tokens: count("output_tokens"),
        cached_tokens: cached,
    })
}

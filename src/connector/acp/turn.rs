use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::rpc::{Connection, Incoming};
use super::toolbox::{Access, Toolbox};
use crate::application::{ToolResults, Turn};
use crate::domain::{Event, FinishReason, RelayError, ToolCall, Usage};

/// The agent announces parallel calls together but asks permission for them
/// one by one. This wait lets the whole group reach the caller at once.
const SETTLE: Duration = Duration::from_millis(50);

struct Call {
    /// The agent's id. It is not unique across sessions, so callers get ours.
    agent_id: String,
    id: String,
    alias: String,
    name: String,
    arguments: Value,
    reported: bool,
    result: Option<String>,
}

struct Permission {
    request_id: Value,
    agent_id: String,
}

pub struct AcpTurn {
    connection: Arc<Connection>,
    session_id: String,
    inbox: mpsc::UnboundedReceiver<Incoming>,
    toolbox: Arc<Toolbox>,
    ready: VecDeque<Event>,
    calls: Vec<Call>,
    /// Permission requests waiting for the caller's results.
    held: Vec<Permission>,
    /// Keeps the tool address open for as long as the turn lives.
    access: Option<Access>,
}

impl AcpTurn {
    pub fn new(
        connection: Arc<Connection>,
        session_id: String,
        toolbox: Arc<Toolbox>,
        access: Option<Access>,
    ) -> Self {
        let inbox = connection.open_inbox(&session_id);
        Self {
            connection,
            session_id,
            inbox,
            toolbox,
            ready: VecDeque::new(),
            calls: Vec::new(),
            held: Vec::new(),
            access,
        }
    }

    fn absorb(&mut self, incoming: Incoming) -> Result<(), RelayError> {
        match incoming {
            Incoming::Update(update) => self.absorb_update(&update),
            Incoming::Permission { request_id, params } => {
                let agent_id = params["toolCall"]["toolCallId"].as_str().unwrap_or("");
                self.absorb_permission(request_id, agent_id.to_owned());
            }
            Incoming::PromptDone(reply) => self.ready.push_back(finished(&reply?)),
        }
        Ok(())
    }

    fn absorb_update(&mut self, update: &Value) {
        let text = || update["content"]["text"].as_str().unwrap_or("").to_owned();
        match update["sessionUpdate"].as_str().unwrap_or("") {
            "agent_message_chunk" => self.ready.push_back(Event::Text(text())),
            "agent_thought_chunk" => self.ready.push_back(Event::Reasoning(text())),
            "tool_call" => self.announce(update),
            "tool_call_update" => {
                let over = matches!(update["status"].as_str(), Some("completed" | "failed"));
                if over {
                    self.calls.retain(|call| {
                        Some(call.agent_id.as_str()) != update["toolCallId"].as_str()
                    });
                }
            }
            _ => {}
        }
    }

    /// The agent's own tools are announced too; only the caller's matter here.
    fn announce(&mut self, update: &Value) {
        let Some(agent_id) = update["toolCallId"].as_str() else {
            return;
        };
        let agent_name = update["_meta"]["tool_name"]
            .as_str()
            .or_else(|| update["title"].as_str())
            .unwrap_or("");
        let Some((alias, name)) = self.toolbox.original_name(agent_name) else {
            tracing::debug!(tool = agent_name, "the agent tried one of its own tools");
            return;
        };
        let arguments = match &update["rawInput"] {
            Value::Null => json!({}),
            arguments => arguments.clone(),
        };
        self.calls.push(Call {
            agent_id: agent_id.to_owned(),
            id: format!("call_{}", uuid::Uuid::new_v4().simple()),
            alias: alias.to_owned(),
            name: name.to_owned(),
            arguments,
            reported: false,
            result: None,
        });
    }

    fn absorb_permission(&mut self, request_id: Value, agent_id: String) {
        let permission = Permission {
            request_id,
            agent_id,
        };
        match self
            .calls
            .iter()
            .find(|call| call.agent_id == permission.agent_id)
        {
            Some(call) if call.result.is_some() => self.allow(&permission),
            Some(_) => self.held.push(permission),
            // Anything but a call to the caller's functions is refused.
            None => self.answer(&permission, "reject_once"),
        }
    }

    fn allow(&mut self, permission: &Permission) {
        let call = self
            .calls
            .iter_mut()
            .find(|call| call.agent_id == permission.agent_id);
        if let Some(call) = call {
            if let Some(result) = call.result.take() {
                self.toolbox
                    .approve(&call.alias, call.arguments.clone(), result);
                self.answer(permission, "allow_once");
            }
        }
    }

    fn answer(&self, permission: &Permission, option: &str) {
        self.connection.respond(
            &permission.request_id,
            json!({ "outcome": { "outcome": "selected", "optionId": option } }),
        );
    }

    /// The calls the caller has not seen yet.
    fn report_calls(&mut self) -> Vec<ToolCall> {
        self.calls
            .iter_mut()
            .filter(|call| !call.reported)
            .map(|call| {
                call.reported = true;
                ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.to_string(),
                }
            })
            .collect()
    }
}

#[async_trait]
impl Turn for AcpTurn {
    async fn next(&mut self) -> Result<Event, RelayError> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Ok(event);
            }
            if self.held.is_empty() {
                let incoming = self.inbox.recv().await.ok_or(RelayError::AgentExited)?;
                self.absorb(incoming)?;
                continue;
            }
            match timeout(SETTLE, self.inbox.recv()).await {
                Ok(incoming) => self.absorb(incoming.ok_or(RelayError::AgentExited)?)?,
                Err(_) => {
                    return Ok(Event::ToolCalls {
                        calls: self.report_calls(),
                        usage: None,
                    })
                }
            }
        }
    }

    fn awaits_results(&self) -> bool {
        !self.held.is_empty()
    }

    fn is_alive(&self) -> bool {
        !self.connection.is_closed()
    }

    fn submit(&mut self, mut results: ToolResults) {
        for call in &mut self.calls {
            if let Some(result) = results.remove(&call.id) {
                call.result = Some(result);
            }
        }
        for permission in std::mem::take(&mut self.held) {
            self.allow(&permission);
        }
    }
}

impl Drop for AcpTurn {
    fn drop(&mut self) {
        drop(self.access.take());
        self.connection.abandon(&self.session_id);
    }
}

fn finished(reply: &Value) -> Event {
    let reason = match reply["stopReason"].as_str() {
        Some("max_tokens" | "max_turn_requests") => FinishReason::Length,
        Some("refusal") => FinishReason::Refusal,
        _ => FinishReason::Stop,
    };
    let count = |key: &str| reply["usage"][key].as_u64().unwrap_or(0);
    let usage = reply["usage"].is_object().then(|| Usage {
        input_tokens: count("inputTokens"),
        output_tokens: count("outputTokens"),
        cached_tokens: count("cachedReadTokens"),
    });
    Event::Finished { reason, usage }
}

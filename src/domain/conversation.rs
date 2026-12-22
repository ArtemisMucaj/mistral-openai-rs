use serde_json::Value;

use super::RelayError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// An image carried inline, as base64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub mime_type: String,
    pub data: String,
}

/// A function the caller offers. The caller runs it, never this server.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Arguments as a JSON document.
    pub arguments: String,
}

/// Thinking that its model can check and read again in later turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thought {
    /// Whose thinking it is. Models refuse that of others.
    pub format: String,
    pub body: ThoughtBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThoughtBody {
    Signed { text: String, signature: String },
    Encrypted(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub images: Vec<Image>,
    /// What an assistant message thought first.
    pub thoughts: Vec<Thought>,
    /// Calls an assistant message made.
    pub tool_calls: Vec<ToolCall>,
    /// The call a tool message answers.
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
            images: Vec::new(),
            thoughts: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Required,
    Named(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum AnswerFormat {
    #[default]
    Text,
    Json,
    Schema(Value),
}

/// One chat request, with its whole history.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    /// `None` uses the agent's default model.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub tool_choice: ToolChoice,
    pub format: AnswerFormat,
}

impl Conversation {
    /// The messages, apart from the system's.
    pub fn history(&self) -> impl Iterator<Item = &Message> {
        self.messages
            .iter()
            .filter(|message| message.role != Role::System)
    }

    /// The tools that `tool_choice` leaves on offer.
    pub fn offered_tools(&self) -> Result<Vec<Tool>, RelayError> {
        match &self.tool_choice {
            ToolChoice::None => Ok(Vec::new()),
            ToolChoice::Auto | ToolChoice::Required => Ok(self.tools.clone()),
            ToolChoice::Named(name) => self
                .tools
                .iter()
                .find(|tool| &tool.name == name)
                .map(|tool| vec![tool.clone()])
                .ok_or_else(|| {
                    RelayError::InvalidRequest(format!("tool_choice names unknown tool '{name}'"))
                }),
        }
    }

    /// The system messages, and in words what agents have no setting for.
    pub fn instructions(&self) -> String {
        let mut parts: Vec<String> = self
            .messages
            .iter()
            .filter(|message| message.role == Role::System)
            .map(|message| message.text.clone())
            .collect();
        if matches!(
            self.tool_choice,
            ToolChoice::Required | ToolChoice::Named(_)
        ) {
            parts.push("You must call at least one of the caller's functions.".into());
        }
        match &self.format {
            AnswerFormat::Text => {}
            AnswerFormat::Json => {
                parts.push("Answer with one JSON object only: no prose, no code fence.".into());
            }
            AnswerFormat::Schema(schema) => parts.push(format!(
                "Answer with one JSON document only: no prose, no code fence. \
                 It must match this JSON Schema:\n{schema}"
            )),
        }
        parts.join("\n\n")
    }
}

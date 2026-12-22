use serde_json::Value;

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

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub images: Vec<Image>,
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

/// What an agent is asked to answer: a conversation rendered as one message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prompt {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub text: String,
    pub images: Vec<Image>,
    pub tools: Vec<Tool>,
}

//! Turns a conversation into the messages the CLI reads.

use serde::Serialize;
use serde_json::{json, Value};

use super::inventory::model_name;
use super::THOUGHT_FORMAT;
use crate::connector::mcp::Functions;
use crate::domain::{Conversation, Message, RelayError, Role, Thought, ThoughtBody, ToolCall};

/// Borrows its content, which may hold large images.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    message: Body<'a>,
    parent_tool_use_id: Option<&'static str>,
    session_id: &'static str,
    #[serde(rename = "shouldQuery", skip_serializing_if = "Option::is_none")]
    should_query: Option<bool>,
}

#[derive(Serialize)]
struct Body<'a> {
    role: &'static str,
    content: &'a [Value],
}

/// One message as the model sees it. Roles alternate between frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// The assistant's, or else the user's.
    pub assistant: bool,
    pub content: Vec<Value>,
}

impl Frame {
    /// The line to send. Only the last frame asks for an answer.
    pub fn line(&self, last: bool) -> Result<Vec<u8>, RelayError> {
        let role = if self.assistant { "assistant" } else { "user" };
        let line = Line {
            kind: role,
            message: Body {
                role,
                content: &self.content,
            },
            parent_tool_use_id: None,
            session_id: "",
            should_query: (!self.assistant && !last).then_some(false),
        };
        let mut line = serde_json::to_vec(&line)
            .map_err(|error| RelayError::Agent(format!("could not write a message: {error}")))?;
        line.push(b'\n');
        Ok(line)
    }

    fn is_thought(block: &Value) -> bool {
        matches!(
            block["type"].as_str(),
            Some("thinking" | "redacted_thinking")
        )
    }
}

pub fn render(
    conversation: &Conversation,
    functions: &Functions,
) -> Result<Vec<Frame>, RelayError> {
    let mut frames: Vec<Frame> = Vec::new();
    for message in conversation.history() {
        let assistant = message.role == Role::Assistant;
        let content = blocks(message, functions);
        if content.is_empty() {
            continue;
        }
        match frames.last_mut() {
            Some(last) if last.assistant == assistant => last.content.extend(content),
            _ => frames.push(Frame { assistant, content }),
        }
    }
    // The model needs tool results before anything else the user says.
    for frame in frames.iter_mut().filter(|frame| !frame.assistant) {
        frame
            .content
            .sort_by_key(|block| block["type"] != "tool_result");
    }
    let missing = match frames.last() {
        Some(last) if last.assistant => "Continue.",
        Some(_) => return Ok(frames),
        // The CLI only answers a user's message.
        None if has_instructions(conversation) => {
            "Write the reply that your instructions ask for, and nothing else."
        }
        None => {
            return Err(RelayError::InvalidRequest(
                "messages has nothing to answer".into(),
            ))
        }
    };
    frames.push(Frame {
        assistant: false,
        content: vec![text(missing)],
    });
    Ok(frames)
}

fn has_instructions(conversation: &Conversation) -> bool {
    conversation
        .messages
        .iter()
        .any(|message| message.role == Role::System && !message.text.trim().is_empty())
}

/// Returns whether there were any.
pub fn drop_thoughts(frames: &mut Vec<Frame>) -> bool {
    let mut dropped = false;
    for frame in frames.iter_mut() {
        let before = frame.content.len();
        frame.content.retain(|block| !Frame::is_thought(block));
        dropped |= frame.content.len() < before;
    }
    frames.retain(|frame| !frame.content.is_empty());
    dropped
}

fn blocks(message: &Message, functions: &Functions) -> Vec<Value> {
    let mut content: Vec<Value> = message
        .thoughts
        .iter()
        .filter(|thought| thought.format == THOUGHT_FORMAT)
        .map(thought)
        .collect();
    if message.role == Role::User && message.text.starts_with('/') {
        // The CLI would run it as a command, but not after a line break.
        content.push(text(&format!("\n{}", message.text)));
    } else if !message.text.trim().is_empty() {
        content.push(text(&message.text));
    }
    content.extend(message.images.iter().map(|image| {
        json!({ "type": "image", "source": {
            "type": "base64", "media_type": image.mime_type, "data": image.data,
        }})
    }));
    if message.role == Role::Tool {
        let mut result = json!({
            "type": "tool_result",
            "tool_use_id": call_id(message.tool_call_id.as_deref().unwrap_or_default()),
        });
        if !content.is_empty() {
            result["content"] = content.into();
        }
        return vec![result];
    }
    content.extend(
        message
            .tool_calls
            .iter()
            .map(|call| tool_use(call, functions)),
    );
    content
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn thought(thought: &Thought) -> Value {
    match &thought.body {
        ThoughtBody::Signed { text, signature } => {
            json!({ "type": "thinking", "thinking": text, "signature": signature })
        }
        ThoughtBody::Encrypted(data) => json!({ "type": "redacted_thinking", "data": data }),
    }
}

fn tool_use(call: &ToolCall, functions: &Functions) -> Value {
    let input = match serde_json::from_str(&call.arguments) {
        Ok(Value::Object(input)) => Value::Object(input),
        _ if call.arguments.trim().is_empty() => json!({}),
        _ => json!({ "raw": call.arguments }),
    };
    json!({
        "type": "tool_use",
        "id": call_id(&call.id),
        "name": model_name(functions, &call.name),
        "input": input,
    })
}

/// Ids made by another model may hold characters that Claude refuses.
fn call_id(id: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !id.is_empty() && id.len() <= 64 && id.chars().all(allowed) {
        return id.to_owned();
    }
    let name = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, id.as_bytes());
    format!("id_{}", name.simple())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(messages: Vec<Message>) -> Result<Vec<Frame>, RelayError> {
        render(
            &conversation(messages),
            &crate::connector::claude::inventory::functions(Vec::new()),
        )
    }

    fn conversation(messages: Vec<Message>) -> Conversation {
        Conversation {
            messages,
            ..Conversation::default()
        }
    }

    #[test]
    fn merges_roles_and_puts_results_first() {
        let mut ask = Message::new(Role::Assistant, "");
        for format in [THOUGHT_FORMAT, "another-model"] {
            ask.thoughts.push(Thought {
                format: format.into(),
                body: ThoughtBody::Signed {
                    text: "Hm".into(),
                    signature: "s".into(),
                },
            });
        }
        ask.tool_calls.push(ToolCall {
            id: "a:1".into(),
            name: "now".into(),
            arguments: String::new(),
        });
        let mut result = Message::new(Role::Tool, "noon");
        result.tool_call_id = Some("a:1".into());
        let mut frames = rendered(vec![
            Message::new(Role::System, "Be terse."),
            Message::new(Role::User, "Time?"),
            ask,
            Message::new(Role::User, "Quick!"),
            result,
        ])
        .unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[1].content[0]["type"], "thinking");
        assert_eq!(frames[1].content[1]["name"], "mcp__caller__now");
        assert_eq!(frames[2].content[0]["type"], "tool_result");
        assert_eq!(
            frames[2].content[0]["tool_use_id"],
            frames[1].content[1]["id"]
        );
        assert!(drop_thoughts(&mut frames));
        assert!(!drop_thoughts(&mut frames));
    }

    #[test]
    fn asks_to_go_on_after_an_assistant_message() {
        let frames = rendered(vec![
            Message::new(Role::User, "Count"),
            Message::new(Role::Assistant, "One"),
        ])
        .unwrap();
        assert_eq!(frames[2].content[0]["text"], "Continue.");
    }

    #[test]
    fn answers_instructions_alone_but_not_nothing() {
        let frames = rendered(vec![Message::new(Role::System, "Say hello.")]).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(!frames[0].assistant);
        assert_eq!(
            frames[0].content[0]["text"],
            "Write the reply that your instructions ask for, and nothing else."
        );
        assert!(rendered(vec![Message::new(Role::System, " ")]).is_err());
        assert!(rendered(Vec::new()).is_err());
    }
}

//! Turns a conversation into the messages the CLI reads.

use serde_json::{json, Value};

use super::inventory::PREFIX;
use crate::domain::{Conversation, Message, RelayError, Role, Thought, ToolCall};

/// One message as the model sees it. Roles alternate between frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// The assistant's, or else the user's.
    pub assistant: bool,
    pub content: Vec<Value>,
}

impl Frame {
    /// The line to send. Only the last frame asks for an answer.
    pub fn line(&self, last: bool) -> String {
        let role = if self.assistant { "assistant" } else { "user" };
        let mut line = json!({
            "type": role,
            "message": { "role": role, "content": self.content },
            "parent_tool_use_id": null,
            "session_id": "",
        });
        if !self.assistant && !last {
            line["shouldQuery"] = false.into();
        }
        format!("{line}\n")
    }

    fn is_thought(block: &Value) -> bool {
        matches!(
            block["type"].as_str(),
            Some("thinking" | "redacted_thinking")
        )
    }
}

pub fn render(conversation: &Conversation) -> Result<Vec<Frame>, RelayError> {
    let mut frames: Vec<Frame> = Vec::new();
    for message in conversation.history() {
        let assistant = message.role == Role::Assistant;
        let content = blocks(message);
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
    match frames.last() {
        None => Err(RelayError::InvalidRequest(
            "messages has nothing to answer".into(),
        )),
        Some(last) if last.assistant => {
            frames.push(Frame {
                assistant: false,
                content: vec![text("Continue.")],
            });
            Ok(frames)
        }
        Some(_) => Ok(frames),
    }
}

pub fn has_thoughts(frames: &[Frame]) -> bool {
    frames
        .iter()
        .any(|frame| frame.content.iter().any(Frame::is_thought))
}

pub fn drop_thoughts(frames: &mut Vec<Frame>) {
    for frame in frames.iter_mut() {
        frame.content.retain(|block| !Frame::is_thought(block));
    }
    frames.retain(|frame| !frame.content.is_empty());
}

fn blocks(message: &Message) -> Vec<Value> {
    let mut content: Vec<Value> = message.thoughts.iter().map(thought).collect();
    if !message.text.trim().is_empty() {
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
    content.extend(message.tool_calls.iter().map(call));
    content
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn thought(thought: &Thought) -> Value {
    match thought {
        Thought::Signed { text, signature } => {
            json!({ "type": "thinking", "thinking": text, "signature": signature })
        }
        Thought::Encrypted(data) => json!({ "type": "redacted_thinking", "data": data }),
    }
}

fn call(call: &ToolCall) -> Value {
    let input = match serde_json::from_str(&call.arguments) {
        Ok(Value::Object(input)) => Value::Object(input),
        _ if call.arguments.trim().is_empty() => json!({}),
        _ => json!({ "raw": call.arguments }),
    };
    json!({
        "type": "tool_use",
        "id": call_id(&call.id),
        "name": format!("{PREFIX}{}", call.name),
        "input": input,
    })
}

/// Ids made by another model may hold characters that Claude refuses.
fn call_id(id: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !id.is_empty() && id.len() <= 64 && id.chars().all(allowed) {
        return id.to_owned();
    }
    let hex: String = id.bytes().map(|byte| format!("{byte:02x}")).collect();
    if hex.len() < 60 {
        return format!("id_{hex}");
    }
    let name = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, id.as_bytes());
    format!("id_{}", name.simple())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation(messages: Vec<Message>) -> Conversation {
        Conversation {
            messages,
            ..Conversation::default()
        }
    }

    #[test]
    fn merges_roles_and_puts_results_first() {
        let mut ask = Message::new(Role::Assistant, "");
        ask.thoughts.push(Thought::Signed {
            text: "Hm".into(),
            signature: "s".into(),
        });
        ask.tool_calls.push(ToolCall {
            id: "a:1".into(),
            name: "now".into(),
            arguments: String::new(),
        });
        let mut result = Message::new(Role::Tool, "noon");
        result.tool_call_id = Some("a:1".into());
        let mut frames = render(&conversation(vec![
            Message::new(Role::System, "Be terse."),
            Message::new(Role::User, "Time?"),
            ask,
            Message::new(Role::User, "Quick!"),
            result,
        ]))
        .unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[1].content[0]["type"], "thinking");
        assert_eq!(frames[1].content[1]["name"], "mcp__caller__now");
        assert_eq!(frames[2].content[0]["type"], "tool_result");
        assert_eq!(
            frames[2].content[0]["tool_use_id"],
            frames[1].content[1]["id"]
        );
        assert!(has_thoughts(&frames));
        drop_thoughts(&mut frames);
        assert!(!has_thoughts(&frames));
    }

    #[test]
    fn asks_to_go_on_after_an_assistant_message() {
        let frames = render(&conversation(vec![
            Message::new(Role::User, "Count"),
            Message::new(Role::Assistant, "One"),
        ]))
        .unwrap();
        assert_eq!(frames[2].content[0]["text"], "Continue.");
        assert!(render(&conversation(vec![Message::new(Role::System, "x")])).is_err());
    }
}

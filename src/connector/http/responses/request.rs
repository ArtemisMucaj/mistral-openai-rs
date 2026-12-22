//! Wire types of `POST /v1/responses`.
//!
//! Fields with no equivalent in the agent, such as `temperature` and
//! `max_output_tokens`, are accepted and ignored: most clients always send them.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use super::super::reasoning;
use super::super::wire::{image, invalid, parameters};
use crate::domain::{
    AnswerFormat, Conversation, Message, RelayError, Role, Tool, ToolCall, ToolChoice,
};

#[derive(Debug, Deserialize)]
pub struct ResponsesRequest {
    pub model: Option<String>,
    pub instructions: Option<String>,
    input: Option<Value>,
    #[serde(default)]
    pub stream: bool,
    pub store: Option<bool>,
    pub previous_response_id: Option<String>,
    pub tools: Option<Vec<Value>>,
    pub tool_choice: Option<Value>,
    pub text: Option<Value>,
    pub reasoning: Option<Value>,
    pub metadata: Option<Value>,
    include: Option<Vec<String>>,
    background: Option<bool>,
    conversation: Option<Value>,
    prompt: Option<Value>,
}

impl ResponsesRequest {
    /// Whether the client keeps the thinking itself, to send it back.
    pub fn wants_sealed_thinking(&self) -> bool {
        let include = self.include.as_deref().unwrap_or_default();
        include
            .iter()
            .any(|name| name == "reasoning.encrypted_content")
    }

    /// The conversation, and the part of it this request added.
    pub fn into_conversation(
        self,
        past: &[Arc<Vec<Message>>],
    ) -> Result<(Conversation, Vec<Message>), RelayError> {
        if self.background == Some(true) {
            return Err(invalid("background responses are not supported"));
        }
        if self.conversation.is_some() {
            return Err(invalid(
                "conversation is not supported, use previous_response_id",
            ));
        }
        if self.prompt.is_some() {
            return Err(invalid("stored prompts are not supported"));
        }
        let input = match self.input {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::String(text)) => vec![Message::new(Role::User, text)],
            Some(Value::Array(items)) => messages(&items)?,
            Some(_) => return Err(invalid("input must be a string or a list of items")),
        };
        // Instructions apply to one request only, so they are not kept.
        let messages = self
            .instructions
            .filter(|text| !text.is_empty())
            .map(|text| Message::new(Role::System, text))
            .into_iter()
            .chain(past.iter().flat_map(|block| block.iter().cloned()))
            .chain(input.iter().cloned())
            .collect();
        let conversation = Conversation {
            model: self.model.filter(|model| !model.is_empty()),
            effort: self
                .reasoning
                .and_then(|reasoning| reasoning["effort"].as_str().map(str::to_owned)),
            messages,
            tools: self
                .tools
                .unwrap_or_default()
                .into_iter()
                .map(tool)
                .collect::<Result<_, _>>()?,
            tool_choice: tool_choice(self.tool_choice.as_ref())?,
            format: answer_format(self.text)?,
        };
        Ok((conversation, input))
    }
}

fn messages(items: &[Value]) -> Result<Vec<Message>, RelayError> {
    let mut messages: Vec<Message> = Vec::new();
    for item in items {
        match item["type"].as_str() {
            None | Some("message") => {
                let mut message = message(item)?;
                // The thinking before an answer is part of its message.
                if message.role == Role::Assistant {
                    if let Some(thinking) = messages.pop_if(|last| only_thinks(last)) {
                        message.thoughts = thinking.thoughts;
                    }
                }
                messages.push(message);
            }
            Some("function_call") => {
                let call = ToolCall {
                    id: field(item, "call_id")?,
                    name: field(item, "name")?,
                    arguments: field(item, "arguments")?,
                };
                // One answer is several items here, but a single message.
                current_answer(&mut messages).tool_calls.push(call);
            }
            Some("function_call_output") => {
                let mut message = Message::new(Role::Tool, "");
                message.tool_call_id = Some(field(item, "call_id")?);
                read_content(&mut message, &item["output"])?;
                if !message.images.is_empty() {
                    return Err(invalid("function results can only hold text"));
                }
                messages.push(message);
            }
            // Without its signature no model could check it, so it is left out.
            Some("reasoning") => {
                let content = item["encrypted_content"].as_str();
                if let Some(thought) = content.and_then(reasoning::unseal) {
                    current_answer(&mut messages).thoughts.push(thought);
                }
            }
            Some("item_reference") => {
                return Err(invalid(
                    "item_reference is not supported, send the item or use previous_response_id",
                ));
            }
            Some(other) => return Err(invalid(format!("unsupported input item '{other}'"))),
        }
    }
    // Thinking that led to no answer.
    messages.retain(|message| !only_thinks(message));
    Ok(messages)
}

/// The assistant message at the end, added if there is none.
fn current_answer(messages: &mut Vec<Message>) -> &mut Message {
    if messages.last().map(|last| last.role) != Some(Role::Assistant) {
        messages.push(Message::new(Role::Assistant, ""));
    }
    let last = messages.len() - 1;
    &mut messages[last]
}

fn only_thinks(message: &Message) -> bool {
    !message.thoughts.is_empty() && message.text.is_empty() && message.tool_calls.is_empty()
}

fn field(item: &Value, name: &str) -> Result<String, RelayError> {
    item[name].as_str().map(str::to_owned).ok_or_else(|| {
        let kind = item["type"].as_str().unwrap_or("message");
        invalid(format!("a {kind} item needs '{name}'"))
    })
}

fn message(item: &Value) -> Result<Message, RelayError> {
    let role = match field(item, "role")?.as_str() {
        "system" | "developer" => Role::System,
        "user" => Role::User,
        "assistant" => Role::Assistant,
        other => return Err(invalid(format!("unsupported role '{other}'"))),
    };
    let mut message = Message::new(role, "");
    read_content(&mut message, &item["content"])?;
    Ok(message)
}

fn read_content(message: &mut Message, content: &Value) -> Result<(), RelayError> {
    let parts = match content {
        Value::String(text) => {
            message.text = text.clone();
            return Ok(());
        }
        Value::Array(parts) => parts,
        _ => return Err(invalid("content must be a string or a list of parts")),
    };
    let mut texts = Vec::new();
    for part in parts {
        match part["type"].as_str().unwrap_or_default() {
            "input_text" | "output_text" => texts.push(field(part, "text")?),
            "refusal" => texts.push(field(part, "refusal")?),
            "input_image" => message.images.push(image(&field(part, "image_url")?)?),
            other => return Err(invalid(format!("unsupported content part '{other}'"))),
        }
    }
    message.text = texts.join("\n");
    Ok(())
}

fn tool(mut wire: Value) -> Result<Tool, RelayError> {
    match wire["type"].as_str() {
        Some("function") => Ok(Tool {
            name: field(&wire, "name")?,
            description: wire["description"].as_str().unwrap_or_default().to_owned(),
            parameters: parameters(wire.get_mut("parameters").map(Value::take)),
        }),
        other => Err(invalid(format!(
            "unsupported tool type '{}', only functions are available",
            other.unwrap_or_default()
        ))),
    }
}

fn tool_choice(choice: Option<&Value>) -> Result<ToolChoice, RelayError> {
    match choice {
        None | Some(Value::Null) => Ok(ToolChoice::Auto),
        Some(Value::String(mode)) => match mode.as_str() {
            "auto" => Ok(ToolChoice::Auto),
            "none" => Ok(ToolChoice::None),
            "required" => Ok(ToolChoice::Required),
            other => Err(invalid(format!("unsupported tool_choice '{other}'"))),
        },
        Some(choice) if choice["type"] == "function" => {
            field(choice, "name").map(ToolChoice::Named)
        }
        Some(_) => Err(invalid("tool_choice can only name a function")),
    }
}

fn answer_format(text: Option<Value>) -> Result<AnswerFormat, RelayError> {
    let Some(mut format) = text.and_then(|mut text| text.get_mut("format").map(Value::take)) else {
        return Ok(AnswerFormat::Text);
    };
    match format["type"].as_str() {
        None | Some("text") => Ok(AnswerFormat::Text),
        Some("json_object") => Ok(AnswerFormat::Json),
        Some("json_schema") => Ok(AnswerFormat::Schema(format["schema"].take())),
        Some(other) => Err(invalid(format!("unsupported text format '{other}'"))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::domain::{Thought, ThoughtBody};

    fn parse(body: Value) -> Result<Conversation, RelayError> {
        let request: ResponsesRequest = serde_json::from_value(body).unwrap();
        Ok(request.into_conversation(&[])?.0)
    }

    #[test]
    fn reads_items_tools_and_format() {
        let conversation = parse(json!({
            "instructions": "Be brief.",
            "reasoning": { "effort": "high", "summary": "auto" },
            "input": [
                { "role": "user", "content": [
                    { "type": "input_text", "text": "Weather here?" },
                    { "type": "input_image", "image_url": "data:image/png;base64,AAAA" },
                ]},
                { "type": "reasoning", "summary": [] },
                { "type": "message", "role": "assistant", "content": [
                    { "type": "output_text", "text": "Looking." },
                ]},
                { "type": "function_call", "call_id": "a", "name": "get", "arguments": "{}" },
                { "type": "function_call", "call_id": "b", "name": "get", "arguments": "{}" },
                { "type": "function_call_output", "call_id": "a", "output": "sun" },
                { "type": "function_call_output", "call_id": "b", "output": [
                    { "type": "input_text", "text": "rain" },
                ]},
            ],
            "tools": [{ "type": "function", "name": "get", "parameters": null }],
            "tool_choice": { "type": "function", "name": "get" },
            "text": { "format": { "type": "json_schema", "name": "x", "schema": { "a": 1 } } },
        }))
        .unwrap();
        let messages = &conversation.messages;
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0].role, Role::System);
        assert_eq!(messages[1].images.len(), 1);
        assert_eq!(messages[2].text, "Looking.");
        assert_eq!(messages[2].tool_calls.len(), 2);
        assert_eq!(messages[4].text, "rain");
        assert_eq!(conversation.effort.as_deref(), Some("high"));
        assert_eq!(conversation.tools[0].parameters["type"], "object");
        assert_eq!(conversation.tool_choice, ToolChoice::Named("get".into()));
        assert_eq!(conversation.format, AnswerFormat::Schema(json!({ "a": 1 })));
    }

    #[test]
    fn thinking_joins_the_answer_after_it() {
        let thought = |text: &str| Thought {
            format: "f".into(),
            body: ThoughtBody::Signed {
                text: text.into(),
                signature: "s".into(),
            },
        };
        let item = |text: &str| {
            json!({
                "type": "reasoning", "summary": [],
                "encrypted_content": reasoning::seal(&thought(text)),
            })
        };
        let conversation = parse(json!({ "input": [
            { "role": "user", "content": "a" },
            item("1"),
            item("2"),
            { "role": "assistant", "content": "b" },
            { "type": "function_call", "call_id": "c", "name": "get", "arguments": "{}" },
            { "type": "function_call_output", "call_id": "c", "output": "d" },
            { "type": "reasoning", "summary": [], "encrypted_content": "from elsewhere" },
            { "role": "assistant", "content": "e" },
            { "role": "user", "content": "f" },
            item("cut short"),
            { "role": "user", "content": "g" },
        ]}))
        .unwrap();
        let messages = &conversation.messages;
        let texts: Vec<_> = messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["a", "b", "d", "e", "f", "g"]);
        assert_eq!(messages[1].thoughts, [thought("1"), thought("2")]);
        assert_eq!(messages[1].tool_calls.len(), 1);
        assert!(messages[3].thoughts.is_empty());
    }

    #[test]
    fn refuses_what_it_cannot_honour() {
        for extra in [
            json!({ "tools": [{ "type": "web_search" }] }),
            json!({ "background": true }),
            json!({ "conversation": "conv_1" }),
            json!({ "input": [{ "type": "item_reference", "id": "x" }] }),
            json!({ "input": [{ "role": "user", "content": [{ "type": "input_file" }] }] }),
        ] {
            let mut body = json!({ "input": "hi" });
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(parse(body).is_err(), "{extra}");
        }
    }
}

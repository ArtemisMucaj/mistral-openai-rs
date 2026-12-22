//! Wire types of `POST /v1/chat/completions`.
//!
//! Fields with no equivalent in the agent, such as `temperature` and
//! `max_tokens`, are accepted and ignored: most clients always send them.

use serde::Deserialize;
use serde_json::Value;

use super::super::reasoning;
use super::super::wire::{image, invalid, parameters};
use crate::domain::{
    AnswerFormat, Conversation, Message, RelayError, Role, Tool, ToolCall, ToolChoice,
};

#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    pub model: Option<String>,
    messages: Vec<WireMessage>,
    #[serde(default)]
    pub stream: bool,
    stream_options: Option<StreamOptions>,
    tools: Option<Vec<WireTool>>,
    tool_choice: Option<Value>,
    response_format: Option<Value>,
    reasoning_effort: Option<String>,
    n: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct StreamOptions {
    #[serde(default)]
    include_usage: bool,
}

#[derive(Debug, Deserialize)]
struct WireMessage {
    role: String,
    content: Option<Content>,
    tool_calls: Option<Vec<WireCall>>,
    tool_call_id: Option<String>,
    reasoning_details: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Parts(Vec<Part>),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part {
    Text { text: String },
    Refusal { refusal: String },
    ImageUrl { image_url: ImageUrl },
}

#[derive(Debug, Deserialize)]
struct ImageUrl {
    url: String,
}

#[derive(Debug, Deserialize)]
struct WireCall {
    id: String,
    function: CalledFunction,
}

#[derive(Debug, Deserialize)]
struct CalledFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

#[derive(Debug, Deserialize)]
struct WireTool {
    #[serde(rename = "type")]
    kind: String,
    function: Option<OfferedFunction>,
}

#[derive(Debug, Deserialize)]
struct OfferedFunction {
    name: String,
    description: Option<String>,
    parameters: Option<Value>,
}

impl ChatRequest {
    pub fn wants_usage(&self) -> bool {
        self.stream_options
            .as_ref()
            .is_some_and(|options| options.include_usage)
    }

    pub fn into_conversation(self) -> Result<Conversation, RelayError> {
        if self.n.is_some_and(|n| n != 1) {
            return Err(invalid("only n=1 is supported"));
        }
        Ok(Conversation {
            model: self.model.filter(|model| !model.is_empty()),
            effort: self.reasoning_effort,
            messages: self
                .messages
                .into_iter()
                .map(message)
                .collect::<Result<_, _>>()?,
            tools: self
                .tools
                .unwrap_or_default()
                .into_iter()
                .map(tool)
                .collect::<Result<_, _>>()?,
            tool_choice: tool_choice(self.tool_choice.as_ref())?,
            format: answer_format(self.response_format)?,
        })
    }
}

fn message(wire: WireMessage) -> Result<Message, RelayError> {
    let role = match wire.role.as_str() {
        "system" | "developer" => Role::System,
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "tool" => Role::Tool,
        other => return Err(invalid(format!("unsupported role '{other}'"))),
    };
    if role == Role::Tool && wire.tool_call_id.is_none() {
        return Err(invalid("a tool message needs a tool_call_id"));
    }
    let mut message = Message::new(role, "");
    match wire.content {
        None => {}
        Some(Content::Text(text)) => message.text = text,
        Some(Content::Parts(parts)) => {
            let mut texts = Vec::new();
            for part in parts {
                match part {
                    Part::Text { text } | Part::Refusal { refusal: text } => texts.push(text),
                    Part::ImageUrl { image_url } => message.images.push(image(&image_url.url)?),
                }
            }
            message.text = texts.join("\n");
        }
    }
    message.thoughts = reasoning::thoughts(&wire.reasoning_details.unwrap_or_default());
    message.tool_calls = wire
        .tool_calls
        .unwrap_or_default()
        .into_iter()
        .map(|call| ToolCall {
            id: call.id,
            name: call.function.name,
            arguments: call.function.arguments,
        })
        .collect();
    message.tool_call_id = wire.tool_call_id;
    Ok(message)
}

fn tool(wire: WireTool) -> Result<Tool, RelayError> {
    match wire.function {
        Some(function) if wire.kind == "function" => Ok(Tool {
            name: function.name,
            description: function.description.unwrap_or_default(),
            parameters: parameters(function.parameters),
        }),
        _ => Err(invalid(format!("unsupported tool type '{}'", wire.kind))),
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
        Some(choice) => choice["function"]["name"]
            .as_str()
            .map(|name| ToolChoice::Named(name.to_owned()))
            .ok_or_else(|| invalid("tool_choice needs a function name")),
    }
}

fn answer_format(format: Option<Value>) -> Result<AnswerFormat, RelayError> {
    let Some(mut format) = format else {
        return Ok(AnswerFormat::Text);
    };
    match format["type"].as_str() {
        None | Some("text") => Ok(AnswerFormat::Text),
        Some("json_object") => Ok(AnswerFormat::Json),
        Some("json_schema") => format
            .pointer_mut("/json_schema/schema")
            .map(|schema| AnswerFormat::Schema(schema.take()))
            .ok_or_else(|| invalid("response_format needs a json_schema with a schema")),
        Some(other) => Err(invalid(format!("unsupported response_format '{other}'"))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(body: Value) -> Result<Conversation, RelayError> {
        serde_json::from_value::<ChatRequest>(body)
            .unwrap()
            .into_conversation()
    }

    #[test]
    fn reads_parts_images_and_tools() {
        let conversation = parse(json!({
            "model": "m",
            "temperature": 0.2,
            "messages": [{ "role": "user", "content": [
                { "type": "text", "text": "What is this?" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
            ]}],
            "tools": [{ "type": "function", "function": { "name": "now" } }],
            "tool_choice": { "type": "function", "function": { "name": "now" } },
        }))
        .unwrap();
        assert_eq!(conversation.messages[0].images[0].mime_type, "image/png");
        assert_eq!(conversation.tools[0].parameters["type"], "object");
        assert_eq!(conversation.tool_choice, ToolChoice::Named("now".into()));
    }

    #[test]
    fn refuses_what_it_cannot_honour() {
        let user = json!([{ "role": "user", "content": "hi" }]);
        assert!(parse(json!({ "messages": user, "n": 2 })).is_err());
        assert!(parse(json!({ "messages": user, "tools": [{ "type": "web_search" }] })).is_err());
        assert!(parse(json!({ "messages": [{ "role": "user", "content": [
            { "type": "image_url", "image_url": { "url": "https://example.com/a.png" } },
        ]}]}))
        .is_err());
        for schema in [json!("x"), json!([]), Value::Null] {
            let format = json!({ "type": "json_schema", "json_schema": schema });
            assert!(parse(json!({ "messages": user, "response_format": format })).is_err());
        }
    }
}

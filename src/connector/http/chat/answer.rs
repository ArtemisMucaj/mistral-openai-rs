//! Turns agent events into a chat completion, buffered or streamed.

use std::convert::Infallible;
use std::sync::Arc;

use axum::response::sse::{Event as Frame, KeepAlive, Sse};
use axum::Json;
use futures_util::Stream;
use serde_json::{json, Map, Value};

use super::super::error::ApiError;
use super::super::wire::now;
use crate::application::{Relay, Turn};
use crate::domain::{Event, FinishReason, ToolCall, Usage};

use super::reasoning;

/// The fields every chunk of one answer repeats.
pub struct Header {
    id: String,
    created: u64,
    model: String,
}

impl Header {
    pub fn new(model: Option<&str>) -> Self {
        Self {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            created: now(),
            model: model.unwrap_or("default").to_owned(),
        }
    }

    fn wrap(&self, object: &str, choices: Value) -> Value {
        json!({
            "id": self.id,
            "object": object,
            "created": self.created,
            "model": self.model,
            "choices": choices,
        })
    }

    fn chunk(&self, delta: Value, finish_reason: Option<&str>) -> Value {
        self.wrap(
            "chat.completion.chunk",
            json!([{ "index": 0, "delta": delta, "finish_reason": finish_reason }]),
        )
    }

    fn usage(&self, usage: Usage) -> Value {
        let mut body = self.wrap("chat.completion.chunk", json!([]));
        body["usage"] = usage_json(usage);
        body
    }
}

pub async fn buffer(
    relay: &Relay,
    mut turn: Box<dyn Turn>,
    header: &Header,
) -> Result<Json<Value>, ApiError> {
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut details = Vec::new();
    let mut message = Map::from_iter([("role".to_owned(), json!("assistant"))]);
    let (finish_reason, usage) = loop {
        match turn.next().await? {
            Event::Text(chunk) => text.push_str(&chunk),
            Event::Reasoning(chunk) => reasoning.push_str(&chunk),
            Event::Thought(thought) => details.push(reasoning::detail(&thought)),
            Event::ToolCalls {
                calls,
                usage,
                paused,
            } => {
                message.insert("tool_calls".into(), calls.iter().map(call_json).collect());
                if paused {
                    relay.suspend(turn, calls.into_iter().map(|call| call.id));
                }
                break ("tool_calls", usage);
            }
            Event::Finished { reason, usage } => break (finish_name(reason), usage),
        }
    };
    let content = if text.is_empty() && message.contains_key("tool_calls") {
        Value::Null
    } else {
        text.into()
    };
    message.insert("content".into(), content);
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), reasoning.into());
    }
    if !details.is_empty() {
        message.insert("reasoning_details".into(), details.into());
    }
    let mut body = header.wrap(
        "chat.completion",
        json!([{ "index": 0, "message": message, "finish_reason": finish_reason }]),
    );
    if let Some(usage) = usage {
        body["usage"] = usage_json(usage);
    }
    Ok(Json(body))
}

/// Waits for the first event before answering, so that an early failure such as
/// a rate limit still gets its own HTTP status.
///
/// A client that disconnects drops the stream, and with it the turn.
pub async fn stream(
    relay: Arc<Relay>,
    mut turn: Box<dyn Turn>,
    header: Header,
    include_usage: bool,
) -> Result<Sse<impl Stream<Item = Result<Frame, Infallible>>>, ApiError> {
    let mut event = Ok(turn.next().await?);
    let frames = async_stream::stream! {
        let frame = |body: Value| Ok(Frame::default().data(body.to_string()));
        yield frame(header.chunk(json!({ "role": "assistant", "content": "" }), None));
        loop {
            match event {
                Ok(Event::Text(text)) => {
                    yield frame(header.chunk(json!({ "content": text }), None));
                }
                Ok(Event::Reasoning(text)) => {
                    yield frame(header.chunk(json!({ "reasoning_content": text }), None));
                }
                Ok(Event::Thought(thought)) => {
                    let details = json!({ "reasoning_details": [reasoning::detail(&thought)] });
                    yield frame(header.chunk(details, None));
                }
                Ok(Event::ToolCalls { calls, usage, paused }) => {
                    let deltas: Value = calls
                        .iter()
                        .enumerate()
                        .map(|(index, call)| {
                            let mut delta = call_json(call);
                            delta["index"] = index.into();
                            delta
                        })
                        .collect();
                    // Suspend first: the client may answer as soon as it reads this.
                    if paused {
                        relay.suspend(turn, calls.into_iter().map(|call| call.id));
                    }
                    yield frame(header.chunk(json!({ "tool_calls": deltas }), None));
                    yield frame(header.chunk(json!({}), Some("tool_calls")));
                    if let Some(usage) = usage.filter(|_| include_usage) {
                        yield frame(header.usage(usage));
                    }
                    break;
                }
                Ok(Event::Finished { reason, usage }) => {
                    yield frame(header.chunk(json!({}), Some(finish_name(reason))));
                    if let Some(usage) = usage.filter(|_| include_usage) {
                        yield frame(header.usage(usage));
                    }
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "the answer was cut short");
                    yield frame(ApiError::from(error).body());
                    break;
                }
            }
            event = turn.next().await;
        }
        yield Ok(Frame::default().data("[DONE]"));
    };
    Ok(Sse::new(frames).keep_alive(KeepAlive::default()))
}

fn call_json(call: &ToolCall) -> Value {
    json!({
        "id": call.id,
        "type": "function",
        "function": { "name": call.name, "arguments": call.arguments },
    })
}

fn finish_name(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::Refusal => "content_filter",
    }
}

fn usage_json(usage: Usage) -> Value {
    json!({
        "prompt_tokens": usage.input_tokens,
        "completion_tokens": usage.output_tokens,
        "total_tokens": usage.input_tokens + usage.output_tokens,
        "prompt_tokens_details": { "cached_tokens": usage.cached_tokens },
    })
}

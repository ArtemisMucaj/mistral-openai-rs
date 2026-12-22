//! Builds a response object, and the events that describe how it grows.

use serde_json::{json, Value};

use super::super::error::ApiError;
use super::super::reasoning;
use super::request::ResponsesRequest;
use crate::connector::clock::now;
use crate::domain::{Event, FinishReason, Message, Role, Thought, ToolCall, Usage};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Message,
    Reasoning,
}

/// The item that text is being added to. It is always the last one.
struct OpenItem {
    kind: Kind,
    id: String,
    text: String,
}

pub struct Answer {
    /// The response, apart from its output.
    body: Value,
    output: Vec<Value>,
    open: Option<OpenItem>,
    message: Message,
    /// Whether the client asked for the signed thinking.
    sealed: bool,
    sequence: u64,
}

impl Answer {
    pub fn new(request: &ResponsesRequest) -> Self {
        let or = |value: &Option<Value>, default: Value| value.clone().unwrap_or(default);
        let body = json!({
            "id": new_id("resp"),
            "object": "response",
            "created_at": now(),
            "status": "in_progress",
            "error": null,
            "incomplete_details": null,
            "instructions": request.instructions,
            "metadata": or(&request.metadata, json!({})),
            "model": request.model.as_deref().unwrap_or("default"),
            "output": [],
            "parallel_tool_calls": true,
            "previous_response_id": request.previous_response_id,
            "reasoning": or(&request.reasoning, json!({ "effort": null, "summary": null })),
            "store": request.store.unwrap_or(true),
            "text": or(&request.text, json!({ "format": { "type": "text" } })),
            "tool_choice": or(&request.tool_choice, json!("auto")),
            "tools": request.tools.as_deref().unwrap_or_default(),
            "usage": null,
        });
        Self {
            body,
            output: Vec::new(),
            open: None,
            message: Message::new(Role::Assistant, ""),
            sealed: request.wants_sealed_thinking(),
            sequence: 0,
        }
    }

    pub fn id(&self) -> &str {
        self.body["id"].as_str().unwrap_or_default()
    }

    /// The answer as a message of the conversation.
    pub fn message(&self) -> Message {
        self.message.clone()
    }

    pub fn into_body(mut self) -> Value {
        self.body["output"] = self.output.into();
        self.body
    }

    pub fn start(&mut self) -> Vec<Value> {
        let events = ["response.created", "response.in_progress"]
            .map(|kind| json!({ "type": kind, "response": self.body }));
        self.number(events.into())
    }

    pub fn push(&mut self, event: Event) -> Vec<Value> {
        let mut events = Vec::new();
        match event {
            Event::Text(text) => {
                self.message.text.push_str(&text);
                self.write(Kind::Message, &text, &mut events);
            }
            Event::Reasoning(text) => self.write(Kind::Reasoning, &text, &mut events),
            Event::Thought(thought) => {
                if self.sealed {
                    self.seal(&thought, &mut events);
                }
                self.message.thoughts.push(thought);
            }
            Event::ToolCalls { calls, usage, .. } => {
                self.body["usage"] = usage.map_or(Value::Null, usage_json);
                self.close("completed", &mut events);
                for call in calls {
                    self.call(&call, &mut events);
                    self.message.tool_calls.push(call);
                }
                self.finish("completed", &mut events);
            }
            Event::Finished { reason, usage } => {
                self.body["usage"] = usage.map_or(Value::Null, usage_json);
                let cut = match reason {
                    FinishReason::Stop => None,
                    FinishReason::Length => Some("max_output_tokens"),
                    FinishReason::Refusal => Some("content_filter"),
                };
                let status = if cut.is_some() {
                    "incomplete"
                } else {
                    "completed"
                };
                if let Some(cut) = cut {
                    self.body["incomplete_details"] = json!({ "reason": cut });
                }
                self.close(status, &mut events);
                self.finish(status, &mut events);
            }
        }
        self.number(events)
    }

    pub fn fail(&mut self, error: &ApiError) -> Vec<Value> {
        let mut events = Vec::new();
        self.body["error"] = error.failure();
        self.close("incomplete", &mut events);
        self.finish("failed", &mut events);
        self.number(events)
    }

    fn number(&mut self, mut events: Vec<Value>) -> Vec<Value> {
        for event in &mut events {
            event["sequence_number"] = self.sequence.into();
            self.sequence += 1;
        }
        events
    }

    fn finish(&mut self, status: &str, events: &mut Vec<Value>) {
        self.body["status"] = status.into();
        self.body["output"] = self.output.clone().into();
        events.push(json!({ "type": format!("response.{status}"), "response": self.body }));
    }

    /// Add text to the open item, opening one first if its kind differs.
    fn write(&mut self, kind: Kind, delta: &str, events: &mut Vec<Value>) {
        if self.open.as_ref().is_some_and(|open| open.kind != kind) {
            self.close("completed", events);
        }
        let index = self.output.len();
        let open = self.open.get_or_insert_with(|| {
            let open = OpenItem {
                kind,
                id: new_id(match kind {
                    Kind::Message => "msg",
                    Kind::Reasoning => "rs",
                }),
                text: String::new(),
            };
            events.push(json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": open.item("in_progress", Vec::new()),
            }));
            events.push(open.event("part.added", index, "part", open.part()));
            open
        });
        open.text.push_str(delta);
        events.push(open.event("text.delta", index, "delta", delta.into()));
    }

    fn close(&mut self, status: &str, events: &mut Vec<Value>) {
        if let Some(open) = self.open.take() {
            let item = open.item(status, vec![open.part()]);
            self.end(&open, item, events);
        }
    }

    /// End the open reasoning with its signed form. Hidden thinking has no text,
    /// so it gets an item of its own.
    fn seal(&mut self, thought: &Thought, events: &mut Vec<Value>) {
        let content = reasoning::seal(thought);
        if let Some(open) = self.open.take_if(|open| open.kind == Kind::Reasoning) {
            let mut item = open.item("completed", vec![open.part()]);
            item["encrypted_content"] = content.into();
            return self.end(&open, item, events);
        }
        self.close("completed", events);
        let mut item = json!({ "id": new_id("rs"), "type": "reasoning", "summary": [] });
        events.push(json!({
            "type": "response.output_item.added",
            "output_index": self.output.len(),
            "item": item,
        }));
        item["encrypted_content"] = content.into();
        self.add(item, events);
    }

    fn end(&mut self, open: &OpenItem, item: Value, events: &mut Vec<Value>) {
        let index = self.output.len();
        events.push(open.event("text.done", index, "text", open.text.as_str().into()));
        events.push(open.event("part.done", index, "part", open.part()));
        self.add(item, events);
    }

    fn call(&mut self, call: &ToolCall, events: &mut Vec<Value>) {
        let index = self.output.len();
        let id = new_id("fc");
        let item = |status: &str, arguments: &str| {
            json!({
                "id": id,
                "type": "function_call",
                "status": status,
                "call_id": call.id,
                "name": call.name,
                "arguments": arguments,
            })
        };
        events.push(json!({
            "type": "response.output_item.added",
            "output_index": index,
            "item": item("in_progress", ""),
        }));
        events.push(json!({
            "type": "response.function_call_arguments.delta",
            "item_id": id,
            "output_index": index,
            "delta": call.arguments,
        }));
        events.push(json!({
            "type": "response.function_call_arguments.done",
            "item_id": id,
            "output_index": index,
            "name": call.name,
            "arguments": call.arguments,
        }));
        self.add(item("completed", &call.arguments), events);
    }

    fn add(&mut self, item: Value, events: &mut Vec<Value>) {
        events.push(json!({
            "type": "response.output_item.done",
            "output_index": self.output.len(),
            "item": item,
        }));
        self.output.push(item);
    }
}

impl OpenItem {
    fn item(&self, status: &str, parts: Vec<Value>) -> Value {
        match self.kind {
            Kind::Message => json!({
                "id": self.id,
                "type": "message",
                "status": status,
                "role": "assistant",
                "content": parts,
            }),
            Kind::Reasoning => json!({ "id": self.id, "type": "reasoning", "summary": parts }),
        }
    }

    fn part(&self) -> Value {
        match self.kind {
            Kind::Message => {
                json!({ "type": "output_text", "text": self.text, "annotations": [], "logprobs": [] })
            }
            Kind::Reasoning => json!({ "type": "summary_text", "text": self.text }),
        }
    }

    /// An event about this item's only part. `step` is `part.*` or `text.*`.
    fn event(&self, step: &str, output_index: usize, field: &str, value: Value) -> Value {
        let (prefix, index) = match self.kind {
            Kind::Message if step.starts_with("part") => ("content_", "content_index"),
            Kind::Message => ("output_", "content_index"),
            Kind::Reasoning => ("reasoning_summary_", "summary_index"),
        };
        let mut event = json!({
            "type": format!("response.{prefix}{step}"),
            "item_id": self.id,
            "output_index": output_index,
        });
        event[index] = 0.into();
        event[field] = value;
        if prefix == "output_" {
            event["logprobs"] = json!([]);
        }
        event
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn usage_json(usage: Usage) -> Value {
    json!({
        "input_tokens": usage.input_tokens,
        "input_tokens_details": { "cached_tokens": usage.cached_tokens },
        "output_tokens": usage.output_tokens,
        "output_tokens_details": { "reasoning_tokens": 0 },
        "total_tokens": usage.input_tokens + usage.output_tokens,
    })
}

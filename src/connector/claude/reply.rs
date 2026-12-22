//! Reads the model's stream: text and thinking as they come, calls at the end.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::inventory::PREFIX;
use super::THOUGHT_FORMAT;
use crate::domain::{Event, FinishReason, Thought, ThoughtBody, Tool, ToolCall, Usage};

enum Block {
    Thinking {
        text: String,
        signature: String,
    },
    Call {
        id: String,
        name: String,
        arguments: String,
    },
}

pub struct Reply {
    offered: Vec<String>,
    blocks: BTreeMap<u64, Block>,
    calls: Vec<ToolCall>,
    stop_reason: Option<String>,
    /// Whether anything reached the caller.
    started: bool,
}

impl Reply {
    pub fn new(tools: &[Tool]) -> Self {
        Self {
            offered: tools.iter().map(|tool| tool.name.clone()).collect(),
            blocks: BTreeMap::new(),
            calls: Vec::new(),
            stop_reason: None,
            started: false,
        }
    }

    pub fn absorb(&mut self, event: &Value) -> Option<Event> {
        let index = event["index"].as_u64().unwrap_or(0);
        let out = match event["type"].as_str()? {
            "message_delta" => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(reason.to_owned());
                }
                None
            }
            "content_block_start" => self.open(index, &event["content_block"]),
            "content_block_delta" => self.extend(index, &event["delta"]),
            "content_block_stop" => self.close(index),
            _ => None,
        };
        self.started |= out.is_some();
        out
    }

    pub fn offers_tools(&self) -> bool {
        !self.offered.is_empty()
    }

    pub fn called(&self) -> bool {
        self.stop_reason.as_deref() == Some("tool_use")
    }

    /// The last event, or `None` if the model said nothing.
    pub fn finish(&mut self, usage: Option<Usage>) -> Option<Event> {
        let reason = match self.stop_reason.as_deref() {
            _ if !self.calls.is_empty() => {
                return Some(Event::ToolCalls {
                    calls: std::mem::take(&mut self.calls),
                    usage,
                })
            }
            Some("max_tokens" | "model_context_window_exceeded") => FinishReason::Length,
            Some("refusal") => FinishReason::Refusal,
            _ if !self.started => return None,
            _ => FinishReason::Stop,
        };
        Some(Event::Finished { reason, usage })
    }

    fn open(&mut self, index: u64, block: &Value) -> Option<Event> {
        let field = |key: &str| block[key].as_str().unwrap_or_default().to_owned();
        let opened = match block["type"].as_str()? {
            "thinking" => Block::Thinking {
                text: String::new(),
                signature: String::new(),
            },
            "redacted_thinking" => {
                return Some(thought(ThoughtBody::Encrypted(field("data"))));
            }
            "tool_use" => Block::Call {
                id: field("id"),
                name: field("name"),
                arguments: String::new(),
            },
            _ => return None,
        };
        self.blocks.insert(index, opened);
        None
    }

    fn extend(&mut self, index: u64, delta: &Value) -> Option<Event> {
        let field = |key: &str| delta[key].as_str().unwrap_or_default();
        match (delta["type"].as_str()?, self.blocks.get_mut(&index)) {
            ("text_delta", _) => some_text(field("text")).map(Event::Text),
            ("thinking_delta", Some(Block::Thinking { text, .. })) => {
                text.push_str(field("thinking"));
                some_text(field("thinking")).map(Event::Reasoning)
            }
            ("signature_delta", Some(Block::Thinking { signature, .. })) => {
                signature.push_str(field("signature"));
                None
            }
            ("input_json_delta", Some(Block::Call { arguments, .. })) => {
                arguments.push_str(field("partial_json"));
                None
            }
            _ => None,
        }
    }

    fn close(&mut self, index: u64) -> Option<Event> {
        match self.blocks.remove(&index)? {
            Block::Thinking { signature, .. } if signature.is_empty() => None,
            Block::Thinking { text, signature } => {
                Some(thought(ThoughtBody::Signed { text, signature }))
            }
            Block::Call {
                id,
                name,
                arguments,
            } => {
                let name = self.original_name(&name);
                let arguments = if arguments.trim().is_empty() {
                    json!({}).to_string()
                } else {
                    arguments
                };
                self.calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                });
                None
            }
        }
    }

    /// The CLI may add helpers of its own. Those get a name that no function
    /// has, so that the caller answers "not found" and the model moves on.
    fn original_name(&self, name: &str) -> String {
        let bare = name.strip_prefix(PREFIX).unwrap_or(name);
        if name.starts_with(PREFIX) && self.offered.iter().any(|offered| offered == bare) {
            bare.to_owned()
        } else {
            let short: String = bare.chars().take(36).collect();
            format!("{short}_not_offered")
        }
    }
}

fn thought(body: ThoughtBody) -> Event {
    Event::Thought(Thought {
        format: THOUGHT_FORMAT.into(),
        body,
    })
}

fn some_text(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

//! Reads the model's stream: text and thinking as they come, calls at the end.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{json, Value};

use super::inventory::PREFIX;
use super::THOUGHT_FORMAT;
use crate::connector::mcp::Functions;
use crate::domain::{Event, FinishReason, RelayError, Thought, ThoughtBody, ToolCall, Usage};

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
    functions: Arc<Functions>,
    blocks: BTreeMap<u64, Block>,
    calls: Vec<ToolCall>,
    stop_reason: Option<String>,
    /// What this answer has used so far.
    usage: Value,
    /// Whether anything reached the caller.
    started: bool,
    /// Whether any of that was text.
    spoke: bool,
}

impl Reply {
    pub fn new(functions: Arc<Functions>) -> Self {
        Self {
            functions,
            blocks: BTreeMap::new(),
            calls: Vec::new(),
            stop_reason: None,
            usage: Value::Null,
            started: false,
            spoke: false,
        }
    }

    pub fn absorb(&mut self, event: &Value) -> Option<Event> {
        let index = event["index"].as_u64().unwrap_or(0);
        let out = match event["type"].as_str()? {
            "message_delta" => self.stop(event),
            "content_block_start" => self.open(index, &event["content_block"]),
            "content_block_delta" => self.extend(index, &event["delta"]),
            "content_block_stop" => self.close(index),
            _ => None,
        };
        self.started |= out.is_some();
        self.spoke |= matches!(out, Some(Event::Text(_)));
        out
    }

    pub fn offers_tools(&self) -> bool {
        !self.functions.is_empty()
    }

    pub fn called(&self) -> bool {
        self.stop_reason.as_deref() == Some("tool_use")
    }

    /// The last event, or `None` if the model said nothing.
    pub fn finish(&mut self, usage: Option<Usage>) -> Option<Event> {
        if !self.calls.is_empty() {
            let calls = std::mem::take(&mut self.calls);
            return Some(Event::ToolCalls { calls, usage });
        }
        let reason = FinishReason::Stop;
        self.started.then_some(Event::Finished { reason, usage })
    }

    /// The CLI asks again by itself when an answer breaks off, so what is left
    /// of the last attempt must go. Fails if the caller already has its text,
    /// which the new attempt would repeat.
    pub fn restart(&mut self, message: &Value) -> Result<(), RelayError> {
        if self.spoke {
            return Err(RelayError::Agent("Claude's answer broke off".into()));
        }
        self.blocks.clear();
        self.calls.clear();
        self.stop_reason = None;
        self.usage = message["usage"].clone();
        Ok(())
    }

    /// An answer that is too long or refused ends here, without its calls. The
    /// CLI would ask again, use up more of the plan, and then report an error.
    fn stop(&mut self, event: &Value) -> Option<Event> {
        let reason = event["delta"]["stop_reason"].as_str()?;
        self.stop_reason = Some(reason.to_owned());
        let reason = match reason {
            "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
            "refusal" => FinishReason::Refusal,
            _ => return None,
        };
        if let Some(output) = event["usage"].get("output_tokens") {
            self.usage["output_tokens"] = output.clone();
        }
        Some(Event::Finished {
            reason,
            usage: usage(&self.usage),
        })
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
        let alias = name.strip_prefix(PREFIX);
        if let Some(original) = alias.and_then(|alias| self.functions.original_name(alias)) {
            return original.to_owned();
        }
        let bare = alias.unwrap_or(name);
        let short: String = bare.chars().take(36).collect();
        format!("{short}_not_offered")
    }
}

pub fn usage(usage: &Value) -> Option<Usage> {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cached = count("cache_read_input_tokens");
    usage.is_object().then(|| Usage {
        input_tokens: count("input_tokens") + count("cache_creation_input_tokens") + cached,
        output_tokens: count("output_tokens"),
        cached_tokens: cached,
    })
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

use std::collections::HashMap;

use async_trait::async_trait;

use crate::domain::{Event, Model, Prompt, RelayError};

/// Results of tool calls, keyed by call id.
pub type ToolResults = HashMap<String, String>;

/// Something that can answer prompts.
#[async_trait]
pub trait Agent: Send + Sync {
    async fn start(&self, prompt: Prompt) -> Result<Box<dyn Turn>, RelayError>;
    async fn models(&self) -> Result<Vec<Model>, RelayError>;
}

/// One answer in progress. Dropping it cancels the work behind it.
#[async_trait]
pub trait Turn: Send {
    /// Wait for the next event. Nothing follows `Event::Finished`, and
    /// `Event::ToolCalls` must be followed by `submit`.
    async fn next(&mut self) -> Result<Event, RelayError>;

    /// Give the results of the calls last reported.
    fn submit(&mut self, results: ToolResults);
}

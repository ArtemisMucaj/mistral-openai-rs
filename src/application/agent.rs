use std::collections::HashMap;

use async_trait::async_trait;

use crate::domain::{Conversation, Event, Model, RelayError};

/// Results of tool calls, keyed by call id.
pub type ToolResults = HashMap<String, String>;

/// Something that can answer conversations.
#[async_trait]
pub trait Agent: Send + Sync {
    /// Answer the last message of a conversation.
    async fn start(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError>;
    async fn models(&self) -> Result<Vec<Model>, RelayError>;
    /// Whether this agent answers for a model, judging by its name alone.
    fn serves(&self, model: &str) -> bool;
}

/// One answer in progress. Dropping it cancels the work behind it.
#[async_trait]
pub trait Turn: Send {
    /// Wait for the next event. Nothing follows `Event::Finished`. After
    /// `Event::ToolCalls`, a turn that awaits results needs `submit`, and any
    /// other is over.
    async fn next(&mut self) -> Result<Event, RelayError>;

    /// Whether the turn is paused until it gets the results of its calls. If
    /// not, a new turn goes on from the history.
    fn awaits_results(&self) -> bool {
        false
    }

    /// Whether a paused turn can still go on.
    fn is_alive(&self) -> bool {
        true
    }

    /// Give a paused turn the results of the calls last reported.
    fn submit(&mut self, _results: ToolResults) {}
}

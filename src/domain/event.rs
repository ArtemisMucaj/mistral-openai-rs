use super::{Thought, ToolCall};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    Refusal,
}

/// What a turn produces, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Text(String),
    Reasoning(String),
    /// The reasoning just streamed, in the form to send back later.
    Thought(Thought),
    ToolCalls {
        calls: Vec<ToolCall>,
        /// Known when the turn ended here.
        usage: Option<Usage>,
        /// Whether the turn waits for the results of every call. If not, it is
        /// over, and a new one goes on from the history.
        paused: bool,
    },
    Finished {
        reason: FinishReason,
        usage: Option<Usage>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    /// Who makes the model.
    pub owner: &'static str,
}

//! Value types shared by every layer. No I/O, no async.

mod conversation;
mod error;
mod event;

pub use conversation::{
    AnswerFormat, Conversation, Image, Message, Role, Thought, ThoughtBody, Tool, ToolCall,
    ToolChoice,
};
pub use error::RelayError;
pub use event::{Event, FinishReason, Model, Usage};

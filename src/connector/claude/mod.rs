//! Runs the official `claude` CLI as a bare model: one process per turn, with
//! its own tools and settings off. The CLI signs its own requests.

mod agent;
mod frames;
pub mod inventory;
mod login;
mod process;
mod reply;
mod turn;

/// Marks the thinking that these models signed. OpenRouter coined the name.
const THOUGHT_FORMAT: &str = "anthropic-claude-v1";

pub use agent::{ClaudeAgent, Settings};
pub use login::login;

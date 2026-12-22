//! Runs the official `claude` CLI as a bare model: one process per turn, with
//! its own tools and settings off. The CLI signs its own requests.

mod agent;
mod frames;
pub mod inventory;
mod process;
mod reply;
mod turn;

pub use agent::{ClaudeAgent, Settings};

//! Drives a coding agent over the Agent Client Protocol (JSON-RPC on stdio).

mod agent;
mod login;
mod options;
mod profile;
mod rpc;
mod toolbox;
mod transcript;
mod turn;

pub use agent::{AcpAgent, Launcher, ProcessLauncher, Streams};
pub use login::login;
pub use profile::Profile;

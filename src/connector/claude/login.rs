use std::process::Command;

use crate::connector::command::sign_in;
use crate::domain::RelayError;

/// Sign in to a Claude plan, for this server and the user's own CLI alike.
pub fn login(command: &str) -> Result<(), RelayError> {
    sign_in(
        Command::new(command)
            .args(["auth", "login", "--claudeai"])
            .env_remove("ANTHROPIC_API_KEY"),
    )
}

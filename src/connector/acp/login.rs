use std::process::Command;

use super::Profile;
use crate::connector::command::{sign_in, unwritable};
use crate::domain::RelayError;

/// Sign in to a Mistral account, kept in the profile's home.
pub fn login(command: &str, profile: &Profile) -> Result<(), RelayError> {
    profile.install().map_err(unwritable)?;
    sign_in(
        Command::new(command)
            .arg("--setup")
            .env("VIBE_HOME", &profile.home)
            .env_remove("MISTRAL_API_KEY"),
    )
}

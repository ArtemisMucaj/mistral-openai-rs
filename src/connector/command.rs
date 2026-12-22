//! Starts the agents' programs, and their sign-in.

use std::io;

use tokio::process::Command;

use crate::domain::RelayError;

/// Locale, certificates and proxies. API keys are left out on purpose, so that
/// agents use the account the user signed in with.
const INHERITED_VARIABLES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

/// A command that sees only the variables above and those in `extra`. Its
/// process is killed when dropped.
pub fn isolated(program: &str, extra: &[&str]) -> Command {
    let variables = INHERITED_VARIABLES
        .iter()
        .chain(extra)
        .filter_map(|name| Some((name, std::env::var_os(name)?)));
    let mut command = Command::new(program);
    command.env_clear().envs(variables).kill_on_drop(true);
    command
}

/// Run a program's own sign-in on this terminal. It keeps the environment,
/// which it may need to open a browser, but not this server's key.
pub fn sign_in(command: &mut std::process::Command) -> Result<(), RelayError> {
    let status = command
        .env_remove("API_KEY")
        .status()
        .map_err(|error| unavailable(&command.get_program().to_string_lossy(), &error))?;
    if !status.success() {
        return Err(RelayError::Agent("sign-in did not finish".into()));
    }
    Ok(())
}

/// For the files an agent needs, which are written before it starts.
pub fn unwritable(error: io::Error) -> RelayError {
    RelayError::Agent(format!("could not write the agent's files: {error}"))
}

pub fn unavailable(program: &str, error: &io::Error) -> RelayError {
    RelayError::AgentUnavailable {
        command: program.to_owned(),
        reason: error.to_string(),
    }
}

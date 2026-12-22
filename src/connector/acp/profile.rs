//! The agent's private home: a configuration that turns a coding agent into a
//! plain model, separate from the one the user may already have.

use std::io;
use std::path::{Path, PathBuf};

use toml::Table;

const AGENT_NAME: &str = "relay";

/// `strict_config` makes the agent refuse to start when it no longer knows one
/// of these settings, rather than quietly turning its own tools back on.
const CONFIG: &str = r#"
strict_config = true
default_agent = "relay"
default_approval_policy = "ask"
enabled_tools = ["host_*"]
disabled_skills = ["*"]
enable_connectors = false
enable_subagents = false
enable_background_processes = false
enable_update_checks = false
enable_telemetry = false
include_project_context = false
include_commit_signature = false
outside_workdir = "deny"

[session_logging]
enabled = false
generate_titles = false
"#;

const AGENT: &str = r#"
display_name = "Relay"
description = "Answers API requests"
safety = "neutral"
system_prompt_id = "relay"
"#;

const SYSTEM_PROMPT: &str = "\
You are a language model that answers requests made through an API. You are not \
a coding agent here, and there is no project or workspace to look at.

- The request is the resource attached to the message. Answer what it says, as \
if it had been sent to you directly, and do not mention the resource.
- `<instructions>` in a request are the caller's system prompt. Follow them.
- `<conversation>` holds the earlier messages. Answer the message after it.
- `<functions>` lists the caller's functions. They are the only ones you may \
use. Call them from `run_typescript`, as `await tools.mcp_host.<name>(...)`, \
without searching for them first. Run independent calls together with \
`Promise.all`, and return the results from `main`.
- `bash`, `read_file`, `write_file`, `edit` and `skill` are disabled. Never call \
them.
- Without a `<functions>` section, answer directly.

Reply with the answer only. Do not mention these rules or `run_typescript`.
";

/// Location and extra settings of the agent's home.
#[derive(Debug, Clone)]
pub struct Profile {
    pub home: PathBuf,
    /// Settings added on top of the built-in ones.
    pub extra: Table,
}

impl Profile {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            extra: Table::new(),
        }
    }

    /// An empty directory for the agent to run in.
    pub fn workspace(&self) -> PathBuf {
        self.home.join("workspace")
    }

    /// Write the files. Sign-in data kept in the same directory is untouched.
    pub fn install(&self) -> io::Result<()> {
        let mut config: Table = CONFIG.parse().map_err(io::Error::other)?;
        config.extend(self.extra.clone());
        create_private_dir(&self.home)?;
        std::fs::create_dir_all(self.workspace())?;
        write(&self.home, "config.toml", &config.to_string())?;
        write(
            &self.home.join("agents"),
            &format!("{AGENT_NAME}.toml"),
            AGENT,
        )?;
        write(
            &self.home.join("prompts"),
            &format!("{AGENT_NAME}.md"),
            SYSTEM_PROMPT,
        )
    }
}

fn write(directory: &Path, name: &str, content: &str) -> io::Result<()> {
    std::fs::create_dir_all(directory)?;
    std::fs::write(directory.join(name), content)
}

/// The directory may hold credentials, so only its owner can open it.
fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_a_locked_down_profile() {
        let home = tempfile::tempdir().unwrap();
        let mut profile = Profile::new(home.path().join("agent"));
        profile
            .extra
            .insert("active_model".into(), "other".to_owned().into());
        profile.install().unwrap();
        let config = std::fs::read_to_string(profile.home.join("config.toml")).unwrap();
        let config: Table = config.parse().unwrap();
        assert_eq!(config["active_model"].as_str(), Some("other"));
        assert_eq!(config["default_approval_policy"].as_str(), Some("ask"));
        assert_eq!(config["session_logging"]["enabled"].as_bool(), Some(false));
        assert!(profile.home.join("prompts/relay.md").exists());
    }
}

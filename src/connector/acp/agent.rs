use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::options;
use super::profile::Profile;
use super::rpc::Connection;
use super::toolbox::{Toolbox, ToolboxServer, SERVER_NAME};
use super::transcript;
use super::turn::AcpTurn;
use crate::application::{Agent, Turn};
use crate::domain::{Conversation, Model, RelayError};

const PROTOCOL_VERSION: u64 = 1;
/// The agent release the profile was checked against.
const TESTED_VERSION: &str = "3.2";
/// Variables the agent needs: locale, certificates, proxies, and the desktop
/// session bus for the system keyring. API keys are left out on purpose, so
/// the agent uses the account the user signed in with.
const INHERITED_VARIABLES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// The two ends of a running agent.
pub struct Streams {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// Killed when the streams' owner is dropped.
    pub process: Option<Child>,
}

/// Starts an agent. Tests replace the process with an in-memory one.
pub trait Launcher: Send + Sync {
    fn launch(&self) -> Result<Streams, RelayError>;
    /// Absolute directory the agent's sessions run in.
    fn workspace(&self) -> String;
}

pub struct ProcessLauncher {
    pub command: String,
    pub profile: Profile,
}

impl Launcher for ProcessLauncher {
    fn launch(&self) -> Result<Streams, RelayError> {
        let failed = |error: std::io::Error| RelayError::AgentUnavailable {
            command: self.command.clone(),
            reason: error.to_string(),
        };
        self.profile.install().map_err(failed)?;
        let variables = INHERITED_VARIABLES
            .iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)));
        let mut process = Command::new(&self.command)
            .env_clear()
            .envs(variables)
            .env("VIBE_HOME", &self.profile.home)
            .current_dir(self.profile.workspace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        match (process.stdout.take(), process.stdin.take()) {
            (Some(stdout), Some(stdin)) => Ok(Streams {
                reader: Box::new(stdout),
                writer: Box::new(stdin),
                process: Some(process),
            }),
            _ => Err(failed(std::io::Error::other("its pipes are missing"))),
        }
    }

    fn workspace(&self) -> String {
        self.profile.workspace().to_string_lossy().into_owned()
    }
}

struct Running {
    connection: Arc<Connection>,
    tools: Arc<ToolboxServer>,
    /// Held so that the process ends with this value.
    process: Option<Child>,
}

/// One agent process, shared by every turn and started again if it dies.
pub struct AcpAgent {
    launcher: Box<dyn Launcher>,
    running: Mutex<Option<Running>>,
}

impl AcpAgent {
    pub fn new(launcher: impl Launcher + 'static) -> Self {
        Self {
            launcher: Box::new(launcher),
            running: Mutex::new(None),
        }
    }

    async fn connect(&self) -> Result<(Arc<Connection>, Arc<ToolboxServer>), RelayError> {
        let mut running = self.running.lock().await;
        if let Some(current) = running.as_ref().filter(|r| !r.connection.is_closed()) {
            return Ok((Arc::clone(&current.connection), Arc::clone(&current.tools)));
        }
        if let Some(mut ended) = running.take().and_then(|r| r.process) {
            tracing::warn!(status = ?ended.try_wait(), "the agent ended; starting it again");
        }
        let streams = self.launcher.launch()?;
        let connection = Arc::new(Connection::new(streams.reader, streams.writer));
        let greeting = connection
            .call(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "clientCapabilities": {},
                    "clientInfo": {
                        "name": env!("CARGO_PKG_NAME"),
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
            )
            .await?;
        check_version(&greeting);
        let tools = Arc::new(ToolboxServer::start().await?);
        *running = Some(Running {
            connection: Arc::clone(&connection),
            tools: Arc::clone(&tools),
            process: streams.process,
        });
        Ok((connection, tools))
    }

    fn session_params(&self, servers: Value) -> Value {
        json!({ "cwd": self.launcher.workspace(), "mcpServers": servers })
    }
}

#[async_trait]
impl Agent for AcpAgent {
    async fn start(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
        let prompt = transcript::render(conversation)?;
        let (connection, tools) = self.connect().await?;
        let toolbox = Arc::new(Toolbox::new(prompt.tools));
        let access = (!toolbox.is_empty()).then(|| tools.open(Arc::clone(&toolbox)));
        let servers = match &access {
            Some(access) => {
                json!([{ "type": "http", "name": SERVER_NAME, "url": access.url, "headers": [] }])
            }
            None => json!([]),
        };
        let session = connection
            .open_session(self.session_params(servers))
            .await?;
        let session_id = session_id(&session)?;
        let text = if toolbox.is_empty() {
            prompt.text
        } else {
            format!("{}\n\n{}", toolbox.describe(), prompt.text)
        };
        // From here on, dropping the turn closes the session.
        let turn = AcpTurn::new(Arc::clone(&connection), session_id.clone(), toolbox, access);

        configure(
            &connection,
            &session_id,
            session,
            conversation.model.as_deref(),
            conversation.effort.as_deref(),
        )
        .await?;

        let mut content = vec![json!({ "type": "text", "text": text })];
        content.extend(prompt.images.into_iter().map(
            |image| json!({ "type": "image", "mimeType": image.mime_type, "data": image.data }),
        ));
        connection.prompt(
            &session_id,
            json!({ "sessionId": session_id, "prompt": content }),
        )?;
        Ok(Box::new(turn))
    }

    async fn models(&self) -> Result<Vec<Model>, RelayError> {
        let (connection, _) = self.connect().await?;
        let session = connection
            .open_session(self.session_params(json!([])))
            .await?;
        connection.abandon(&session_id(&session)?);
        Ok(options::values(&session, "model")
            .into_iter()
            .map(|id| Model {
                id: id.to_owned(),
                owner: "mistralai",
            })
            .collect())
    }

    /// Only the agent itself knows its models, and it refuses unknown ones.
    fn serves(&self, _model: &str) -> bool {
        true
    }
}

/// Apply the model first: the thinking levels on offer depend on it.
async fn configure(
    connection: &Connection,
    session_id: &str,
    mut session: Value,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), RelayError> {
    if let Some(model) = model {
        let params = json!({ "sessionId": session_id, "configId": "model", "value": model });
        session = connection
            .call("session/set_config_option", params)
            .await
            .map_err(|error| match error {
                RelayError::InvalidRequest(message) => RelayError::UnknownModel(message),
                other => other,
            })?;
    }
    let Some(effort) = effort else {
        return Ok(());
    };
    let offered = options::values(&session, "thinking");
    let Some(level) = options::thinking_level(effort, &offered) else {
        tracing::debug!(effort, "the model has no matching thinking level");
        return Ok(());
    };
    let params = json!({ "sessionId": session_id, "configId": "thinking", "value": level });
    connection.call("session/set_config_option", params).await?;
    Ok(())
}

fn session_id(session: &Value) -> Result<String, RelayError> {
    session["sessionId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| RelayError::Agent("the agent sent no session id".into()))
}

fn check_version(greeting: &Value) {
    let version = greeting["agentInfo"]["version"]
        .as_str()
        .unwrap_or("unknown");
    if !version.starts_with(&format!("{TESTED_VERSION}.")) {
        tracing::warn!(
            version,
            tested = TESTED_VERSION,
            "untested agent version: check that tools still work"
        );
    }
}

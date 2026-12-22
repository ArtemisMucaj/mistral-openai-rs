use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use mistral_openai_rs::application::{Agent, Agents, Relay};
use mistral_openai_rs::connector::acp::{AcpAgent, ProcessLauncher, Profile};
use mistral_openai_rs::connector::claude::{inventory, ClaudeAgent, Settings};
use mistral_openai_rs::connector::http;
use mistral_openai_rs::domain::RelayError;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

const EXPIRY_CHECK: Duration = Duration::from_secs(30);

/// Serve the OpenAI API, answered by Mistral Vibe and Claude Code.
#[derive(Parser)]
#[command(version)]
struct Options {
    #[command(subcommand)]
    action: Option<Action>,

    /// Port to listen on
    #[arg(long, default_value_t = 8787)]
    port: u16,

    /// Address to listen on. Any but a loopback one needs an API key
    #[arg(long, default_value_t = IpAddr::from(Ipv4Addr::LOCALHOST))]
    listen: IpAddr,

    /// Key that clients must send. Without one, only localhost is answered
    #[arg(long, env = "API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    /// Seconds to wait for the results of tool calls
    #[arg(long, default_value_t = 1800)]
    tool_timeout: u64,

    /// Command that starts the Vibe agent
    #[arg(long, global = true, default_value = "vibe-acp")]
    agent: String,

    /// Also offer Claude models, through the `claude` command or another one
    #[arg(long, global = true, value_name = "COMMAND", num_args = 0..=1, require_equals = true, default_missing_value = "claude")]
    claude: Option<String>,

    /// Where to keep the agents' settings, and Vibe's sign-in
    #[arg(long, global = true)]
    home: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Action {
    /// Sign in to one of the agents
    Login {
        #[arg(value_enum, default_value_t = Account::Vibe)]
        account: Account,
    },
    /// List functions to the claude CLI, which starts this by itself
    #[command(hide = true)]
    ListTools { file: PathBuf },
}

/// Each agent has a sign-in of its own.
#[derive(Clone, Copy, ValueEnum)]
enum Account {
    /// Mistral account, kept apart from your normal Vibe setup
    Vibe,
    /// Claude plan, shared with your normal Claude Code
    Claude,
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let options = Options::parse();
    let home = match options.home {
        // The agent runs in another directory, so the path must be absolute.
        Some(home) => std::path::absolute(home)?,
        None => dirs::data_dir()
            .context("no data directory: pass --home")?
            .join(env!("CARGO_PKG_NAME")),
    };
    if let Some(Action::ListTools { file }) = &options.action {
        let tools = serde_json::from_slice(&std::fs::read(file)?)?;
        inventory::serve(&tools, std::io::stdin().lock(), std::io::stdout())?;
        return Ok(());
    }
    let claude_home = home.join("claude");
    let profile = Profile::new(home);
    match options.action {
        Some(Action::Login { account }) => match account {
            Account::Vibe => login_to_vibe(&options.agent, &profile),
            Account::Claude => login_to_claude(options.claude.as_deref().unwrap_or("claude")),
        },
        _ => {
            let api_key = options.api_key.filter(|key| !key.is_empty());
            if api_key.is_none() && !options.listen.is_loopback() {
                bail!("listening on {} needs an API key", options.listen);
            }
            let timeout = Duration::from_secs(options.tool_timeout);
            let vibe = AcpAgent::new(ProcessLauncher {
                command: options.agent,
                profile,
            });
            // Vibe comes last: it takes any model name, or none.
            let mut agents: Vec<Box<dyn Agent>> = vec![Box::new(vibe)];
            if let Some(command) = options.claude {
                let settings = Settings {
                    command,
                    home: claude_home,
                    inventory: std::env::current_exe()?,
                };
                agents.insert(0, Box::new(ClaudeAgent::new(settings)));
            }
            let relay = Relay::new(Arc::new(Agents::new(agents)), timeout);
            let address = SocketAddr::new(options.listen, options.port);
            serve(address, api_key, Arc::new(relay)).await
        }
    }
}

fn login_to_vibe(command: &str, profile: &Profile) -> Result<()> {
    profile.install()?;
    let mut setup = Command::new(command);
    setup
        .arg("--setup")
        .env("VIBE_HOME", &profile.home)
        .env_remove("MISTRAL_API_KEY");
    sign_in(setup)
}

fn login_to_claude(command: &str) -> Result<()> {
    let mut login = Command::new(command);
    login
        .args(["auth", "login", "--claudeai"])
        .env_remove("ANTHROPIC_API_KEY");
    sign_in(login)
}

fn sign_in(mut command: Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command
        .env_remove("API_KEY")
        .status()
        .with_context(|| format!("could not start `{name}`: is it installed?"))?;
    if !status.success() {
        bail!("sign-in did not finish");
    }
    Ok(())
}

async fn serve(address: SocketAddr, api_key: Option<String>, relay: Arc<Relay>) -> Result<()> {
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("could not listen on {address}"))?;

    // Fails early when the agent is missing.
    match relay.models().await {
        Ok(models) => {
            let names: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
            tracing::info!(models = names.join(", "), "agent ready");
        }
        // Requests get the same message until someone signs in.
        Err(error @ RelayError::SignedOut(_)) => tracing::warn!("{error}"),
        Err(error) => return Err(error.into()),
    }
    tracing::info!("listening on http://{}/v1", listener.local_addr()?);

    let expiry = Arc::clone(&relay);
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(EXPIRY_CHECK);
        loop {
            ticks.tick().await;
            expiry.expire();
        }
    });

    // Ends open streams too, instead of waiting for them.
    tokio::select! {
        served = axum::serve(listener, http::router(relay, api_key)) => served?,
        stopped = stop_requested() => stopped?,
    }
    Ok(())
}

/// Ctrl-C, or the signal that service managers and containers send.
#[cfg(unix)]
async fn stop_requested() -> std::io::Result<()> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        stopped = tokio::signal::ctrl_c() => stopped,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn stop_requested() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

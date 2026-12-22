use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use mistral_openai_rs::application::Relay;
use mistral_openai_rs::connector::acp::{AcpAgent, ProcessLauncher, Profile};
use mistral_openai_rs::connector::http;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

const EXPIRY_CHECK: Duration = Duration::from_secs(30);

/// Serve the OpenAI API on localhost, answered by Mistral Vibe.
#[derive(Parser)]
#[command(version)]
struct Options {
    #[command(subcommand)]
    action: Option<Action>,

    /// Port to listen on, always on 127.0.0.1
    #[arg(long, default_value_t = 8787)]
    port: u16,

    /// Seconds to wait for the results of tool calls
    #[arg(long, default_value_t = 1800)]
    tool_timeout: u64,

    /// Command that starts the Vibe agent
    #[arg(long, global = true, default_value = "vibe-acp")]
    agent: String,

    /// Where to keep the agent's settings and sign-in
    #[arg(long, global = true)]
    home: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Action {
    /// Sign in to Mistral
    Login,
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
    let profile = Profile::new(home);
    match options.action {
        Some(Action::Login) => login(&options.agent, &profile),
        None => {
            let timeout = Duration::from_secs(options.tool_timeout);
            serve(options.port, timeout, options.agent, profile).await
        }
    }
}

fn login(command: &str, profile: &Profile) -> Result<()> {
    profile.install()?;
    let status = Command::new(command)
        .arg("--setup")
        .env("VIBE_HOME", &profile.home)
        .env_remove("MISTRAL_API_KEY")
        .status()
        .with_context(|| format!("could not start `{command}`: is Mistral Vibe installed?"))?;
    if !status.success() {
        bail!("sign-in did not finish");
    }
    Ok(())
}

async fn serve(port: u16, timeout: Duration, command: String, profile: Profile) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("could not listen on port {port}"))?;
    let agent = AcpAgent::new(ProcessLauncher { command, profile });
    let relay = Arc::new(Relay::new(Arc::new(agent), timeout));

    // Fails early when the agent is missing or nobody is signed in.
    let models = relay.models().await?;
    let names: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    tracing::info!(models = names.join(", "), "agent ready");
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
        served = axum::serve(listener, http::router(relay)) => served?,
        stopped = tokio::signal::ctrl_c() => stopped?,
    }
    Ok(())
}

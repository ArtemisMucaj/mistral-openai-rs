//! Shows the caller's functions to the agent as an MCP server on a private
//! loopback port.
//!
//! The agent asks for permission before each call, and the turn answers only
//! once the caller has produced the result. So by the time a call arrives here
//! its result is already known.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::domain::{RelayError, Tool};

/// Name of the MCP server in the agent's session.
pub const SERVER_NAME: &str = "host";
/// The agent groups the functions of an MCP server under this prefix.
pub const FUNCTION_GROUP: &str = "mcp_host";

const METHOD_NOT_FOUND: i64 = -32601;
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

struct Approved {
    alias: String,
    arguments: Value,
    result: String,
}

/// The functions of one turn. Each has an alias, because the agent calls it as
/// a TypeScript function while the caller may use names such as `get-weather`.
pub struct Toolbox {
    tools: Vec<(String, Tool)>,
    approved: Mutex<Vec<Approved>>,
}

impl Toolbox {
    pub fn new(tools: Vec<Tool>) -> Self {
        let mut taken = HashSet::new();
        let tools = tools
            .into_iter()
            .map(|tool| (unique_alias(&tool.name, &mut taken), tool))
            .collect();
        Self {
            tools,
            approved: Mutex::new(Vec::new()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// The caller's name for a function the agent calls `mcp_host.<alias>`.
    pub fn original_name(&self, agent_name: &str) -> Option<(&str, &str)> {
        let alias = agent_name.strip_prefix(FUNCTION_GROUP)?.strip_prefix('.')?;
        self.tools
            .iter()
            .find(|(candidate, _)| candidate == alias)
            .map(|(alias, tool)| (alias.as_str(), tool.name.as_str()))
    }

    /// Record the result of a call the agent is about to be allowed to make.
    pub fn approve(&self, alias: &str, arguments: Value, result: String) {
        self.lock().push(Approved {
            alias: alias.to_owned(),
            arguments,
            result,
        });
    }

    /// Describe the functions, which spares the model a search for them.
    pub fn describe(&self) -> String {
        let mut text = String::from("<functions>\n");
        for (alias, tool) in &self.tools {
            // Writing to a `String` cannot fail.
            let _ = writeln!(
                text,
                "tools.{FUNCTION_GROUP}.{alias}(arguments)\n{}\nJSON Schema of arguments: {}\n",
                tool.description, tool.parameters
            );
        }
        text.push_str("</functions>");
        text
    }

    /// The agent may add defaults to the arguments, so a call that matches by
    /// name alone is accepted when none matches exactly.
    fn take_result(&self, alias: &str, arguments: &Value) -> Option<String> {
        let mut approved = self.lock();
        let index = approved
            .iter()
            .position(|entry| entry.alias == alias && &entry.arguments == arguments)
            .or_else(|| approved.iter().position(|entry| entry.alias == alias))?;
        Some(approved.remove(index).result)
    }

    fn definitions(&self) -> Value {
        self.tools
            .iter()
            .map(|(alias, tool)| {
                json!({
                    "name": alias,
                    "description": tool.description,
                    "inputSchema": tool.parameters,
                })
            })
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Approved>> {
        self.approved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn unique_alias(name: &str, taken: &mut HashSet<String>) -> String {
    let mut base: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if !base.starts_with(|c: char| c.is_ascii_alphabetic()) {
        base.insert_str(0, "f_");
    }
    let mut alias = base.clone();
    let mut suffix = 2;
    while !taken.insert(alias.clone()) {
        alias = format!("{base}_{suffix}");
        suffix += 1;
    }
    alias
}

type Shelf = Arc<Mutex<HashMap<String, Arc<Toolbox>>>>;

/// Serves every open toolbox, each at an address that cannot be guessed.
pub struct ToolboxServer {
    port: u16,
    shelf: Shelf,
    task: JoinHandle<()>,
}

impl ToolboxServer {
    pub async fn start() -> Result<Self, RelayError> {
        let failed =
            |error: std::io::Error| RelayError::Agent(format!("could not serve tools: {error}"));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let shelf = Shelf::default();
        let router = Router::new()
            .route("/{token}", post(answer))
            .with_state(Arc::clone(&shelf));
        let task = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                tracing::error!(%error, "the tool endpoint stopped");
            }
        });
        Ok(Self { port, shelf, task })
    }

    pub fn open(&self, toolbox: Arc<Toolbox>) -> Access {
        let token = uuid::Uuid::new_v4().simple().to_string();
        lock_shelf(&self.shelf).insert(token.clone(), toolbox);
        Access {
            url: format!("http://127.0.0.1:{}/{token}", self.port),
            token,
            shelf: Arc::clone(&self.shelf),
        }
    }
}

impl Drop for ToolboxServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Keeps one toolbox reachable. Dropping it closes the address.
pub struct Access {
    pub url: String,
    token: String,
    shelf: Shelf,
}

impl Drop for Access {
    fn drop(&mut self) {
        lock_shelf(&self.shelf).remove(&self.token);
    }
}

fn lock_shelf(shelf: &Shelf) -> MutexGuard<'_, HashMap<String, Arc<Toolbox>>> {
    shelf.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn answer(
    State(shelf): State<Shelf>,
    Path(token): Path<String>,
    Json(request): Json<Value>,
) -> Response {
    let Some(toolbox) = lock_shelf(&shelf).get(&token).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(id) = request.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = &request["params"];
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"]
                .as_str()
                .unwrap_or(DEFAULT_PROTOCOL_VERSION),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": toolbox.definitions() }),
        "tools/call" => {
            let alias = params["name"].as_str().unwrap_or_default();
            match toolbox.take_result(alias, &params["arguments"]) {
                Some(text) => json!({ "content": [{ "type": "text", "text": text }] }),
                None => json!({
                    "content": [{ "type": "text", "text": "this call was not approved" }],
                    "isError": true,
                }),
            }
        }
        _ => {
            let error = json!({ "code": METHOD_NOT_FOUND, "message": "method not found" });
            return Json(json!({ "jsonrpc": "2.0", "id": id, "error": error })).into_response();
        }
    };
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Tool {
        Tool {
            name: name.into(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
        }
    }

    #[test]
    fn aliases_are_identifiers_and_unique() {
        let toolbox = Toolbox::new(vec![tool("get-weather"), tool("get_weather"), tool("2nd")]);
        let aliases: Vec<_> = toolbox
            .tools
            .iter()
            .map(|(alias, _)| alias.as_str())
            .collect();
        assert_eq!(aliases, ["get_weather", "get_weather_2", "f_2nd"]);
        assert_eq!(
            toolbox.original_name("mcp_host.get_weather"),
            Some(("get_weather", "get-weather"))
        );
        assert_eq!(toolbox.original_name("bash"), None);
    }

    #[test]
    fn results_go_to_the_call_with_the_same_arguments() {
        let toolbox = Toolbox::new(vec![tool("f")]);
        toolbox.approve("f", json!({ "a": 1 }), "one".into());
        toolbox.approve("f", json!({ "a": 2 }), "two".into());
        assert_eq!(
            toolbox.take_result("f", &json!({ "a": 2 })).as_deref(),
            Some("two")
        );
        assert_eq!(
            toolbox
                .take_result("f", &json!({ "a": 1, "b": null }))
                .as_deref(),
            Some("one")
        );
        assert_eq!(toolbox.take_result("f", &json!({})), None);
    }
}

//! Shows the caller's functions to the agent as an MCP server on a private
//! loopback port.
//!
//! The agent asks for permission before each call, and the turn answers only
//! once the caller has produced the result. So by the time a call arrives here
//! its result is already known.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::connector::mcp::{self, Functions};
use crate::domain::{RelayError, Tool};

/// Name of the MCP server in the agent's session.
pub const SERVER_NAME: &str = "host";
/// The agent groups the functions of an MCP server under this prefix.
pub const FUNCTION_GROUP: &str = "mcp_host";
/// Arguments may hold whole documents.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

struct Approved {
    alias: String,
    arguments: Value,
    result: String,
}

/// The functions of one turn. The agent calls them as TypeScript functions,
/// while the caller may use names such as `get-weather`.
pub struct Toolbox {
    functions: Functions,
    approved: Mutex<Vec<Approved>>,
}

impl Toolbox {
    pub fn new(tools: Vec<Tool>) -> Self {
        Self {
            functions: Functions::new(tools, alias),
            approved: Mutex::new(Vec::new()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }

    /// The alias and the caller's name of what the agent calls
    /// `mcp_host.<alias>`.
    pub fn original_name<'a>(&'a self, agent_name: &'a str) -> Option<(&'a str, &'a str)> {
        let alias = agent_name.strip_prefix(FUNCTION_GROUP)?.strip_prefix('.')?;
        Some((alias, self.functions.original_name(alias)?))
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
        for (alias, tool) in self.functions.iter() {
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

    /// The agent may add defaults to the arguments or change how they are
    /// written. A call that could be one of several gets no result, because it
    /// might be that of another.
    fn take_result(&self, alias: &str, arguments: &Value) -> Option<String> {
        let mut approved = self.lock();
        let find = |fits: &dyn Fn(&Value) -> bool| {
            let mut found = approved
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.alias == alias && fits(&entry.arguments));
            let (index, first) = found.next()?;
            // Calls with equal arguments can swap their results.
            found
                .all(|(_, other)| other.arguments == first.arguments)
                .then_some(index)
        };
        let index = find(&|approved| approved == arguments)
            .or_else(|| find(&|approved| extends(arguments, approved)))
            .or_else(|| find(&|_| true))?;
        Some(approved.remove(index).result)
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Approved>> {
        self.approved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether `arguments` are the `approved` ones, with others added.
fn extends(arguments: &Value, approved: &Value) -> bool {
    approved.as_object().is_some_and(|approved| {
        approved
            .iter()
            .all(|(key, value)| arguments.get(key) == Some(value))
    })
}

fn alias(name: &str) -> String {
    let mut alias: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if !alias.starts_with(|c: char| c.is_ascii_alphabetic()) {
        alias.insert_str(0, "f_");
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
            .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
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
    let call = |params: &Value| {
        let alias = params["name"].as_str().unwrap_or_default();
        toolbox
            .take_result(alias, &params["arguments"])
            .ok_or("this call was not approved")
    };
    match mcp::reply(
        SERVER_NAME,
        &request,
        || toolbox.functions.definitions(),
        call,
    ) {
        Some(reply) => Json(reply).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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
        let aliases: Vec<_> = toolbox.functions.iter().map(|(alias, _)| alias).collect();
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

    #[test]
    fn results_are_never_swapped() {
        let toolbox = Toolbox::new(vec![tool("f")]);
        toolbox.approve("f", json!({ "a": 1 }), "one".into());
        toolbox.approve("f", json!({ "a": 2 }), "two".into());
        // The agent added a default.
        let call = json!({ "a": 2, "b": null });
        assert_eq!(toolbox.take_result("f", &call).as_deref(), Some("two"));
        toolbox.approve("f", json!({ "a": 3 }), "three".into());
        // It could be either.
        assert_eq!(toolbox.take_result("f", &json!({ "a": "1" })), None);
    }
}

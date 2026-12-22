//! Answers MCP requests about the caller's functions, over any transport.

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::domain::Tool;

const METHOD_NOT_FOUND: i64 = -32601;
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// `name`, with a number added if it is taken already.
pub fn unique(name: String, taken: &mut HashSet<String>) -> String {
    let mut unique = name.clone();
    let mut suffix = 2;
    while !taken.insert(unique.clone()) {
        unique = format!("{name}_{suffix}");
        suffix += 1;
    }
    unique
}

/// How MCP lists a function, under the name the agent is to use.
pub fn definition(name: &str, tool: &Tool) -> Value {
    json!({
        "name": name,
        "description": tool.description,
        "inputSchema": tool.parameters,
    })
}

/// The reply to a request, or `None` for a notification.
///
/// `call` gets the parameters of a tool call. Its error is for the model.
pub fn reply(
    server: &str,
    request: &Value,
    tools: impl FnOnce() -> Value,
    call: impl FnOnce(&Value) -> Result<String, &'static str>,
) -> Option<Value> {
    let id = request.get("id")?;
    let params = &request["params"];
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"]
                .as_str()
                .unwrap_or(DEFAULT_PROTOCOL_VERSION),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": server, "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => match call(params) {
            Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
            Err(text) => json!({
                "content": [{ "type": "text", "text": text }],
                "isError": true,
            }),
        },
        _ => {
            let error = json!({ "code": METHOD_NOT_FOUND, "message": "method not found" });
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

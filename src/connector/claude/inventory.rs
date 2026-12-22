//! An MCP server on stdio that lists the caller's functions and runs none.
//!
//! The CLI is not allowed to run them either, so a call ends its turn and goes
//! back to the caller.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::domain::Tool;

pub const SERVER_NAME: &str = "caller";
/// What the CLI puts before the name of each function.
pub const PREFIX: &str = "mcp__caller__";

/// The functions as MCP lists them.
pub fn describe(tools: &[Tool]) -> Value {
    tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.parameters,
            })
        })
        .collect()
}

/// Answer requests until the input ends.
pub fn serve(tools: &Value, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    for line in input.lines() {
        let Ok(request) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        if request["id"].is_null() {
            continue;
        }
        let mut reply = answer(tools, &request);
        reply["jsonrpc"] = "2.0".into();
        reply["id"] = request["id"].clone();
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}

fn answer(tools: &Value, request: &Value) -> Value {
    match request["method"].as_str() {
        Some("initialize") => json!({ "result": {
            "protocolVersion": request["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
        }}),
        Some("ping") => json!({ "result": {} }),
        Some("tools/list") => json!({ "result": { "tools": tools } }),
        Some("tools/call") => json!({ "result": {
            "isError": true,
            "content": [{ "type": "text", "text": "The caller runs its functions itself." }],
        }}),
        _ => json!({ "error": { "code": -32601, "message": "Method not found" } }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_tools_and_ignores_notifications() {
        let tools = describe(&[Tool {
            name: "now".into(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
        }]);
        let input = concat!(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\nnoise\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "\n"
        );
        let mut output = Vec::new();
        serve(&tools, input.as_bytes(), &mut output).unwrap();
        let reply: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(reply["id"], 2);
        assert_eq!(reply["result"]["tools"][0]["name"], "now");
    }
}

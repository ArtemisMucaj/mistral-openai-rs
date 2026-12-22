//! An MCP server on stdio that lists the caller's functions and runs none.
//!
//! The CLI is not allowed to run them either, so a call ends its turn and goes
//! back to the caller.

use std::io::{BufRead, Write};

use serde_json::Value;

use crate::connector::mcp;
use crate::domain::Tool;

pub const SERVER_NAME: &str = "caller";
/// What the CLI puts before the name of each function.
pub const PREFIX: &str = "mcp__caller__";

/// The functions as MCP lists them.
pub fn describe(tools: &[Tool]) -> Value {
    tools
        .iter()
        .map(|tool| mcp::definition(&tool.name, tool))
        .collect()
}

/// Answer requests until the input ends.
pub fn serve(tools: &Value, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    for line in input.lines() {
        let Ok(request) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        let refuse = |_: &Value| Err("The caller runs its functions itself.");
        if let Some(reply) = mcp::reply(SERVER_NAME, &request, || tools.clone(), refuse) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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

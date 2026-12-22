//! An MCP server on stdio that lists the caller's functions and runs none.
//!
//! The CLI is not allowed to run them either, so a call ends its turn and goes
//! back to the caller.

use std::collections::HashSet;
use std::io::{BufRead, Write};

use serde_json::Value;

use crate::connector::mcp;
use crate::domain::Tool;

pub const SERVER_NAME: &str = "caller";
/// What the CLI puts before the name of each function.
pub const PREFIX: &str = "mcp__caller__";

/// Leaves room for the prefix in the longest name that Claude accepts.
const LONGEST_NAME: usize = 100;

/// The caller's functions. Each has an alias, because the CLI would change
/// names such as `git.search` by itself.
pub struct Functions(Vec<(String, Tool)>);

impl Functions {
    pub fn new(tools: Vec<Tool>) -> Self {
        let mut taken = HashSet::new();
        let named = |tool: Tool| (mcp::unique(alias(&tool.name), &mut taken), tool);
        Self(tools.into_iter().map(named).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The functions as MCP lists them.
    pub fn describe(&self) -> Value {
        self.0
            .iter()
            .map(|(alias, tool)| mcp::definition(alias, tool))
            .collect()
    }

    /// What the model calls a function, which may no longer be on offer.
    pub fn model_name(&self, name: &str) -> String {
        let offered = self.0.iter().find(|(_, tool)| tool.name == name);
        let alias = offered.map_or_else(|| alias(name), |(alias, _)| alias.clone());
        format!("{PREFIX}{alias}")
    }

    /// The caller's name for what the model called, if it is on offer.
    pub fn original_name(&self, model_name: &str) -> Option<&str> {
        let called = model_name.strip_prefix(PREFIX)?;
        let mut functions = self.0.iter();
        let (_, tool) = functions.find(|(alias, _)| alias == called)?;
        Some(&tool.name)
    }
}

fn alias(name: &str) -> String {
    name.chars()
        .take(LONGEST_NAME)
        .map(|c| match c {
            '-' | '0'..='9' | 'A'..='Z' | 'a'..='z' => c,
            _ => '_',
        })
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
        let tools = Functions::new(vec![Tool {
            name: "now".into(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
        }])
        .describe();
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

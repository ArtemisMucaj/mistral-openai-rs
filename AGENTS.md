# Working on this crate

- `src/domain`: plain types. `src/application`: the `Agent` and `Turn` ports,
  choosing the agent for a model, and matching requests to turns. `src/connector`: the ACP agent and the HTTP API.
  Dependencies point inwards.
- Before a commit: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`. After touching `src/connector/acp`, or for a new Vibe release,
  also run the ignored tests in `tests/real_agent.rs`.
- No `unwrap` or `expect` outside tests. Never log prompts or credentials.
- Vibe stops a program after 60 seconds, except while it waits for permission.
  That is why tool calls are held at the permission request, not at the MCP call.

# Working on this crate

- `src/domain`: plain types. `src/application`: the `Agent` and `Turn` ports,
  choosing the agent for a model, and matching requests to turns.
  `src/connector`: the ACP agent, the Claude CLI and the HTTP API. Dependencies
  point inwards: the domain knows no other layer, the application only the
  domain, and no connector another one. What they share sits beside them.
  `src/main.rs` only puts the parts together.
- Before a commit: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`. After touching `src/connector/acp`, or for a new Vibe release,
  also run the ignored tests in `tests/real_agent.rs`. For
  `src/connector/claude` or a new Claude CLI, run the one in `tests/claude.rs`.
- No `unwrap` or `expect` outside tests. Never log prompts or credentials.
- Vibe stops a program after 60 seconds, except while it waits for permission.
  That is why tool calls are held at the permission request, not at the MCP call.
- The Claude CLI must never run a tool itself. It only gets a server that lists
  the caller's functions, and a run that turns on any other tool is refused.
- Earlier user messages go to the Claude CLI one at a time, each after the
  result of the one before. Otherwise it reorders them.
- Both agents act on what a prompt says: `/command` runs a command and `@path`
  reads a file of the host. The caller's words must never reach them that way.
  Vibe gets them as a resource, not as text. Claude runs with attachments off,
  and no message starts with a slash.

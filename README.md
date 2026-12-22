# mistral-openai-rs

Runs an OpenAI-compatible API on localhost, answered by Mistral Vibe through
your Mistral account. Tool calling works.

## Run

```sh
uv tool install mistral-vibe    # provides vibe-acp
cargo install --git https://github.com/ArtemisMucaj/mistral-openai-rs
mistral-openai-rs login         # once
mistral-openai-rs
```

On Linux you can skip Rust and download a built binary instead of using `cargo install`:

```sh
curl -L "https://github.com/ArtemisMucaj/mistral-openai-rs/releases/latest/download/mistral-openai-rs-$(uname -m)-unknown-linux-gnu.tar.gz" \
  | tar -xz -C ~/.local/bin
```

On Alpine or an older distribution, replace `gnu` with `musl`.

Then point any OpenAI client at `http://127.0.0.1:8787/v1`, with any API key:

```sh
curl http://127.0.0.1:8787/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"messages": [{"role": "user", "content": "Hello"}]}'
```

Leave `model` out to use your account's default, or pick one from `/v1/models`.
See `--help` for the port and other options.

It only answers this machine. To reach it from others, set a key that clients
must then send:

```sh
API_KEY=something-long mistral-openai-rs --listen 0.0.0.0
```

## How it works

It keeps one `vibe-acp` process running, with its own settings, separate from
your normal Vibe setup. Vibe's file and shell tools are turned off. Your tools
are offered to Vibe instead. When the model calls one, the server hands the call
to your client and Vibe waits for the result.

`MISTRAL_API_KEY` is never passed on, so requests use the account you signed in
with.

## Test

```sh
cargo test
cargo test --test real_agent -- --ignored   # real vibe-acp, scripted model
```

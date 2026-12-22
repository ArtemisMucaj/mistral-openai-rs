//! Drives the real `vibe-acp` against a scripted model, so no account is
//! needed: `cargo test --test real_agent -- --ignored`

mod support;

use std::time::{Duration, Instant};

use axum::response::sse::{Event, Sse};
use axum::routing::post;
use axum::{Json, Router};
use mistral_openai_rs::connector::acp::{ProcessLauncher, Profile};
use serde_json::{json, Value};
use support::{function, serve, user, with_results, Server};
use tokio::net::TcpListener;

/// Longer than the 60 seconds the agent gives a program to run.
const SLOW_TOOL: Duration = Duration::from_secs(70);

/// Runs the first offered function twice in parallel, then repeats what it got.
async fn model(
    Json(request): Json<Value>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, axum::Error>>> {
    let messages = request["messages"].as_array().unwrap();
    let last = &messages[messages.len() - 1];
    let text = last["content"].to_string();
    let name = text
        .split("tools.mcp_host.")
        .nth(1)
        .and_then(|rest| rest.split('(').next());
    let (delta, reason) = match name {
        Some(name) if last["role"] == "user" => {
            let code = format!(
                "async function main() {{ return await Promise.all([\
                 tools.mcp_host.{name}({{city: 'Paris'}}), \
                 tools.mcp_host.{name}({{city: 'Oslo'}})]); }}"
            );
            let call = json!({ "index": 0, "id": "c1", "type": "function", "function": {
                "name": "run_typescript", "arguments": json!({ "code": code }).to_string(),
            }});
            (
                json!({ "role": "assistant", "tool_calls": [call] }),
                "tool_calls",
            )
        }
        _ => (
            json!({ "role": "assistant", "content": format!("got {text}") }),
            "stop",
        ),
    };
    let chunk = |choices: Value| {
        json!({
            "id": "x", "object": "chat.completion.chunk", "created": 1, "model": "fake",
            "choices": choices,
            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 },
        })
        .to_string()
    };
    let frames = [
        chunk(json!([{ "index": 0, "delta": delta, "finish_reason": null }])),
        chunk(json!([{ "index": 0, "delta": {}, "finish_reason": reason }])),
        "[DONE]".to_owned(),
    ];
    Sse::new(futures_util::stream::iter(
        frames.map(|frame| Ok(Event::default().data(frame))),
    ))
}

async fn start(home: &std::path::Path) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route("/v1/chat/completions", post(model));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut profile = Profile::new(home);
    profile.extra = format!(
        r#"
        active_model = "fake"
        [[providers]]
        name = "fake"
        api_base = "http://{address}/v1"
        api_key_env_var = ""
        [[models]]
        name = "fake"
        provider = "fake"
        alias = "fake"
        max_context_length = 200000
        "#
    )
    .parse()
    .unwrap();
    let launcher = ProcessLauncher {
        command: "vibe-acp".into(),
        profile,
    };
    serve(launcher, Duration::from_secs(300)).await
}

async fn call_and_answer(server: &Server, tool: &str, result: &str, delay: Duration) -> String {
    let mut request = json!({ "messages": [user("go")], "tools": [function(tool)] });
    let (status, answer) = server.chat(request.clone()).await;
    assert_eq!(status, 200, "{answer}");
    let calls = answer["choices"][0]["message"]["tool_calls"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool calls in {answer}"));
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["function"]["name"], tool);
    tokio::time::sleep(delay).await;
    request["messages"] = with_results(vec![user("go")], &answer, |arguments| {
        format!("{result} {arguments}")
    })
    .into();
    let (status, answer) = server.chat(request).await;
    assert_eq!(status, 200, "{answer}");
    assert!(answer["usage"]["total_tokens"].as_u64() > Some(0));
    let content = answer["choices"][0]["message"]["content"].as_str();
    content.unwrap().to_owned()
}

#[tokio::test]
#[ignore = "needs vibe-acp"]
async fn answers_lists_models_and_keeps_tools_apart() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path()).await;
    let models = server.relay.models().await.unwrap();
    assert!(models.iter().any(|model| model.id == "fake"));

    let started = Instant::now();
    let (status, body) = server.chat(json!({ "messages": [user("ping")] })).await;
    assert_eq!(status, 200, "{body}");
    println!("warm answer in {:?}", started.elapsed());
    let content = body["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(content.contains("ping"));

    // Sessions that open together, some with the same tool, then one more.
    for _ in 0..5 {
        let answers = ["one", "two", "three", "four", "five", "six"].map(|result| {
            let server = &server;
            async move {
                (
                    result,
                    call_and_answer(server, "same", result, Duration::ZERO).await,
                )
            }
        });
        for (result, answer) in futures_util::future::join_all(answers).await {
            assert!(answer.contains(result), "{result}: {answer}");
        }
    }
    let (a, b) = tokio::join!(
        call_and_answer(&server, "get-weather", "sunny", Duration::ZERO),
        call_and_answer(&server, "find_flight", "booked", Duration::ZERO),
    );
    assert!(
        a.contains("sunny") && a.contains("Paris") && a.contains("Oslo"),
        "{a}"
    );
    assert!(b.contains("booked") && !b.contains("sunny"), "{b}");
    let c = call_and_answer(&server, "third", "done", Duration::ZERO).await;
    assert!(c.contains("done"), "{c}");
}

/// The scripted model repeats what it gets, so that shows what reached it.
#[tokio::test]
#[ignore = "needs vibe-acp"]
async fn does_not_act_on_what_messages_say() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path()).await;
    let image = home.path().join("private.png");
    std::fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
    for text in [
        "/help".to_owned(),
        "/proxy-setup HTTPS_PROXY http://127.0.0.1:1".to_owned(),
        format!("Describe @{}", image.display()),
    ] {
        let (status, body) = server.chat(json!({ "messages": [user(&text)] })).await;
        assert_eq!(status, 200, "{body}");
        let content = body["choices"][0]["message"]["content"].as_str().unwrap();
        assert!(content.starts_with("got "), "{content}");
        assert!(content.contains(&text), "{content}");
        assert!(!content.contains("image_url"), "{content}");
    }
    let settings = std::fs::read_to_string(home.path().join(".env")).unwrap_or_default();
    assert!(!settings.contains("PROXY"), "{settings}");
}

#[tokio::test]
#[ignore = "needs vibe-acp and over a minute"]
async fn waits_for_slow_tools() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path()).await;
    let answer = call_and_answer(&server, "slow", "finally", SLOW_TOOL).await;
    assert!(answer.contains("finally"), "{answer}");
}

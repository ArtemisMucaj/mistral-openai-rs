//! The HTTP API from end to end, over an in-memory agent.

mod support;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use mistral_openai_rs::application::Agent;
use mistral_openai_rs::connector::acp::AcpAgent;
use serde_json::{json, Value};
use support::fake_agent::{FakeAgent, Log, OPENING};
use support::{function, serve, serve_with_key, user, with_results, Server};

const LONG: Duration = Duration::from_secs(60);

async fn start(tool_timeout: Duration) -> (Server, Arc<Log>) {
    let log = Arc::new(Log::default());
    let agent = FakeAgent {
        log: Arc::clone(&log),
        signed_in: true,
        ignores: None,
    };
    (serve(agent, tool_timeout).await, log)
}

fn weather_request(messages: &[Value]) -> Value {
    json!({ "messages": messages, "tools": [function("get-weather")] })
}

/// Results that show which call they belong to.
fn forecast(arguments: &str) -> String {
    let arguments: Value = serde_json::from_str(arguments).unwrap();
    format!("{}:sunny", arguments["city"].as_str().unwrap())
}

#[tokio::test]
async fn answers_a_message() {
    let (server, log) = start(LONG).await;
    let (status, body) = server
        .chat(json!({
            "model": "small",
            "reasoning_effort": "xhigh",
            "messages": [user("hi")],
        }))
        .await;
    assert_eq!(status, 200);
    let choice = &body["choices"][0];
    assert_eq!(choice["message"]["content"], "Hello there");
    assert_eq!(choice["message"]["reasoning_content"], "hmm");
    assert_eq!(choice["finish_reason"], "stop");
    assert_eq!(body["usage"]["total_tokens"], 15);
    assert_eq!(body["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
    assert_eq!(
        *log.options.lock().unwrap(),
        [
            ("model".to_owned(), "small".to_owned()),
            ("thinking".to_owned(), "high".to_owned()),
        ]
    );
}

#[tokio::test]
async fn streams_a_message() {
    let (server, _) = start(LONG).await;
    let chunks = server
        .stream(json!({
            "messages": [user("hi")],
            "stream_options": { "include_usage": true },
        }))
        .await;
    let text: String = chunks
        .iter()
        .filter_map(|chunk| chunk["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(text, "Hello there");
    let last = &chunks[chunks.len() - 1];
    assert_eq!(last["choices"], json!([]));
    assert_eq!(last["usage"]["completion_tokens"], 5);
}

#[tokio::test]
async fn runs_parallel_then_dependent_tool_calls() {
    let (server, log) = start(LONG).await;
    let messages = vec![user("weather?")];
    let (_, first) = server.chat(weather_request(&messages)).await;
    assert_eq!(first["choices"][0]["finish_reason"], "tool_calls");
    let calls = first["choices"][0]["message"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(calls.len(), 2);
    // The caller's own name, not the alias the agent uses.
    assert_eq!(calls[0]["function"]["name"], "get-weather");

    let messages = with_results(messages, &first, forecast);
    let (_, second) = server.chat(weather_request(&messages)).await;
    assert_eq!(
        second["choices"][0]["message"]["tool_calls"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let messages = with_results(messages, &second, forecast);
    let (_, last) = server.chat(weather_request(&messages)).await;
    assert_eq!(
        last["choices"][0]["message"]["content"],
        "Paris:sunny Oslo:sunny Rome:sunny"
    );
    assert_eq!(log.prompts.lock().unwrap().len(), 1, "one turn throughout");
}

#[tokio::test]
async fn streams_tool_calls() {
    let (server, _) = start(LONG).await;
    let chunks = server.stream(weather_request(&[user("weather?")])).await;
    let calls = chunks
        .iter()
        .find_map(|chunk| chunk["choices"][0]["delta"]["tool_calls"].as_array())
        .unwrap();
    assert_eq!(calls[1]["index"], 1);
    assert_eq!(calls[1]["function"]["arguments"], r#"{"city":"Oslo"}"#);
    let last = &chunks[chunks.len() - 1];
    assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
}

#[tokio::test]
async fn keeps_concurrent_tool_calls_apart() {
    let (server, _) = start(LONG).await;
    let run = |tag: &'static str| {
        let server = &server;
        async move {
            let mut messages = vec![user("weather?")];
            loop {
                let (_, answer) = server.chat(weather_request(&messages)).await;
                let choice = &answer["choices"][0];
                if choice["finish_reason"] == "stop" {
                    return choice["message"]["content"].as_str().unwrap().to_owned();
                }
                messages = with_results(messages, &answer, |_| tag.to_owned());
            }
        }
    };
    let (a, b) = tokio::join!(run("a"), run("b"));
    assert_eq!((a.as_str(), b.as_str()), ("a a a", "b b b"));
}

#[tokio::test]
async fn opens_one_session_at_a_time() {
    let (server, log) = start(LONG).await;
    let ask = || server.chat(json!({ "messages": [user("hi")] }));
    let (a, b, c) = tokio::join!(ask(), ask(), server.relay.models());
    assert_eq!((a.0, b.0), (200, 200));
    c.unwrap();

    // Leaving while a session opens does not let the next one in early.
    let left = tokio::time::timeout(OPENING / 4, server.relay.models()).await;
    assert!(left.is_err());
    let (status, _) = ask().await;
    assert_eq!(status, 200);
    assert_eq!(log.overlaps.load(Ordering::SeqCst), 0);
    // The abandoned session was the fourth one.
    assert!(log.closed.lock().unwrap().contains(&"s3".to_owned()));
}

#[tokio::test]
async fn asks_for_missing_tool_results() {
    let (server, _) = start(LONG).await;
    let messages = vec![user("weather?")];
    let (_, first) = server.chat(weather_request(&messages)).await;
    let mut partial = with_results(messages, &first, forecast);
    let missing = partial.pop().unwrap();
    let (status, body) = server.chat(weather_request(&partial)).await;
    assert_eq!(status, 400);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains(missing["tool_call_id"].as_str().unwrap()));
    // The turn is still there for a complete request.
    partial.push(missing);
    let (status, _) = server.chat(weather_request(&partial)).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn late_tool_results_start_a_new_turn() {
    let (server, log) = start(Duration::ZERO).await;
    let messages = vec![user("weather?")];
    let (_, first) = server.chat(weather_request(&messages)).await;
    server.relay.expire();
    log.cancelled.notified().await;
    let messages = with_results(messages, &first, forecast);
    let (status, _) = server.chat(weather_request(&messages)).await;
    assert_eq!(status, 200);
    let prompts = log.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("Oslo:sunny"));
}

#[tokio::test]
async fn results_for_an_agent_that_crashed_start_a_new_turn() {
    let (server, log) = start(LONG).await;
    let messages = vec![user("weather?")];
    let (_, first) = server.chat(weather_request(&messages)).await;
    server.chat(json!({ "messages": [user("crash")] })).await;
    let messages = with_results(messages, &first, forecast);
    let (status, answer) = server.chat(weather_request(&messages)).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(*log.launches.lock().unwrap(), 2);
}

#[tokio::test]
async fn results_with_images_reach_the_agent() {
    let (server, log) = start(LONG).await;
    let messages = vec![user("weather?")];
    let (_, first) = server.chat(weather_request(&messages)).await;
    let mut messages = with_results(messages, &first, forecast);
    messages.last_mut().unwrap()["content"] = json!([
        { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
    ]);
    let (status, answer) = server.chat(weather_request(&messages)).await;
    assert_eq!(status, 200, "{answer}");
    let prompts = log.prompts.lock().unwrap();
    assert!(prompts[1].contains("[1 image(s) attached here]"));
}

#[tokio::test]
async fn cancels_when_the_client_leaves() {
    let (server, log) = start(LONG).await;
    let body = json!({ "messages": [user("hang")], "stream": true });
    let mut response = server.post(&body).await;
    response.chunk().await.unwrap();
    drop(response);
    tokio::time::timeout(LONG, log.cancelled.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn reports_errors_like_openai() {
    let (server, _) = start(LONG).await;
    let (status, body) = server
        .chat(json!({ "model": "nope", "messages": [user("hi")] }))
        .await;
    assert_eq!(status, 404);
    assert_eq!(body["error"]["code"], "model_not_found");

    let (status, body) = server.chat(json!({ "messages": [user("limited")] })).await;
    assert_eq!(status, 429);
    assert_eq!(body["error"]["type"], "rate_limit_error");

    let (status, body) = server.chat(json!({ "messages": "hi" })).await;
    assert_eq!(status, 422);
    assert!(body["error"]["message"].is_string());

    let streamed = json!({ "messages": [user("limited")], "stream": true });
    assert_eq!(server.post(&streamed).await.status(), 429);
}

#[tokio::test]
async fn restarts_an_agent_that_crashed() {
    let (server, log) = start(LONG).await;
    let (status, _) = server.chat(json!({ "messages": [user("crash")] })).await;
    assert_eq!(status, 502);
    let (status, _) = server.chat(json!({ "messages": [user("hi")] })).await;
    assert_eq!(status, 200);
    assert_eq!(*log.launches.lock().unwrap(), 2);
}

/// The clock is paused, so it jumps to the time limit at once.
#[tokio::test(start_paused = true)]
async fn gives_up_on_an_agent_that_hangs_and_starts_it_again() {
    for method in ["initialize", "session/new"] {
        let log = Arc::new(Log::default());
        let agent = AcpAgent::new(FakeAgent {
            log: Arc::clone(&log),
            signed_in: true,
            ignores: Some(method),
        });
        for launches in 1..=2 {
            let answer = tokio::time::timeout(LONG * 10, agent.models()).await;
            let error = answer.expect(method).unwrap_err().to_string();
            assert!(error.contains("did not answer"), "{error}");
            assert_eq!(*log.launches.lock().unwrap(), launches);
        }
    }
}

#[tokio::test]
async fn says_when_nobody_is_signed_in() {
    let agent = FakeAgent {
        log: Arc::default(),
        signed_in: false,
        ignores: None,
    };
    let server = serve(agent, LONG).await;
    let (status, body) = server.chat(json!({ "messages": [user("hi")] })).await;
    assert_eq!(status, 401);
    assert!(body["error"]["message"].as_str().unwrap().contains("login"));
}

#[tokio::test]
async fn lists_models_to_local_callers_only() {
    let (server, _) = start(LONG).await;
    let request = || server.client.get(format!("{}/models", server.url));
    let body: Value = request().send().await.unwrap().json().await.unwrap();
    assert_eq!(body["data"][0]["id"], "large");
    let rebound = request().header("host", "evil.example").send().await;
    assert_eq!(rebound.unwrap().status(), 403);
}

#[tokio::test]
async fn answers_other_hosts_that_send_the_key() {
    let agent = FakeAgent {
        log: Arc::default(),
        signed_in: true,
        ignores: None,
    };
    let server = serve_with_key(agent, LONG, Some("secret")).await;
    let request = || {
        let request = server.client.get(format!("{}/models", server.url));
        request.header("host", "router.example:8787")
    };
    let accepted = request().bearer_auth("secret").send().await.unwrap();
    assert_eq!(accepted.status(), 200);

    let wrong = request().bearer_auth("guess").send().await.unwrap();
    assert_eq!(wrong.status(), 401);
    let body: Value = wrong.json().await.unwrap();
    assert_eq!(body["error"]["code"], "invalid_api_key");
    assert_eq!(request().send().await.unwrap().status(), 401);
}

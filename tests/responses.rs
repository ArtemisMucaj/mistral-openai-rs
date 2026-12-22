//! `/v1/responses` from end to end, over an in-memory agent.

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use support::fake_agent::{FakeAgent, Log};
use support::{calls, serve, Server};

async fn start() -> (Server, Arc<Log>) {
    let log = Arc::new(Log::default());
    let agent = FakeAgent {
        log: Arc::clone(&log),
        signed_in: true,
        ignores: None,
    };
    (serve(agent, Duration::from_secs(60)).await, log)
}

async fn stream(server: &Server, mut body: Value) -> Vec<Value> {
    body["stream"] = true.into();
    let text = server.post_response(&body).await.text().await.unwrap();
    let events: Vec<Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let names: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect();
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event["type"], names[index]);
        assert_eq!(event["sequence_number"], index);
    }
    events
}

fn weather(input: Value) -> Value {
    json!({ "input": input, "tools": [{
        "type": "function",
        "name": "get-weather",
        "parameters": { "type": "object", "properties": { "city": { "type": "string" } } },
    }]})
}

fn result(call: &Value) -> Value {
    let arguments: Value = serde_json::from_str(call["arguments"].as_str().unwrap()).unwrap();
    json!({
        "type": "function_call_output",
        "call_id": call["call_id"],
        "output": format!("{}:sunny", arguments["city"].as_str().unwrap()),
    })
}

fn results(response: &Value) -> Vec<Value> {
    calls(response).iter().map(result).collect()
}

const FORECAST: &str = "Paris:sunny Oslo:sunny Rome:sunny";

#[tokio::test]
async fn answers_and_continues_by_id() {
    let (server, log) = start().await;
    let first = json!({ "instructions": "Be brief.", "input": "first question" });
    let (status, first) = server.respond(first).await;
    assert_eq!(status, 200);
    assert_eq!(first["status"], "completed");
    assert_eq!(first["output"][0]["summary"][0]["text"], "hmm");
    assert_eq!(first["output"][1]["content"][0]["text"], "Hello there");
    assert_eq!(first["usage"]["total_tokens"], 15);

    let next = json!({ "input": "and then?", "previous_response_id": first["id"], "store": false });
    let (status, second) = server.respond(next).await;
    assert_eq!(status, 200);
    let prompt = log.prompts.lock().unwrap()[1].clone();
    assert!(prompt.contains("first question") && prompt.contains("Hello there"));
    assert!(!prompt.contains("Be brief."), "instructions are not kept");

    // It asked not to be stored.
    let next = json!({ "input": "more", "previous_response_id": second["id"] });
    let (status, body) = server.respond(next).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "previous_response_not_found");
}

#[tokio::test]
async fn streams_reasoning_then_text() {
    let (server, _) = start().await;
    let events = stream(&server, json!({ "input": "hi" })).await;
    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.reasoning_summary_part.added",
            "response.reasoning_summary_text.delta",
            "response.reasoning_summary_text.done",
            "response.reasoning_summary_part.done",
            "response.output_item.done",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    let response = &events[15]["response"];
    assert_eq!(response["output"][1], events[14]["item"]);
    assert_eq!(events[14]["output_index"], 1);
}

#[tokio::test]
async fn runs_tools_with_the_whole_history() {
    let (server, log) = start().await;
    let mut input = vec![json!({ "role": "user", "content": "weather?" })];
    let (_, first) = server.respond(weather(json!(input))).await;
    assert_eq!(calls(&first).len(), 2);
    assert_eq!(calls(&first)[0]["name"], "get-weather");
    // Each result right after its call, as some clients do.
    for call in calls(&first) {
        input.extend([call.clone(), result(&call)]);
    }
    let (_, second) = server.respond(weather(json!(input))).await;
    input.extend(calls(&second));
    input.extend(results(&second));
    let (_, last) = server.respond(weather(json!(input))).await;
    assert_eq!(last["output"][0]["content"][0]["text"], FORECAST);
    assert_eq!(log.prompts.lock().unwrap().len(), 1, "one turn throughout");
}

#[tokio::test]
async fn streams_tools_and_continues_by_id() {
    let (server, log) = start().await;
    let mut events = stream(&server, weather(json!("weather?"))).await;
    let done = events
        .iter()
        .find(|event| event["type"] == "response.function_call_arguments.done")
        .unwrap();
    assert_eq!(done["arguments"], r#"{"city":"Paris"}"#);
    for _ in 0..2 {
        let response = &events.last().unwrap()["response"];
        let mut body = weather(json!(results(response)));
        body["previous_response_id"] = response["id"].clone();
        events = stream(&server, body).await;
    }
    let last = &events.last().unwrap()["response"];
    assert_eq!(last["output"][0]["content"][0]["text"], FORECAST);
    assert_eq!(log.prompts.lock().unwrap().len(), 1, "one turn throughout");
}

#[tokio::test]
async fn reports_errors() {
    let (server, _) = start().await;
    let limited = json!({ "input": "limited", "stream": true });
    assert_eq!(server.post_response(&limited).await.status(), 429);
    let search = json!({ "input": "hi", "tools": [{ "type": "web_search" }] });
    let (status, body) = server.respond(search).await;
    assert_eq!(status, 400);
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("web_search"));
}

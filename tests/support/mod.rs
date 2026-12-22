//! Shared by the end-to-end tests: a running server and a small client.
#![allow(dead_code)]

pub mod fake_agent;
pub mod fake_claude;

use std::sync::Arc;
use std::time::Duration;

use mistral_openai_rs::application::{Agent, Relay};
use mistral_openai_rs::connector::acp::{AcpAgent, Launcher};
use mistral_openai_rs::connector::http;
use serde_json::{json, Value};
use tokio::net::TcpListener;

pub struct Server {
    pub relay: Arc<Relay>,
    pub url: String,
    pub client: reqwest::Client,
}

pub async fn serve(launcher: impl Launcher + 'static, tool_timeout: Duration) -> Server {
    serve_with_key(launcher, tool_timeout, None).await
}

pub async fn serve_with_key(
    launcher: impl Launcher + 'static,
    tool_timeout: Duration,
    api_key: Option<&str>,
) -> Server {
    serve_agent(Arc::new(AcpAgent::new(launcher)), tool_timeout, api_key).await
}

pub async fn serve_agent(
    agent: Arc<dyn Agent>,
    tool_timeout: Duration,
    api_key: Option<&str>,
) -> Server {
    let relay = Arc::new(Relay::new(agent, tool_timeout));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = http::router(Arc::clone(&relay), api_key.map(str::to_owned));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server {
        relay,
        url,
        client: reqwest::Client::new(),
    }
}

impl Server {
    pub async fn post(&self, body: &Value) -> reqwest::Response {
        self.client
            .post(format!("{}/chat/completions", self.url))
            .json(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn chat(&self, body: Value) -> (u16, Value) {
        let response = self.post(&body).await;
        (response.status().as_u16(), response.json().await.unwrap())
    }

    pub async fn post_response(&self, body: &Value) -> reqwest::Response {
        let url = format!("{}/responses", self.url);
        self.client.post(url).json(body).send().await.unwrap()
    }

    pub async fn respond(&self, body: Value) -> (u16, Value) {
        let response = self.post_response(&body).await;
        (response.status().as_u16(), response.json().await.unwrap())
    }

    /// The `data:` payloads of a streamed answer, without the final `[DONE]`.
    pub async fn stream(&self, mut body: Value) -> Vec<Value> {
        body["stream"] = true.into();
        let text = self.post(&body).await.text().await.unwrap();
        let mut data: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .collect();
        assert_eq!(data.pop(), Some("[DONE]"));
        data.iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

pub fn user(text: &str) -> Value {
    json!({ "role": "user", "content": text })
}

pub fn function(name: &str) -> Value {
    json!({ "type": "function", "function": {
        "name": name,
        "description": "Looks something up",
        "parameters": {
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
        },
    }})
}

/// The function calls in an answer of the Responses API.
pub fn calls(response: &Value) -> Vec<Value> {
    let output = response["output"].as_array().unwrap();
    let is_call = |item: &&Value| item["type"] == "function_call";
    output.iter().filter(is_call).cloned().collect()
}

/// The conversation after running every tool call in `answer`.
pub fn with_results(
    mut messages: Vec<Value>,
    answer: &Value,
    run: impl Fn(&str) -> String,
) -> Vec<Value> {
    let message = &answer["choices"][0]["message"];
    messages.push(message.clone());
    for call in message["tool_calls"].as_array().unwrap() {
        messages.push(json!({
            "role": "tool",
            "tool_call_id": call["id"],
            "content": run(call["function"]["arguments"].as_str().unwrap()),
        }));
    }
    messages
}

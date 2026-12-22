//! An in-memory agent that speaks just enough ACP. What it does is chosen by a
//! word in the prompt.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mistral_openai_rs::connector::acp::{Launcher, Streams};
use mistral_openai_rs::domain::RelayError;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Notify};

/// How long a session takes to open.
pub const OPENING: Duration = Duration::from_millis(40);

#[derive(Default)]
pub struct Log {
    pub prompts: Mutex<Vec<String>>,
    pub options: Mutex<Vec<(String, String)>>,
    pub launches: Mutex<usize>,
    /// Sessions asked for while another was still opening.
    pub overlaps: AtomicUsize,
    pub closed: Mutex<Vec<String>>,
    /// Signalled when a prompt is cancelled before it finished.
    pub cancelled: Notify,
}

pub struct FakeAgent {
    pub log: Arc<Log>,
    pub signed_in: bool,
    /// A method that never gets an answer.
    pub ignores: Option<&'static str>,
}

impl Launcher for FakeAgent {
    fn launch(&self) -> Result<Streams, RelayError> {
        *self.log.launches.lock().unwrap() += 1;
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (reader, writer) = tokio::io::split(ours);
        tokio::spawn(run(
            theirs,
            Arc::clone(&self.log),
            self.signed_in,
            self.ignores,
        ));
        Ok(Streams {
            reader: Box::new(reader),
            writer: Box::new(writer),
            process: None,
        })
    }

    fn workspace(&self) -> String {
        "/".into()
    }
}

type Answers = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

struct Session {
    id: String,
    tools_url: Option<String>,
    output: mpsc::UnboundedSender<Value>,
    answers: Answers,
}

async fn run(
    stream: tokio::io::DuplexStream,
    log: Arc<Log>,
    signed_in: bool,
    ignores: Option<&str>,
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let (output, mut queue) = mpsc::unbounded_channel::<Value>();
    let writing = tokio::spawn(async move {
        while let Some(message) = queue.recv().await {
            let line = format!("{message}\n");
            if writer.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
    });
    let answers = Answers::default();
    let mut sessions: HashMap<String, Arc<Session>> = HashMap::new();
    let mut prompts = HashMap::new();
    let opening = Arc::new(AtomicBool::new(false));
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).unwrap();
        let params = &message["params"];
        let session_id = params["sessionId"].as_str().unwrap_or("").to_owned();
        let reply = |result: Value| {
            let _ = output.send(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }));
        };
        let fail = |code: i64, text: &str| {
            let error = json!({ "code": code, "message": text });
            let _ = output.send(json!({ "jsonrpc": "2.0", "id": message["id"], "error": error }));
        };
        match message["method"].as_str() {
            None => {
                let id = message["id"].as_u64().unwrap();
                let waiting = answers.lock().unwrap().remove(&id);
                let _ = waiting.unwrap().send(message["result"].clone());
            }
            method if method == ignores => {}
            Some("initialize") => {
                let _ = output.send(json!("not a message"));
                reply(json!({ "agentInfo": { "version": "3.2.7" } }));
            }
            Some("session/new") if !signed_in => fail(-32000, "Sign in to continue."),
            Some("session/new") => {
                let id = format!("s{}", sessions.len());
                let url = params["mcpServers"][0]["url"].as_str().map(str::to_owned);
                sessions.insert(
                    id.clone(),
                    Arc::new(Session {
                        id: id.clone(),
                        tools_url: url,
                        output: output.clone(),
                        answers: Arc::clone(&answers),
                    }),
                );
                if opening.swap(true, Ordering::SeqCst) {
                    log.overlaps.fetch_add(1, Ordering::SeqCst);
                }
                let (opening, output) = (Arc::clone(&opening), output.clone());
                let result = json!({ "sessionId": id, "configOptions": config_options() });
                let answer = json!({ "jsonrpc": "2.0", "id": message["id"], "result": result });
                tokio::spawn(async move {
                    tokio::time::sleep(OPENING).await;
                    opening.store(false, Ordering::SeqCst);
                    let _ = output.send(answer);
                });
            }
            Some("session/set_config_option") => {
                let field = |key: &str| params[key].as_str().unwrap().to_owned();
                if field("value") == "nope" {
                    fail(-32602, "Unknown model: nope");
                } else {
                    let change = (field("configId"), field("value"));
                    log.options.lock().unwrap().push(change);
                    reply(json!({ "configOptions": config_options() }));
                }
            }
            Some("session/prompt") => {
                // Vibe acts on commands and file mentions in text blocks.
                assert_eq!(params["prompt"][0]["text"], "Answer this request.");
                let request = &params["prompt"][1]["resource"]["text"];
                let text = request.as_str().unwrap().to_owned();
                log.prompts.lock().unwrap().push(text.clone());
                if text.contains("crash") {
                    break;
                }
                if text.contains("limited") {
                    fail(-31001, "Slow down");
                    continue;
                }
                let session = Arc::clone(&sessions[&session_id]);
                let (id, log) = (message["id"].clone(), Arc::clone(&log));
                let task = tokio::spawn(async move { session.play(&text, id).await });
                prompts.insert(session_id, (task, log));
            }
            Some("session/cancel") => {
                if let Some((task, log)) = prompts.remove(&session_id) {
                    if !task.is_finished() {
                        task.abort();
                        log.cancelled.notify_one();
                    }
                }
            }
            Some("session/close") => {
                log.closed.lock().unwrap().push(session_id);
                reply(json!({}));
            }
            Some(_) => reply(json!({})),
        }
    }
    writing.abort();
}

fn config_options() -> Value {
    json!([
        { "id": "model", "options": [{ "value": "large" }, { "value": "small" }] },
        { "id": "thinking", "options": [{ "value": "off" }, { "value": "high" }] },
    ])
}

impl Session {
    async fn play(&self, text: &str, prompt_id: Value) {
        if text.contains("hang") {
            self.say("wait");
            std::future::pending::<()>().await;
        }
        if text.contains("weather") {
            // Two calls at once, then one that depends on them.
            let first = self.use_tools(&[(1, "Paris"), (2, "Oslo")]).await;
            let second = self.use_tools(&[(3, "Rome")]).await;
            self.say(&format!("{} {}", first.join(" "), second.join(" ")));
        } else {
            self.update(json!({
                "sessionUpdate": "agent_thought_chunk", "content": { "text": "hmm" },
            }));
            self.say("Hello ");
            self.say("there");
        }
        let _ = self.output.send(json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "result": {
                "stopReason": "end_turn",
                "usage": { "inputTokens": 10, "outputTokens": 5, "cachedReadTokens": 4 },
            },
        }));
    }

    async fn use_tools(&self, calls: &[(u64, &str)]) -> Vec<String> {
        for (id, city) in calls {
            self.update(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": format!("t{id}"),
                "rawInput": { "city": city },
                "_meta": { "tool_name": "mcp_host.get_weather" },
            }));
        }
        let mut results = Vec::new();
        for (id, city) in calls {
            results.push(self.use_tool(*id, city).await);
        }
        results
    }

    async fn use_tool(&self, id: u64, city: &str) -> String {
        // Unique across sessions, unlike the tool call ids.
        let request_id = id + 1000 * self.id[1..].parse::<u64>().unwrap();
        let (sender, answer) = oneshot::channel();
        self.answers.lock().unwrap().insert(request_id, sender);
        let _ = self.output.send(json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": self.id,
                "toolCall": { "toolCallId": format!("t{id}") },
            },
        }));
        let answer = answer.await.unwrap();
        assert_eq!(answer["outcome"]["optionId"], "allow_once");
        let result: Value = reqwest::Client::new()
            .post(self.tools_url.as_ref().unwrap())
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "get_weather", "arguments": { "city": city } },
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        self.update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": format!("t{id}"),
            "status": "completed",
        }));
        let text = &result["result"]["content"][0]["text"];
        text.as_str().unwrap().to_owned()
    }

    fn say(&self, text: &str) {
        self.update(json!({
            "sessionUpdate": "agent_message_chunk", "content": { "text": text },
        }));
    }

    fn update(&self, update: Value) {
        let _ = self.output.send(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": self.id, "update": update },
        }));
    }
}

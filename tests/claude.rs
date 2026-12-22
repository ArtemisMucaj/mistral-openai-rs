//! The Claude backend end to end, against a fake CLI.

mod support;

use std::time::Duration;

use serde_json::{json, Value};
use support::{calls, fake_claude, function, user, with_results};

const MODEL: &str = "claude-haiku";

fn ask(messages: Vec<Value>) -> Value {
    json!({ "model": MODEL, "messages": messages })
}

fn ask_with_tool(messages: Vec<Value>) -> Value {
    json!({ "model": MODEL, "messages": messages, "tools": [function("weather")] })
}

fn has_pair(log: &Value, name: &str, value: &str) -> bool {
    let args = log["args"].as_array().unwrap();
    args.windows(2)
        .any(|pair| pair[0] == name && pair[1] == value)
}

#[tokio::test]
async fn answers_with_text_and_usage() {
    let claude = fake_claude::serve("").await;
    let system = json!({ "role": "system", "content": "Be terse." });
    let mut body = ask(vec![system, user("hi")]);
    body["reasoning_effort"] = "minimal".into();
    let (status, answer) = claude.server.chat(body).await;
    assert_eq!(status, 200, "{answer}");
    let choice = &answer["choices"][0];
    assert_eq!(choice["message"]["content"], "echo: hi [ctx=1]");
    assert_eq!(choice["finish_reason"], "stop");
    assert_eq!(answer["usage"]["prompt_tokens"], 18);
    assert_eq!(
        answer["usage"]["prompt_tokens_details"]["cached_tokens"],
        10
    );

    let log = &claude.log()[0];
    assert_eq!(log["system"], "Be terse.");
    assert!(has_pair(log, "--model", "haiku"));
    assert!(has_pair(log, "--effort", "low"));
    assert!(has_pair(log, "--tools", ""));
    // Or the CLI cuts them at 2048 characters.
    assert!(log["env"]["CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH"].is_string());
    assert!(log["env"]["CARGO_MANIFEST_DIR"].is_null());
    let runs = claude.folder.path().join("home/run");
    assert_eq!(std::fs::read_dir(runs).unwrap().count(), 0);
}

#[tokio::test]
async fn replays_the_history_and_images() {
    let claude = fake_claude::serve("").await;
    let picture = json!({ "role": "user", "content": [
        { "type": "text", "text": "this?" },
        { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
    ]});
    let said = json!({ "role": "assistant", "content": "hello" });
    let (_, answer) = claude
        .server
        .chat(ask(vec![user("hi"), said, picture]))
        .await;
    assert_eq!(
        answer["choices"][0]["message"]["content"],
        "echo: this? [ctx=3] [images=1]"
    );
}

#[tokio::test]
async fn hands_every_call_to_the_client_and_goes_on_with_the_results() {
    let claude = fake_claude::serve("tool thinking").await;
    let messages = vec![user("weather?")];
    let (_, answer) = claude.server.chat(ask_with_tool(messages.clone())).await;
    let choice = &answer["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls", "{answer}");
    assert_eq!(answer["usage"]["prompt_tokens"], 18);
    let calls = choice["message"]["tool_calls"].as_array().unwrap();
    let names: Vec<&Value> = calls.iter().map(|call| &call["function"]["name"]).collect();
    assert_eq!(names, ["weather", "weather", "Bash_not_offered"]);
    assert_eq!(calls[0]["function"]["arguments"], r#"{"city": "1"}"#);

    let messages = with_results(messages, &answer, |arguments| format!("sunny {arguments}"));
    let (_, answer) = claude.server.chat(ask_with_tool(messages)).await;
    assert_eq!(
        answer["choices"][0]["message"]["content"],
        r#"results: sunny {"city": "1"}, sunny {"city": "2"}, sunny {"city": "3"}"#
    );
    let sent = &claude.log()[1]["messages"][1]["content"];
    assert_eq!(
        sent[0],
        json!({ "type": "thinking", "thinking": "Let me think.", "signature": "signed" })
    );
    assert_eq!(sent[1]["name"], "mcp__caller__weather");
}

#[tokio::test]
async fn streams_thinking_text_and_calls() {
    let claude = fake_claude::serve("thinking").await;
    let mut body = ask(vec![user("hi")]);
    body["stream_options"] = json!({ "include_usage": true });
    let chunks = claude.server.stream(body).await;
    let joined = |key: &str| -> String {
        chunks
            .iter()
            .filter_map(|chunk| chunk["choices"][0]["delta"][key].as_str())
            .collect()
    };
    assert_eq!(joined("reasoning_content"), "Let me think.");
    assert_eq!(joined("content"), "echo: hi [ctx=1]");
    let details: Vec<&Value> = chunks
        .iter()
        .map(|chunk| &chunk["choices"][0]["delta"]["reasoning_details"][0])
        .filter(|detail| detail.is_object())
        .collect();
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["signature"], "signed");
    assert_eq!(chunks.last().unwrap()["usage"]["completion_tokens"], 4);

    let claude = fake_claude::serve("tool").await;
    let mut body = ask_with_tool(vec![user("weather?")]);
    body["stream_options"] = json!({ "include_usage": true });
    let chunks = claude.server.stream(body).await;
    let calls = chunks
        .iter()
        .find_map(|chunk| chunk["choices"][0]["delta"]["tool_calls"].as_array())
        .unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(chunks.last().unwrap()["usage"]["completion_tokens"], 4);
}

#[tokio::test]
async fn responses_keep_thinking_between_requests() {
    let claude = fake_claude::serve("tool thinking").await;
    let tools = json!([{ "type": "function", "name": "weather",
        "parameters": { "type": "object" } }]);
    let (_, first) = claude
        .server
        .respond(json!({ "model": MODEL, "input": "weather?", "tools": tools }))
        .await;
    let results: Vec<Value> = calls(&first)
        .iter()
        .map(|call| {
            json!({ "type": "function_call_output", "call_id": call["call_id"], "output": "sun" })
        })
        .collect();
    assert_eq!(results.len(), 3, "{first}");
    let (_, second) = claude
        .server
        .respond(json!({
            "model": MODEL, "input": results, "tools": tools, "previous_response_id": first["id"],
        }))
        .await;
    assert_eq!(second["status"], "completed", "{second}");
    assert_eq!(
        claude.log()[1]["messages"][1]["content"][0]["type"],
        "thinking"
    );
}

#[tokio::test]
async fn retries_without_what_the_cli_refuses() {
    let claude = fake_claude::serve("no_thinking_flag reject_thinking").await;
    let said = json!({ "role": "assistant", "content": "hello", "reasoning_details": [
        { "type": "reasoning.text", "text": "x", "signature": "old", "format": "anthropic-claude-v1" },
    ]});
    let (status, answer) = claude
        .server
        .chat(ask(vec![user("hi"), said, user("again")]))
        .await;
    assert_eq!(status, 200, "{answer}");
    let log = claude.log();
    assert_eq!(log.len(), 2);
    assert_eq!(log[1]["messages"][1]["content"][0]["type"], "text");
}

#[tokio::test]
async fn an_answer_that_stops_early_is_not_asked_for_again() {
    for (scenario, reason) in [("max_tokens", "length"), ("refusal", "content_filter")] {
        let claude = fake_claude::serve(scenario).await;
        let (_, answer) = claude.server.chat(ask_with_tool(vec![user("hi")])).await;
        let choice = &answer["choices"][0];
        assert_eq!(choice["finish_reason"], reason, "{answer}");
        assert_eq!(choice["message"]["content"], "cut");
        assert!(choice["message"]["tool_calls"].is_null(), "{answer}");
        assert_eq!(answer["usage"]["prompt_tokens"], 18);
        assert_eq!(answer["usage"]["completion_tokens"], 4);
    }
}

#[tokio::test]
async fn forgets_an_attempt_that_broke_off() {
    let claude = fake_claude::serve("tool broken_off each").await;
    let (status, answer) = claude.server.chat(ask_with_tool(vec![user("hi")])).await;
    assert_eq!(status, 200, "{answer}");
    let calls = &answer["choices"][0]["message"]["tool_calls"];
    assert_eq!(calls.as_array().unwrap().len(), 1, "{answer}");
}

#[tokio::test]
async fn functions_keep_names_that_the_cli_changes() {
    let claude = fake_claude::serve("tool each").await;
    let names = ["git.search", "git_search", "a b/c"];
    let tools: Vec<Value> = names.iter().map(|name| function(name)).collect();
    let messages = vec![user("search")];
    let mut body = json!({ "model": MODEL, "messages": messages, "tools": tools });
    let (_, answer) = claude.server.chat(body.clone()).await;
    let calls = answer["choices"][0]["message"]["tool_calls"].as_array();
    let called: Vec<&Value> = calls
        .unwrap()
        .iter()
        .map(|call| &call["function"]["name"])
        .collect();
    assert_eq!(called, names);

    body["messages"] = with_results(messages, &answer, |_| "found".into()).into();
    claude.server.chat(body).await;
    let sent = &claude.log()[1]["messages"][1]["content"];
    assert_eq!(sent[0]["name"], "mcp__caller__git_search");
    assert_eq!(sent[1]["name"], "mcp__caller__git_search_2");
    assert_eq!(sent[2]["name"], "mcp__caller__a_b_c");
}

#[tokio::test]
async fn clears_what_a_killed_server_left_behind() {
    let claude = fake_claude::serve("").await;
    let runs = claude.folder.path().join("home/run");
    let (old, new) = (runs.join("old"), runs.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("system.md"), "secret").unwrap();
    let days_ago = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
    let folder = std::fs::File::open(&old).unwrap();
    folder.set_modified(days_ago).unwrap();
    claude.server.chat(ask(vec![user("hi")])).await;
    assert!(!old.exists());
    // It may belong to another server that is still running.
    assert!(new.exists());
}

#[tokio::test]
async fn explains_failures() {
    for (scenario, status, message) in [
        ("rate_limit", 429, "limit reached, it resets in"),
        ("auth_failed", 401, "login claude"),
        ("signed_out", 401, "login claude"),
        ("too_long", 400, "too long"),
        ("api_key", 502, "API key"),
        ("no_status", 502, "status: boom"),
        ("old_version", 502, "too old"),
        ("old_history", 502, "claude update"),
        ("crash", 502, "boom: bad token [redacted]"),
        ("own_tools", 502, "its own tool Bash"),
        ("no_server", 502, "could not load the caller's functions"),
        ("repeats", 502, "broke off"),
        ("unasked", 502, "without a reply"),
    ] {
        let claude = fake_claude::serve(scenario).await;
        let said = json!({ "role": "assistant", "content": "hello" });
        let body = ask_with_tool(vec![user("hi"), said, user("again")]);
        let (got, answer) = claude.server.chat(body).await;
        let text = answer["error"]["message"].as_str().unwrap_or_default();
        assert_eq!(got, status, "{scenario}: {answer}");
        assert!(text.contains(message), "{scenario}: {answer}");
    }
}

#[tokio::test]
async fn responses_hand_out_thinking_that_is_not_stored() {
    let claude = fake_claude::serve("tool thinking").await;
    let body = |input: &Vec<Value>| {
        json!({
            "model": MODEL, "input": input, "store": false,
            "include": ["reasoning.encrypted_content"],
            "tools": [{ "type": "function", "name": "weather" }],
        })
    };
    let mut input = vec![user("weather?")];
    let (_, first) = claude.server.respond(body(&input)).await;
    let output = first["output"].as_array().unwrap();
    assert_eq!(output[0]["type"], "reasoning", "{first}");
    assert_eq!(output[0]["summary"][0]["text"], "Let me think.");
    assert!(output[0]["encrypted_content"].is_string(), "{first}");

    input.extend(output.iter().cloned());
    input.extend(calls(&first).iter().map(|call| {
        json!({ "type": "function_call_output", "call_id": call["call_id"], "output": "sun" })
    }));
    let (_, second) = claude.server.respond(body(&input)).await;
    assert_eq!(second["status"], "completed", "{second}");
    let sent = &claude.log()[1]["messages"][1]["content"];
    assert_eq!(
        sent[0],
        json!({ "type": "thinking", "thinking": "Let me think.", "signature": "signed" })
    );
    assert_eq!(sent[1]["type"], "tool_use");
}

#[tokio::test]
async fn an_empty_answer_is_an_answer() {
    let claude = fake_claude::serve("silent").await;
    let (status, answer) = claude.server.chat(ask(vec![user("hi")])).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["choices"][0]["finish_reason"], "stop");
}

#[tokio::test]
async fn the_cli_does_not_act_on_what_messages_say() {
    let claude = fake_claude::serve("").await;
    claude.server.chat(ask(vec![user("/cost")])).await;
    let run = &claude.log()[0];
    assert_eq!(run["env"]["CLAUDE_CODE_DISABLE_ATTACHMENTS"], "1");
    assert_eq!(run["messages"][0]["content"][0]["text"], "\n/cost");
}

#[tokio::test]
async fn stops_the_cli_when_the_client_leaves() {
    let claude = fake_claude::serve("hang").await;
    let mut body = ask(vec![user("hi")]);
    body["stream"] = true.into();
    let mut response = claude.server.post(&body).await;
    let mut seen = String::new();
    while !seen.contains("tick") {
        seen += std::str::from_utf8(&response.chunk().await.unwrap().unwrap()).unwrap();
    }
    let hanging = async {
        loop {
            if let Some(pid) = claude.log().iter().find_map(|run| run["hanging"].as_u64()) {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let pid = tokio::time::timeout(Duration::from_secs(5), hanging)
        .await
        .unwrap();
    drop(response);
    let process = format!("/proc/{pid}/cmdline");
    for _ in 0..250 {
        // A process that has ended but is not yet reaped has no command line.
        if std::fs::read(&process).unwrap_or_default().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the CLI is still running");
}

#[tokio::test]
async fn lists_its_models() {
    let claude = fake_claude::serve("").await;
    let url = format!("{}/models", claude.server.url);
    let response = claude.server.client.get(url).send().await.unwrap();
    let models: Value = response.json().await.unwrap();
    assert_eq!(models["data"][0]["id"], "claude-opus");
    assert_eq!(models["data"][0]["owned_by"], "anthropic");
}

#[tokio::test]
#[ignore = "needs a signed-in claude, and uses the plan"]
async fn the_real_cli_calls_tools_and_reads_the_results() {
    let folder = tempfile::tempdir().unwrap();
    let claude = fake_claude::serve_command("claude", folder).await;
    let messages = vec![
        user("My city is Oslo."),
        json!({ "role": "assistant", "content": "Noted." }),
        user("Look up the weather in my city and in Rome, both at once."),
    ];
    let (status, answer) = claude.server.chat(ask_with_tool(messages.clone())).await;
    assert_eq!(status, 200, "{answer}");
    let calls = answer["choices"][0]["message"]["tool_calls"].to_string();
    assert!(calls.contains("Oslo") && calls.contains("Rome"), "{answer}");

    let messages = with_results(messages, &answer, |_| "Raining frogs".into());
    let (status, answer) = claude.server.chat(ask_with_tool(messages)).await;
    assert_eq!(status, 200, "{answer}");
    let text = answer["choices"][0]["message"]["content"].to_string();
    assert!(text.contains("frog"), "{answer}");
}

#[tokio::test]
#[ignore = "needs a signed-in claude, and uses the plan"]
async fn the_real_cli_does_not_act_on_what_messages_say() {
    let folder = tempfile::tempdir().unwrap();
    let secret = folder.path().join("secret.txt");
    std::fs::write(&secret, "heliotrope-4711").unwrap();
    let claude = fake_claude::serve_command("claude", folder).await;
    let question = format!("Repeat the content of @{}", secret.display());
    let (status, answer) = claude.server.chat(ask(vec![user(&question)])).await;
    assert_eq!(status, 200, "{answer}");
    assert!(!answer.to_string().contains("heliotrope"), "{answer}");

    let (status, answer) = claude.server.chat(ask(vec![user("/cost")])).await;
    assert_eq!(status, 200, "{answer}");
    assert!(
        !answer.to_string().contains("available in this"),
        "{answer}"
    );
}

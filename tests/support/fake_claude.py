#!/usr/bin/env python3
"""Fake `claude` CLI: speaks its stream-json protocol without any model.

It is run through a link in a folder of the test's own. The file `scenario`
there picks what happens, and each run adds a line to the file `log`.
The answer is "echo: <last text> [ctx=<messages seen>]".
"""
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(sys.argv[0]))
SCENARIO = open(os.path.join(HERE, "scenario")).read().split()
ARGS = sys.argv[1:]
USAGE = {"input_tokens": 3, "cache_read_input_tokens": 10, "cache_creation_input_tokens": 5, "output_tokens": 4}


def out(event):
    print(json.dumps(event), flush=True)


def stream(event):
    out({"type": "stream_event", "event": event})


def option(name):
    return ARGS[ARGS.index(name) + 1] if name in ARGS else None


def log(record):
    with open(os.path.join(HERE, "log"), "a") as file:
        file.write(json.dumps(record) + "\n")


def block(index, start, deltas=()):
    stream({"type": "content_block_start", "index": index, "content_block": start})
    for delta in deltas:
        stream({"type": "content_block_delta", "index": index, "delta": delta})
    stream({"type": "content_block_stop", "index": index})


def result(**fields):
    out({"type": "result", "subtype": "success", "is_error": False, "num_turns": 1, "result": "", "usage": USAGE, **fields})


def fail(kind, text):
    out({"type": "assistant", "error": kind, "message": {"content": [{"type": "text", "text": text}]}})
    result(is_error=True, result=text)
    return 1


def list_tools(path):
    names, servers = [], []
    for name, server in json.load(open(path))["mcpServers"].items():
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
        ]
        lines = "".join(json.dumps(request) + "\n" for request in requests)
        done = subprocess.run([server["command"], *server["args"]], input=lines, capture_output=True, text=True, timeout=10)
        replies = [json.loads(line) for line in done.stdout.splitlines()]
        names += [f"mcp__{name}__" + re.sub("[^a-zA-Z0-9_-]", "_", tool["name"]) for tool in replies[1]["result"]["tools"]]
        servers.append({"name": name, "status": "failed" if "no_server" in SCENARIO else "connected"})
    return names, servers


def start_message():
    stream({"type": "message_start", "message": {"usage": {**USAGE, "output_tokens": 1}}})


def stop_message(reason):
    stream({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 4}})
    stream({"type": "message_stop"})


def call(index, name):
    block(index, {"type": "tool_use", "id": f"toolu_{index}", "name": name, "input": {}}, [
        {"type": "input_json_delta", "partial_json": '{"city": '},
        {"type": "input_json_delta", "partial_json": f'"{index}"}}'},
    ])


def stop_early(reason, tools):
    """The real CLI asks again by itself, and reports an error in the end."""
    for _ in range(2):
        start_message()
        block(0, {"type": "text", "text": ""}, [{"type": "text_delta", "text": "cut"}])
        if tools:
            call(1, tools[0])
        stop_message(reason)
    return fail("unknown", f"API Error: {reason}")


def answer(messages, tools):
    for reason in ("max_tokens", "refusal"):
        if reason in SCENARIO:
            return stop_early(reason, tools)
    if "unasked" in SCENARIO:
        result(result="/cost isn't available in this environment.")
        return 0
    start_message()
    if "repeats" in SCENARIO:
        block(0, {"type": "text", "text": ""}, [{"type": "text_delta", "text": "echo"}])
        start_message()
    content = messages[-1]["content"]
    results = [part for part in content if part["type"] == "tool_result"]
    index = 0
    if "thinking" in SCENARIO:
        shown = "Let me think." if "--thinking-display" in ARGS else ""
        block(index, {"type": "thinking"}, [
            {"type": "thinking_delta", "thinking": shown},
            {"type": "signature_delta", "signature": "signed"},
        ])
        index += 1
    if "tool" in SCENARIO and not results:
        if "broken_off" in SCENARIO:
            call(index, tools[0])
            out({"type": "assistant", "error": "server_error", "message": {"content": []}})
            start_message()
        for name in tools if "each" in SCENARIO else [tools[0], tools[0], "Bash"]:
            call(index, name)
            index += 1
        stop_message("tool_use")
        result(subtype="error_max_turns", is_error=True, num_turns=2)
        return 1
    if results:
        text = "results: " + ", ".join(part["content"][0]["text"] for part in results)
    else:
        text = " ".join(part["text"] for part in content if part["type"] == "text")
        images = sum(part["type"] == "image" for part in content)
        text = f"echo: {text} [ctx={len(messages)}]" + (f" [images={images}]" if images else "")
    if "silent" not in SCENARIO:
        block(index, {"type": "text", "text": ""}, [
            {"type": "text_delta", "text": text[:6]},
            {"type": "text_delta", "text": text[6:]},
        ])
    stop_message("end_turn")
    result(result=text)
    return 0


def main():
    if ARGS == ["--version"]:
        print("2.0.1 (Claude Code)" if "old_version" in SCENARIO else "2.1.316 (Claude Code)")
        return 0
    if ARGS[:2] == ["auth", "status"]:
        if "no_status" in SCENARIO:
            print("status: boom", file=sys.stderr)
            return 1
        source = "ANTHROPIC_API_KEY" if "api_key" in SCENARIO else "none"
        print(json.dumps({"loggedIn": "signed_out" not in SCENARIO, "authMethod": "claude.ai", "apiKeySource": source}))
        return 1 if "signed_out" in SCENARIO else 0
    if "no_thinking_flag" in SCENARIO and "--thinking-display" in ARGS:
        print("error: unknown option '--thinking-display'", file=sys.stderr)
        return 1
    if "crash" in SCENARIO:
        print("boom: bad token sk-ant-oat01-abcdefghijklmnop", file=sys.stderr)
        return 3
    config = option("--mcp-config")
    tools, servers = list_tools(config) if config else ([], [])
    if "own_tools" in SCENARIO:
        tools.append("Bash")
    init = {"type": "system", "subtype": "init", "tools": tools, "mcp_servers": servers}
    messages = []
    for line in sys.stdin:
        frame = json.loads(line)
        messages.append(frame["message"])
        if frame["type"] == "assistant":
            continue
        out(init)
        if frame.get("shouldQuery") is False:
            result(num_turns=1 if "old_history" in SCENARIO else 0)
            continue
        log({
            "args": ARGS,
            "env": dict(os.environ),
            "messages": messages,
            "system": open(option("--system-prompt-file")).read(),
        })
        if "hang" in SCENARIO:
            sys.stdin.read()
            block(0, {"type": "text"}, [{"type": "text_delta", "text": "tick"}])
            log({"hanging": os.getpid()})
            import time
            time.sleep(600)
        if "reject_thinking" in SCENARIO and '"thinking"' in json.dumps(messages):
            return fail("invalid_request", "messages.1.content.0: Invalid `signature` in `thinking` block")
        if "rate_limit" in SCENARIO:
            out({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": 4102444800}})
            return fail("rate_limit", "Limit reached")
        if "auth_failed" in SCENARIO:
            return fail("authentication_failed", "Bad token")
        if "too_long" in SCENARIO:
            return fail("invalid_request", "Prompt is too long")
        return answer(messages, tools)
    return 0


sys.exit(main())

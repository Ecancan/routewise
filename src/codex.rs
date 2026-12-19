//! OpenAI Codex subscription adapter: drives the installed `codex app-server`
//! over stdio JSON-RPC. The codex process owns every subscription secret.

use crate::{live_events, http::{Failure, Kind}};
use crate::{util, warn};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const LOG: &str = "routewise.codex_subscription";
const TURN_IDLE_TIMEOUT: f64 = 60.0;
const TURN_DEADLINE: f64 = 300.0;

fn not_found() -> Failure {
    Failure::runtime("Codex CLI not found (install with `pipx install openai-codex`).")
}

fn ensure_codex_available() -> Result<(), Failure> {
    util::which("codex").map(|_| ()).ok_or_else(not_found)
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    events: Receiver<Value>,
    usage: Value,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl Server {
    fn start() -> Result<Server, Failure> {
        let mut child = Command::new("codex")
            .args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| not_found())?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Failure::runtime("Codex stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Failure::runtime("Codex stdout unavailable"))?;
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        // stderr must be drained: an unread pipe fills up and blocks codex.
        let tail = Arc::new(Mutex::new(VecDeque::with_capacity(20)));
        if let Some(stderr) = stderr {
            let tail = Arc::clone(&tail);
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    let line = line.trim_end();
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(mut t) = tail.lock() {
                        if t.len() == 20 {
                            t.pop_front();
                        }
                        t.push_back(util::take_chars(line, 300));
                    }
                }
            });
        }
        let mut server = Server {
            child,
            stdin,
            events: rx,
            usage: json!({}),
            stderr_tail: tail,
        };
        server.send(&json!({"method": "initialized"}))?;
        Ok(server)
    }

    fn diagnostics(&mut self) -> String {
        let alive = match self.child.try_wait() {
            Ok(None) => "alive".to_string(),
            Ok(Some(s)) => format!(
                "exited rc={}",
                s.code().map(|c| c.to_string()).unwrap_or("None".into())
            ),
            Err(_) => "unknown".into(),
        };
        let tail: Vec<String> = self
            .stderr_tail
            .lock()
            .map(|t| t.iter().rev().take(5).rev().cloned().collect())
            .unwrap_or_default();
        let joined = if tail.is_empty() {
            "-".to_string()
        } else {
            tail.join(" | ")
        };
        format!("codex {}; stderr tail: {}", alive, joined)
    }

    fn send(&mut self, obj: &Value) -> Result<(), Failure> {
        let line = format!("{}\n", obj);
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| Failure::runtime(format!("Codex stdin broken: {}", e)))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        let rid = util::hex(&util::random_bytes(8));
        self.send(&json!({"id": rid, "method": method, "params": params}))?;
        loop {
            let recv = match self.events.recv_timeout(Duration::from_secs(30)) {
                Ok(v) => v,
                Err(_) => return Err(Failure::timeout(format!("{} timed out", method))),
            };
            if recv.get("id").and_then(Value::as_str) == Some(rid.as_str()) {
                if let Some(err) = recv.get("error") {
                    return Err(Failure::runtime(format!("RPC error {}: {}", method, err)));
                }
                return Ok(recv.get("result").cloned().unwrap_or_else(|| json!({})));
            }
        }
    }

    /// Run the turn until it completes or the model calls a dynamic tool.
    fn wait_turn(&mut self, sid: &str) -> Result<TurnResult, Failure> {
        let mut out = TurnResult {
            completed: None,
            tool_calls: Vec::new(),
            agent_text: String::new(),
        };
        let start = Instant::now();
        let drain = 0.5;
        let mut events = 0usize;
        let mut last_method = String::from("None");
        loop {
            let elapsed = start.elapsed().as_secs_f64();
            let remaining = TURN_DEADLINE - elapsed;
            let wait = if out.tool_calls.is_empty() {
                TURN_IDLE_TIMEOUT
            } else {
                drain
            };
            let recv = if remaining <= 0.0 {
                Err(RecvTimeoutError::Timeout)
            } else {
                self.events
                    .recv_timeout(Duration::from_secs_f64(wait.min(remaining)))
            };
            let recv = match recv {
                Ok(v) => v,
                Err(_) => {
                    if !out.tool_calls.is_empty() {
                        return Ok(out);
                    }
                    let elapsed = start.elapsed().as_secs_f64();
                    let why = if elapsed >= TURN_DEADLINE {
                        format!("turn deadline {:.0}s reached", TURN_DEADLINE)
                    } else {
                        format!("no event for {:.0}s", wait)
                    };
                    let detail = format!(
                        "{} after {:.1}s, {} events, last={}, agent_text={} chars; {}",
                        why,
                        elapsed,
                        events,
                        last_method,
                        util::char_len(&out.agent_text),
                        self.diagnostics()
                    );
                    warn!(LOG, "codex wait_turn timeout: {}", detail);
                    return Err(Failure::timeout(format!(
                        "Expected turn/completed but nothing arrived ({})",
                        detail
                    )));
                }
            };
            events += 1;
            let ev_method = recv
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("");
            live_events::codex(sid, ev_method, recv.get("params").cloned().unwrap_or_else(|| json!({})));
            let method = recv
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            last_method = if !method.is_empty() {
                method.clone()
            } else if recv.get("id").is_some() {
                "response".into()
            } else {
                "?".into()
            };
            let params = match recv.get("params") {
                Some(p) if util::truthy(p) => p.clone(),
                _ => json!({}),
            };
            match method.as_str() {
                "thread/tokenUsage/updated" => {
                    self.usage = params
                        .pointer("/tokenUsage/last")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                }
                "item/completed" => {
                    let item = util::get(&params, "item");
                    if util::get_str(item, "type") == Some("agentMessage") {
                        if let Some(text) = item
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                        {
                            out.agent_text = text.to_string();
                        }
                    }
                }
                "item/tool/call" if recv.get("id").is_some() => out.tool_calls.push(params),
                "turn/completed" => {
                    out.completed = Some(params);
                    return Ok(out);
                }
                _ => {}
            }
        }
    }

    fn initialize(&mut self) -> Result<Value, Failure> {
        self.request(
            "initialize",
            json!({"clientInfo": {"name": "routewise", "version": "0.3.0"},
                   "capabilities": {"experimentalApi": true}}),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            // SAFETY: kill(2) on our own child's pid with SIGTERM; the pid is valid
            // because the child has not been reaped yet (try_wait returned None).
            unsafe {
                libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(50))
                    }
                    _ => {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                }
            }
        }
    }
}

struct TurnResult {
    completed: Option<Value>,
    tool_calls: Vec<Value>,
    agent_text: String,
}

/// Return an OpenAI ChatCompletion dict for the request (buffered, never streamed).
pub fn complete(body: &Value, model: &str, sid: &str) -> Result<Value, Failure> {
    ensure_codex_available()?;
    let mut server = Server::start()?;
    server.initialize()?;
    let account = server.request("account/read", json!({"refreshToken": true}))?;
    let acc = util::get(&account, "account");
    if !util::truthy(acc) || util::get_str(acc, "type") != Some("chatgpt") {
        return Err(Failure::runtime("Not a ChatGPT subscription account"));
    }
    let thread = server.request(
        "thread/start",
        json!({
            "model": model,
            "modelProvider": "openai",
            "ephemeral": true,
            "approvalPolicy": "untrusted",
            "sandbox": "read-only",
            "config": {
                "features.shell_tool": false,
                "features.apply_patch_freeform": false,
                "web_search": "disabled",
                "mcp_servers": {}
            },
            "dynamicTools": tools_from_body(body),
            "baseInstructions": base_instructions(body),
        }),
    )?;
    let thread_id = thread
        .pointer("/thread/id")
        .cloned()
        .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'thread'"))?;
    let selected_model = thread
        .get("model")
        .cloned()
        .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'model'"))?;
    let (history, turn_input) = conversation_from_body(body)?;
    if !history.is_empty() {
        server.request(
            "thread/inject_items",
            json!({"threadId": thread_id, "items": history}),
        )?;
    }
    let turn = server.request(
        "turn/start",
        json!({
            "threadId": thread_id,
            "input": turn_input,
            "toolChoice": body.get("tool_choice").cloned().unwrap_or(json!("auto")),
            "maxTokens": util::get(body, "max_tokens"),
            "temperature": util::get(body, "temperature"),
            "topP": util::get(body, "top_p"),
        }),
    )?;
    let turn_id = turn
        .pointer("/turn/id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'turn'"))?
        .to_string();
    let result = server.wait_turn(sid)?;
    let (agent, tool_calls) = match &result.completed {
        None => {
            let agent = (!result.agent_text.is_empty())
                .then(|| json!({"type": "agentMessage", "text": result.agent_text}));
            let calls: Vec<Value> = result
                .tool_calls
                .iter()
                .map(tool_call_from_request)
                .collect();
            (agent, calls)
        }
        Some(completed) => {
            let t = util::get(completed, "turn");
            if util::get_str(t, "id") != Some(turn_id.as_str()) {
                return Err(Failure::runtime("Turn ID mismatch"));
            }
            if util::str_or(t, "status", "completed") != "completed" {
                let err = util::str_or(util::get(t, "error"), "message", "");
                return Err(Failure::runtime(format!(
                    "Codex turn failed: {}",
                    util::take_chars(err, 200)
                )));
            }
            let items: Vec<Value> = util::get(t, "items")
                .as_array()
                .cloned()
                .unwrap_or_default();
            let agent = items
                .iter()
                .find(|i| util::get_str(i, "type") == Some("agentMessage"))
                .cloned();
            let calls = items
                .into_iter()
                .filter(|i| {
                    util::get_str(i, "type") == Some("toolCall")
                        && util::get_str(i, "toolCallType") == Some("function")
                })
                .collect();
            (agent, calls)
        }
    };
    if agent.is_none() && tool_calls.is_empty() {
        return Err(Failure::runtime("Codex turn produced no assistant output"));
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    if let Some(agent) = &agent {
        message.insert("content".into(), json!(util::str_or(agent, "text", "")));
    }
    if !tool_calls.is_empty() {
        let calls: Vec<Value> = tool_calls
            .iter()
            .filter(|item| util::truthy(util::get(item, "function")))
            .map(|item| {
                let func = util::get(item, "function");
                json!({
                    "id": util::str_or(item, "callId", ""),
                    "type": "function",
                    "function": {
                        "name": util::get(func, "name"),
                        "arguments": arguments_json(func.get("arguments").unwrap_or(&json!({}))),
                    }
                })
            })
            .collect();
        message.insert("tool_calls".into(), Value::Array(calls));
    }
    let usage = if util::truthy(&server.usage) {
        server.usage.clone()
    } else {
        result
            .completed
            .as_ref()
            .and_then(|c| c.pointer("/turn/tokenUsage").cloned())
            .unwrap_or_else(|| json!({}))
    };
    let inp = util::num(util::get(&usage, "inputTokens")).unwrap_or(0.0) as i64;
    let outp = util::num(util::get(&usage, "outputTokens")).unwrap_or(0.0) as i64;
    Ok(json!({
        "id": format!("chatcmpl-{}", util::take_chars(&turn_id, 28)),
        "object": "chat.completion",
        "created": util::now_i(),
        "model": selected_model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": if tool_calls.is_empty() { "stop" } else { "tool_calls" },
        }],
        "usage": {"prompt_tokens": inp, "completion_tokens": outp, "total_tokens": inp + outp},
    }))
}

fn tools_from_body(body: &Value) -> Value {
    let Some(tools) = body
        .get("tools")
        .and_then(Value::as_array)
        .filter(|t| !t.is_empty())
    else {
        return json!([]);
    };
    Value::Array(
        tools
            .iter()
            .map(|tool| {
                let func = util::get(tool, "function");
                let params = match func.get("parameters") {
                    Some(p) if util::truthy(p) => p.clone(),
                    _ => json!({"type": "object", "properties": {}}),
                };
                json!({
                    "type": "function",
                    "name": util::get(func, "name"),
                    "description": util::get_str(func, "description").filter(|d| !d.is_empty()).unwrap_or(""),
                    "inputSchema": params,
                })
            })
            .collect(),
    )
}

pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn role(m: &Value) -> &str {
    util::str_or(m, "role", "")
}

/// Codex's own sandbox is read-only with its shell disabled because it only acts as the model here.
/// Without this note the model reads `sandbox_mode: read-only` from its environment context and
/// wrongly refuses to use the client's tools, which run on the client with the client's permissions.
const CLIENT_TOOLS_NOTE: &str = "Execution note: the read-only sandbox and disabled shell in your environment context apply only to Codex's own built-in tools, which are not used here. The tools provided in this request are executed by the client application on its own machine with the user's permissions; they are not limited by that sandbox. Use them for file edits, commands and SSH as the task requires, and judge their limits only from their actual results.";

fn base_instructions(body: &Value) -> String {
    let sys = system_messages_from_body(body);
    if tools_from_body(body).as_array().map_or(true, |a| a.is_empty()) {
        return sys;
    }
    if sys.is_empty() {
        CLIENT_TOOLS_NOTE.to_string()
    } else {
        format!("{}\n\n{}", sys, CLIENT_TOOLS_NOTE)
    }
}

fn system_messages_from_body(body: &Value) -> String {
    util::get(body, "messages")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| matches!(role(m), "system" | "developer"))
        .map(|m| content_text(util::get(m, "content")))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn image_url(part: &Value) -> String {
    if util::get_str(part, "type") != Some("image_url") {
        return String::new();
    }
    match util::get(part, "image_url") {
        Value::Object(o) => o
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

// Keep the same block order for turn/start and history replay.
fn ordered_user_blocks(content: &Value, history: bool) -> Vec<Value> {
    let parts = content.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(content));
    parts.iter().filter_map(|part| {
        if part["type"] == "image_url" {
            let url = image_url(part);
            if url.is_empty() { return None; }
            return Some(if history {
                json!({"type":"input_image", "image_url":url})
            } else {
                json!({"type":"image", "url":url})
            });
        }
        let text = part.as_str().or_else(|| part["text"].as_str())?;
        if text.is_empty() { return None; }
        Some(if history {
            json!({"type":"input_text", "text":text})
        } else {
            json!({"type":"text", "text":text, "text_elements":[]})
        })
    }).collect()
}

fn user_input(content: &Value) -> Vec<Value> {
    ordered_user_blocks(content, false)
}

fn message_item(role: &str, content: &Value) -> Option<Value> {
    let parts = if role == "user" {
        ordered_user_blocks(content, true)
    } else {
        let text = content_text(content);
        if text.is_empty() { return None; }
        let kind = if role == "assistant" { "output_text" } else { "input_text" };
        vec![json!({"type": kind, "text": text})]
    };
    (!parts.is_empty()).then(|| json!({"type": "message", "role": role, "content": parts}))
}

/// Chat Completions history -> Responses API items, patching orphan calls/outputs.
fn history_items(messages: &[Value]) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    fn close(items: &mut Vec<Value>, pending: &mut Vec<String>) {
        for id in pending.drain(..) {
            items.push(json!({"type": "function_call_output", "call_id": id, "output": "[no result recorded]"}));
        }
    }
    for msg in messages {
        let r = role(msg);
        if r == "tool" || r == "function" {
            let call_id = util::get(msg, "tool_call_id")
                .as_str()
                .unwrap_or("")
                .to_string();
            let text = content_text(util::get(msg, "content"));
            if let Some(pos) = pending.iter().position(|p| *p == call_id) {
                pending.remove(pos);
                items.push(
                    json!({"type": "function_call_output", "call_id": call_id, "output": text}),
                );
            } else if let Some(item) =
                message_item("user", &json!(format!("[earlier tool result]\n{}", text)))
            {
                items.push(item);
            }
            continue;
        }
        close(&mut items, &mut pending);
        if let Some(item) = message_item(r, util::get(msg, "content")) {
            items.push(item);
        }
        if r == "assistant" {
            for call in util::get(msg, "tool_calls")
                .as_array()
                .into_iter()
                .flatten()
            {
                let func = util::get(call, "function");
                let call_id = util::get_str(call, "id")
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{}", items.len()));
                items.push(json!({
                    "type": "function_call",
                    "call_id": call_id,
                    "name": util::get_str(func, "name").filter(|s| !s.is_empty()).unwrap_or("unknown"),
                    "arguments": arguments_json(util::get(func, "arguments")),
                }));
                pending.push(call_id);
            }
        }
    }
    close(&mut items, &mut pending);
    items
}

/// (history items, turn input). A trailing user message starts the turn.
fn conversation_from_body(body: &Value) -> Result<(Vec<Value>, Vec<Value>), Failure> {
    let messages: Vec<Value> = util::get(body, "messages")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| !matches!(role(m), "system" | "developer"))
        .cloned()
        .collect();
    let Some(last) = messages.last() else {
        return Err(Failure::value("No user message in body"));
    };
    if role(last) == "user" {
        let input = user_input(util::get(last, "content"));
        if !input.is_empty() {
            return Ok((history_items(&messages[..messages.len() - 1]), input));
        }
    }
    Ok((history_items(&messages), Vec::new()))
}

fn tool_call_from_request(params: &Value) -> Value {
    json!({
        "type": "toolCall",
        "toolCallType": "function",
        "callId": util::str_or(params, "callId", ""),
        "function": {"name": util::get(params, "tool"), "arguments": params.get("arguments").cloned().unwrap_or(json!({}))},
    })
}

fn arguments_json(arguments: &Value) -> String {
    match arguments {
        Value::String(s) => s.clone(),
        Value::Null => "{}".into(),
        other => util::py_dumps(other, true, false),
    }
}

/// slug -> model info for the signed-in account (`model/list` over app-server).
pub fn fetch_catalog(fallback: &str) -> Result<Map<String, Value>, Failure> {
    ensure_codex_available()?;
    let rows = {
        let mut server = Server::start()?;
        server.initialize()?;
        server.request("model/list", json!({}))?
    };
    let mut models = Map::new();
    for row in util::get(&rows, "data").as_array().into_iter().flatten() {
        let slug = util::get_str(row, "model")
            .filter(|s| !s.is_empty())
            .or_else(|| util::get_str(row, "id"))
            .unwrap_or("");
        if !slug.is_empty() && !slug.contains(':') && !util::truthy(util::get(row, "hidden")) {
            let desc = util::get_str(row, "description")
                .filter(|s| !s.is_empty())
                .or_else(|| util::get_str(row, "displayName"))
                .unwrap_or("");
            models.insert(slug.into(), json!({"description": desc}));
        }
    }
    if models.is_empty() {
        models.insert(
            fallback.into(),
            json!({"description": "Configured fallback; live catalog unavailable"}),
        );
    }
    Ok(models)
}

/// Codex plan windows via `account/rateLimits/read`. Read-only; fail-open.
pub fn fetch_rate_limits() -> Option<Value> {
    ensure_codex_available().ok()?;
    let data = {
        let mut server = Server::start().ok()?;
        server.initialize().ok()?;
        server.request("account/rateLimits/read", json!({})).ok()?
    };
    let limits = util::get(&data, "rateLimits");
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let win = util::get(limits, key);
        let Some(used) = util::num(util::get(win, "usedPercent")) else {
            continue;
        };
        let mins = util::num(util::get(win, "windowDurationMins")).unwrap_or(0.0) as i64;
        let label = match mins {
            300 => "Codex 5h".to_string(),
            10080 => "Codex weekly".to_string(),
            m => format!("Codex {}m", m),
        };
        windows.push(
            json!({"label": label, "used_percent": used, "reset_at": util::get(win, "resetsAt")}),
        );
    }
    (!windows.is_empty()).then(|| Value::Array(windows))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ordered_user_images() {
        let input = json!([{"type":"text","text":"a"}, {"type":"image_url","image_url":{"url":"u"}},
                           {"type":"text","text":"b"}]);
        assert_eq!(user_input(&input), vec![json!({"type":"text","text":"a","text_elements":[]}),
            json!({"type":"image","url":"u"}), json!({"type":"text","text":"b","text_elements":[]})]);
        assert_eq!(message_item("user", &input).unwrap()["content"], json!([
            {"type":"input_text","text":"a"}, {"type":"input_image","image_url":"u"},
            {"type":"input_text","text":"b"}]));
    }

    #[test]
    fn client_tools_note_only_with_tools() {
        let plain = serde_json::json!({"messages":[{"role":"system","content":"S"}]});
        assert_eq!(super::base_instructions(&plain), "S");
        let tooled = serde_json::json!({"messages":[{"role":"system","content":"S"}],
            "tools":[{"type":"function","function":{"name":"terminal","parameters":{"type":"object"}}}]});
        let out = super::base_instructions(&tooled);
        assert!(out.starts_with("S\n\n") && out.contains("executed by the client"), "{out}");
    }

    use super::*;

    #[test]
    fn history_patches_orphans() {
        let body = json!({"messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "function": {"name": "f", "arguments": "{}"}}]},
            {"role": "user", "content": "next"}
        ]});
        let (history, input) = conversation_from_body(&body).unwrap();
        assert_eq!(input[0]["text"], "next");
        assert_eq!(history.len(), 3);
        assert_eq!(history[2]["type"], "function_call_output");
        assert_eq!(system_messages_from_body(&body), "sys");
    }
}

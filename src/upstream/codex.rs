//! OpenAI Codex subscription adapter: drives the installed `codex app-server`
//! over stdio JSON-RPC. The codex process owns every subscription secret.

use crate::{persistence::live_events, upstream::http::{Failure, Kind}};
use crate::{{util, warn}};
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const LOG: &str = "routewise.codex_subscription";
const PRE_OUTPUT: &str = "CodexConnectionLostBeforeOutput";

fn transport_error(error: &Value) -> bool {
    let info = &error["codexErrorInfo"];
    ["responseStreamConnectionFailed", "responseStreamDisconnected"]
        .iter().any(|key| info[*key].is_object() && info[*key]["httpStatusCode"].is_null())
}

fn disconnected() -> Failure {
    Failure::new(PRE_OUTPUT, Kind::Connection, "Codex connection closed before output")
}
const TURN_DEADLINE: f64 = 300.0;

fn not_found() -> Failure {
    Failure::runtime("Codex CLI not found (install with `pipx install openai-codex`).")
}

fn ensure_codex_available() -> Result<(), Failure> {
    util::which("codex").map(|_| ()).ok_or_else(not_found)
}

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    events: Receiver<Value>,
    pre_ack: std::collections::VecDeque<Value>,
    usage: Value,
}

impl Server {
    fn start() -> Result<Server, Failure> {
        let mut child = Command::new("codex")
            .args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { let _ = tx.send(Value::Null); break; };
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                if tx.send(serde_json::from_str::<Value>(line).unwrap_or(Value::Null)).is_err() {
                    break;
                }
            }
        });
        let mut server = Server {
            child,
            stdin: Some(stdin),
            events: rx,
            pre_ack: Default::default(),
            usage: json!({}),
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
        format!("codex {}", alive)
    }

    fn send(&mut self, obj: &Value) -> Result<(), Failure> {
        let line = format!("{}\n", obj);
        let stdin = self.stdin.as_mut().ok_or_else(|| Failure::runtime("Codex stdin closed"))?;
        stdin.write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| Failure::runtime(format!("Codex stdin broken: {}", e)))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.request_inner(method, params, None)
    }

    fn request_inner(&mut self, method: &str, params: Value, mut clock: Option<&mut crate::upstream::inference::Clock>) -> Result<Value, Failure> {
        let rid = util::hex(&util::random_bytes(8));
        self.send(&json!({"id": rid, "method": method, "params": params}))?;
        loop {
            let remaining = clock.as_deref().map(|c| c.deadline().saturating_duration_since(Instant::now())).unwrap_or(Duration::from_secs(30));
            let recv = match if remaining.is_zero() { Err(RecvTimeoutError::Timeout) } else { self.events.recv_timeout(remaining) } {
                Ok(v) => v,
                Err(RecvTimeoutError::Disconnected) if self.pre_ack.iter().any(|event| {
                    (event["method"] == "error" && !transport_error(&event["params"]["error"]))
                        || matches!(event["method"].as_str(), Some("thread/tokenUsage/updated" | "turn/completed"))
                        || event["method"].as_str().is_some_and(|m| m.starts_with("item/"))
                }) => return Err(crate::upstream::inference::network()),
                Err(RecvTimeoutError::Disconnected) => return Err(disconnected()),
                Err(RecvTimeoutError::Timeout) => return Err(clock.as_deref().map(|c| c.failure()).unwrap_or_else(|| Failure::timeout(format!("{} timed out", method)))),
            };
            if recv.get("id").and_then(Value::as_str) == Some(rid.as_str()) {
                if let Some(err) = recv.get("error") {
                    return Err(Failure::runtime(format!("RPC error {}: {}", method, err)));
                }
                return Ok(recv.get("result").cloned().unwrap_or_else(|| json!({})));
            }
            if method == "turn/start" && recv.get("method").is_some() {
                if let Some(c) = clock.as_deref_mut() {
                    if codex_progress(recv["method"].as_str().unwrap_or(""), &recv["params"]) { c.mark(); }
                }
                self.pre_ack.push_back(recv);
            }
        }
    }

    /// Run the turn until it completes or the model calls a dynamic tool.
    fn wait_turn(&mut self, sid: &str, turn_id: &str, mut clock: Option<crate::upstream::inference::Clock>) -> Result<TurnResult, Failure> {
        let mut out = TurnResult {
            completed: None,
            tool_calls: Vec::new(),
            answer: Answer::default(),
            saw_text: false,
            saw_possible_execution: false,
        };
        let cfg = if clock.is_none() { crate::routing::router::read_config(None)? } else { Value::Null };
        let seconds = |key: &str, default| cfg[key].as_u64().filter(|n| (1..=300).contains(n)).unwrap_or(default) as f64;
        let first = seconds("codex_first_seconds", 180);
        let idle = seconds("codex_idle_seconds", 90);
        let start = Instant::now();
        let mut progress: Option<f64> = None;
        let mut retry_safe = true;
        let mut events = 0usize;
        let mut last_method = String::from("None");
        loop {
            let elapsed = start.elapsed().as_secs_f64();
            let remaining = if clock.is_some() { f64::INFINITY } else { TURN_DEADLINE - elapsed };
            let wait = if !out.tool_calls.is_empty() {
                0.5
            } else if let Some(c) = clock {
                c.deadline().saturating_duration_since(Instant::now()).as_secs_f64()
            } else if let Some(at) = progress {
                idle - (elapsed - at)
            } else {
                first - elapsed
            };
            let recv = if remaining <= 0.0 || wait <= 0.0 {
                Err(RecvTimeoutError::Timeout)
            } else if let Some(event) = self.pre_ack.pop_front() {
                Ok(event)
            } else {
                self.events
                    .recv_timeout(Duration::from_secs_f64(wait.min(remaining)))
            };
            let recv = match recv {
                Ok(v) => v,
                Err(reason) => {
                    if !out.tool_calls.is_empty() {
                        return Ok(out);
                    }
                    let elapsed = start.elapsed().as_secs_f64();
                    if reason == RecvTimeoutError::Disconnected {
                        return Err(if retry_safe && progress.is_none() && !has_counts(&self.usage) {
                            disconnected()
                        } else {
                            crate::upstream::inference::network()
                        });
                    }
                    if let Some(c) = clock {
                        let failure = c.failure();
                        warn!(LOG, "codex wait_turn timeout: {}", failure.safe.as_ref().map(|(_, d)| d.as_str()).unwrap_or("timeout"));
                        return Err(failure);
                    }
                    let why = if elapsed >= TURN_DEADLINE {
                        format!("turn deadline {:.0}s reached", TURN_DEADLINE)
                    } else {
                        match progress {
                            None => format!("first output timeout {first}s"),
                            Some(_) => format!("stream idle timeout {idle}s"),
                        }
                    };
                    let detail = format!(
                        "{} after {:.1}s, {} events, last={}, agent_text={} chars; {}",
                        why,
                        elapsed,
                        events,
                        last_method,
                        util::char_len(&out.answer.text),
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
            if params["turnId"].as_str().is_some_and(|id| id != turn_id) {
                continue;
            }
            out.observe(&recv);
            // Metadata is not output and must not extend either timer.
            if codex_progress(&method, &params) {
                progress = Some(start.elapsed().as_secs_f64());
                if let Some(c) = &mut clock { c.mark(); }
            }
            if (method == "error" && !transport_error(&params["error"]))
                || method == "item/tool/call" || method == "thread/tokenUsage/updated"
                || (method.starts_with("item/") && !matches!(params["item"]["type"].as_str(), Some("userMessage" | "reasoning" | "agentMessage"))) {
                retry_safe = false;
            }
            match method.as_str() {
                "thread/tokenUsage/updated" => {
                    if let Some(usage) = params.get("tokenUsage").filter(|v| has_counts(v) || has_counts(&v["total"]) || has_counts(&v["last"])) {
                        self.usage = usage.clone();
                    }
                }
                "item/started" => live_events::codex(sid, &method, params),
                "item/completed" => {
                    if params["turnId"] == turn_id {
                        out.answer.image(&params["item"]);
                    }
                    out.answer.consider(&params["item"]);
                    live_events::codex(sid, &method, params);
                }
                "item/tool/call" if recv.get("id").is_some() => out.tool_calls.push(params),
                "turn/completed" => {
                    let turn = &params["turn"];
                    if retry_safe && progress.is_none() && turn["id"] == turn_id
                        && turn["status"] == "failed" && transport_error(&turn["error"])
                        && turn["tokenUsage"].is_null()
                        && turn["items"].as_array().is_some_and(|items| items.iter().all(|item| {
                            matches!(item["type"].as_str(), Some("userMessage" | "reasoning"))
                        }))
                    {
                        return Err(disconnected());
                    }
                    out.completed = Some(params);
                    return Ok(out);
                }
                _ => {}
            }
        }
    }

    // Single-use app-server: an empty terminal notification is not EOF.
    // Close input and drain buffered notifications before allowing failover.
    fn close_empty_turn(&mut self, turn_id: &str, out: &mut TurnResult) -> bool {
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let event = self.pre_ack.pop_front().map(Ok)
                .unwrap_or_else(|| self.events.recv_timeout(until.saturating_duration_since(Instant::now())));
            match event {
                Ok(event) if Instant::now() < until => {
                    if event["params"]["turnId"].as_str().is_some_and(|id| id != turn_id) {
                        continue;
                    }
                    out.observe(&event);
                    if event["method"] == "item/completed" {
                        out.answer.consider(&event["params"]["item"]);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
                _ => return false,
            }
        }
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(5)),
                _ => return false,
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

fn codex_progress(method: &str, params: &Value) -> bool {
    let text = match method {
        "item/agentMessage/delta" => params["delta"].as_str(),
        "item/completed" if params["item"]["type"] == "agentMessage" => params["item"]["text"].as_str(),
        "item/tool/call" => return true,
        _ => None,
    };
    text.is_some_and(|s| !s.is_empty())
}

struct TurnResult {
    completed: Option<Value>,
    tool_calls: Vec<Value>,
    answer: Answer,
    saw_text: bool,
    saw_possible_execution: bool,
}

impl TurnResult {
    fn observe(&mut self, recv: &Value) {
        let method = recv["method"].as_str().unwrap_or_default();
        let params = &recv["params"];
        let item = &params["item"];
        self.saw_text |= (method == "item/agentMessage/delta" && nonempty_text(&params["delta"]))
            || (matches!(method, "item/started" | "item/completed")
                && item["type"] == "agentMessage" && nonempty_text(&item["text"]));
        self.saw_possible_execution |= !recv.is_object()
            || (recv.get("id").is_some() && !method.is_empty())
            || (matches!(method, "item/started" | "item/completed") && !nonexecuting_item(item))
            || (method.starts_with("item/") && !matches!(method, "item/started" | "item/completed" | "item/agentMessage/delta")
                && !method.starts_with("item/reasoning/"))
            || method.starts_with("hook/")
            || method == "rawResponseItem/completed"
            || method == "error";
    }
}

fn nonempty_text(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

fn nonexecuting_item(item: &Value) -> bool {
    matches!(item["type"].as_str(), Some("userMessage" | "reasoning" | "agentMessage"))
}

/// The same answer can arrive in item/completed and again in turn/completed.
/// Older servers omit phase; never let those messages override an explicit final.
#[derive(Default)]
struct Answer {
    png: Option<String>,
    text: String,
    explicit: bool,
}

impl Answer {
    fn image(&mut self, item: &Value) {
        if item["type"] == "imageGeneration" && item["status"] == "completed" {
            if let Some(path) = item["savedPath"].as_str() {
                self.png = Some(path.to_owned());
            }
        }
    }

    fn consider(&mut self, item: &Value) {
        if item["type"] != "agentMessage" {
            return;
        }
        let explicit = item["phase"] == "final_answer";
        if !explicit && (self.explicit || !item["phase"].is_null()) {
            return;
        }
        if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
            self.text = text.to_owned();
            self.explicit = explicit;
        }
    }
}

fn has_counts(u: &Value) -> bool {
    ["inputTokens", "outputTokens", "cachedInputTokens", "cacheWriteInputTokens", "totalTokens"]
        .iter().any(|k| u[*k].as_i64().is_some_and(|n| n >= 0))
}

/// A fresh ephemeral thread per attempt: total covers all its model calls.
/// Never add repeated snapshots or fill a cumulative count from a single call.
fn turn_usage(update: &Value, completed: &Value) -> Value {
    let mut usage = normalize(&[completed, &completed["total"], update, &update["total"]]);
    if let Some(last) = [&completed["last"], &update["last"]].into_iter().find(|v| has_counts(v)) {
        let step = normalize(&[last]);
        if !usage.as_object().unwrap().values().any(Value::is_number) {
            usage = step.clone();
            usage["_last_only"] = json!(true);
        }
        usage["_last_step"] = step;
    }
    usage
}

fn normalize(sources: &[&Value]) -> Value {
    let n = |key: &str| sources.iter().find_map(|u| u[key].as_i64().filter(|n| *n >= 0));
    let prompt = n("inputTokens");
    let read = n("cachedInputTokens");
    let output = n("outputTokens");
    // Reads are part of inputTokens, reasoning is part of outputTokens.
    let input = prompt.and_then(|p| p.checked_sub(read?)).filter(|n| *n >= 0);
    json!({
        "input_tokens": input, "cache_read_tokens": read, "cache_write_tokens": n("cacheWriteInputTokens"),
        "prompt_tokens": prompt, "completion_tokens": output,
        "raw_total_tokens": n("totalTokens"),
        "total_tokens": n("totalTokens").or_else(|| prompt?.checked_add(output?)),
    })
}

/// Return an OpenAI ChatCompletion dict for the request (buffered, never streamed).
pub fn complete(body: &Value, model: &str, sid: &str) -> Result<Value, Failure> {
    complete_inner(body, model, sid, false, None)
}

pub fn complete_exact(body: &Value, model: &str, sid: &str) -> Result<Value, Failure> {
    complete_inner(body, model, sid, true, None)
}

pub fn complete_inference(body: &Value, model: &str, sid: &str, exact: bool, seconds: u64) -> Result<Value, Failure> {
    complete_inner(body, model, sid, exact, Some(seconds))
}

fn complete_inner(body: &Value, model: &str, sid: &str, exact: bool, seconds: Option<u64>) -> Result<Value, Failure> {
    match attempt(body, model, sid, exact, seconds) {
        Err(e) if e.type_name == PRE_OUTPUT => {
            warn!(LOG, "Codex disconnected before output; retrying once");
            attempt(body, model, sid, exact, seconds)
        }
        result => result,
    }
}

fn attempt(body: &Value, model: &str, sid: &str, exact: bool, seconds: Option<u64>) -> Result<Value, Failure> {
    ensure_codex_available()?;
    let mut server = Server::start()?;
    server.initialize()?;
    let account = server.request("account/read", json!({"refreshToken": true}))?;
    let acc = util::get(&account, "account");
    if !util::truthy(acc) || util::get_str(acc, "type") != Some("chatgpt") {
        return Err(Failure::runtime("Not a ChatGPT subscription account"));
    }
    let tools = tools_from_body(body);
    let mut config = json!({
        "features.shell_tool": false,
        "features.apply_patch_freeform": false,
        "web_search": "disabled",
        "mcp_servers": {}
    });
    if tools.as_array().is_some_and(|tools| !tools.is_empty()) {
        // This transport replays client tool results as direct function calls in a
        // fresh ephemeral thread. A suspended Code Mode exec cannot be resumed by
        // that history format. Enforce the transport contract for every model,
        // including newly advertised models; a per-model allowlist is incomplete.
        config["features.code_mode"] = json!({
            "enabled": false,
            "direct_only_tool_namespaces": ["functions"]
        });
    }
    let thread = server.request(
        "thread/start",
        json!({
            "model": model,
            "modelProvider": "openai",
            "ephemeral": true,
            "approvalPolicy": "untrusted",
            "sandbox": "read-only",
            "config": config,
            "dynamicTools": tools,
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
    if exact && (selected_model.as_str() != Some(model) || thread["modelProvider"].as_str().is_some_and(|p| p != "openai")) {
        return Err(Failure::runtime("Codex did not accept the exact model and provider"));
    }
    let (history, turn_input) = conversation_from_body(body)?;
    if !history.is_empty() {
        server.request(
            "thread/inject_items",
            json!({"threadId": thread_id, "items": history}),
        )?;
    }
    let mut clock = seconds.map(crate::upstream::inference::Clock::new);
    let turn = server.request_inner(
        "turn/start",
        json!({
            "threadId": thread_id,
            "input": turn_input,
            "toolChoice": body.get("tool_choice").cloned().unwrap_or(json!("auto")),
            "maxTokens": util::get(body, "max_tokens"),
            "temperature": util::get(body, "temperature"),
            "topP": util::get(body, "top_p"),
        }),
        clock.as_mut(),
    ).map_err(|mut f| {
        f.actual_model = selected_model.as_str().map(str::to_owned);
        if let Some(usage) = server.pre_ack.iter().rev().find_map(|v| {
            (v["method"] == "thread/tokenUsage/updated").then(|| v.pointer("/params/tokenUsage")).flatten()
        }) {
            f = f.with_usage(turn_usage(usage, &Value::Null));
        }
        if let Some(("timeout", detail)) = &f.safe { warn!(LOG, "codex wait_turn timeout: {}", detail); }
        f
    })?;
    let turn_id = turn
        .pointer("/turn/id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'turn'"))?;
    // Use the acknowledged start: turn/started can arrive before the RPC response.
    live_events::codex(sid, "turn_start", json!({}));
    let reply = finish_turn(&mut server, sid, turn_id, thread_id.as_str().unwrap_or_default(), selected_model.clone(), clock)
        .map_err(|mut f| { f.actual_model = selected_model.as_str().map(str::to_owned); f });
    live_events::codex(sid, if reply.is_ok() { "done" } else { "error" }, json!({}));
    reply
}

fn finish_turn(
    server: &mut Server,
    sid: &str,
    turn_id: &str,
    thread_id: &str,
    selected_model: Value,
    clock: Option<crate::upstream::inference::Clock>,
) -> Result<Value, Failure> {
    let mut result = server.wait_turn(sid, turn_id, clock)
        .map_err(|e| e.with_usage(turn_usage(&server.usage, &Value::Null)))?;
    let completed = result.completed.as_ref().unwrap_or(&Value::Null);
    if result.completed.is_some() && completed["turn"]["id"] != turn_id {
        return Err(Failure::runtime("Turn ID mismatch")
            .with_usage(turn_usage(&server.usage, &Value::Null)));
    }
    let usage = turn_usage(&server.usage, &completed["turn"]["tokenUsage"]);
    let tool_calls: Vec<Value> = match &result.completed {
        None => result.tool_calls.iter().map(tool_call_from_request).collect(),
        Some(completed) => {
            let t = util::get(completed, "turn");
            if util::str_or(t, "status", "completed") != "completed" {
                let err = util::str_or(util::get(t, "error"), "message", "");
                return Err(Failure::runtime(format!(
                    "Codex turn failed: {}",
                    util::take_chars(err, 200)
                )).with_usage(usage));
            }
            let mut calls = Vec::new();
            for item in t["items"].as_array().into_iter().flatten() {
                result.saw_possible_execution |= !nonexecuting_item(item);
                result.saw_text |= item["type"] == "agentMessage" && nonempty_text(&item["text"]);
                result.answer.image(item);
                result.answer.consider(item);
                if item["type"] == "toolCall" && item["toolCallType"] == "function" {
                    calls.push(item.clone());
                }
            }
            calls
        }
    };
    if result.completed.is_some() && tool_calls.is_empty() {
        if let Some(path) = result.answer.png.as_deref() {
            let home = std::env::var_os("CODEX_HOME").map(std::path::PathBuf::from)
                .unwrap_or_else(|| crate::persistence::paths::home().join(".codex"));
            if crate::api::client_progress::attach_png(|| generated_png(&home, thread_id, path)) {
                result.answer.text = result.answer.text.replace(&format!("MEDIA:{path}"), "").replace(path, "");
                result.answer.text.push_str("\n[routewise:png]");
            }
        }
    }
    if result.answer.text.is_empty() && tool_calls.is_empty() {
        let turn = &completed["turn"];
        let clean = turn["status"] == "completed" && turn["items"].is_array()
            && server.close_empty_turn(turn_id, &mut result);
        if !clean || result.saw_possible_execution || result.answer.text.is_empty() {
            let kind = if !clean || result.saw_possible_execution {
                Kind::WorkerOutcomeUnknown
            } else if !result.saw_text {
                Kind::CodexEmptyCompletion
            } else {
                Kind::Other
            };
            return Err(Failure::new("RuntimeError", kind, "Codex turn produced no assistant output").with_usage(usage));
        }
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    if !result.answer.text.is_empty() {
        message.insert("content".into(), Value::String(result.answer.text));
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

    Ok(json!({
        "id": format!("chatcmpl-{}", util::take_chars(turn_id, 28)),
        "object": "chat.completion",
        "created": util::now_i(),
        "model": selected_model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": if tool_calls.is_empty() { "stop" } else { "tool_calls" },
        }],
        "usage": usage,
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

// Only a completed native event in this fresh thread can nominate an output.
// Pin the file now; never resolve assistant text or client-supplied paths.
fn generated_png(home: &std::path::Path, thread: &str, saved: &str) -> Option<std::fs::File> {
    use std::{fs, path::Path};
    if thread.is_empty() || !thread.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') { return None; }
    let dir = home.join("generated_images").join(thread);
    let path = Path::new(saved);
    if !path.is_absolute() || path.parent()? != dir || path.extension()? != "png"
        || dir.canonicalize().ok()? != home.canonicalize().ok()?.join("generated_images").join(thread) { return None; }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    if !path.symlink_metadata().ok()?.is_file() { return None; }
    let f = options.open(path).ok()?;
    let meta = f.metadata().ok()?;
    (meta.is_file() && (8..=10 * 1024 * 1024).contains(&meta.len())).then_some(f)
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
    fn only_final_or_legacy_agent_messages_can_supply_the_answer() {
        let mut answer = Answer::default();
        for phase in ["commentary", "unknown"] {
            answer.consider(&json!({"type":"agentMessage", "phase":phase, "text":"private"}));
        }
        answer.consider(&json!({"type":"reasoning", "text":"private"}));
        assert!(answer.text.is_empty());
        let legacy = json!({"type":"agentMessage", "text":"legacy"});
        answer.consider(&legacy);
        assert_eq!(answer.text, "legacy");
        answer.consider(&json!({"type":"agentMessage", "phase":"final_answer", "text":"final"}));
        answer.consider(&legacy);
        assert_eq!(answer.text, "final");
    }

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
    fn usage_preserves_zero_and_unknown_without_mixing_scopes() {
        let partial = turn_usage(&json!({"last":{"inputTokens":7,"outputTokens":0}}), &Value::Null);
        assert_eq!(partial["prompt_tokens"], 7);
        assert_eq!(partial["completion_tokens"], 0);
        assert_eq!(partial["total_tokens"], 7);
        assert!(partial["input_tokens"].is_null() && partial["cache_read_tokens"].is_null());
        let usage = turn_usage(&json!({"last":{"outputTokens":8},"total":{"inputTokens":5}}),
            &json!({"cachedInputTokens":0}));
        assert_eq!(usage["input_tokens"], 5);
        assert_eq!(usage["cache_read_tokens"], 0);
        assert!(usage["completion_tokens"].is_null() && usage["total_tokens"].is_null());
        let empty = turn_usage(&Value::Null, &Value::Null);
        assert!(empty.as_object().unwrap().values().all(Value::is_null));
    }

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

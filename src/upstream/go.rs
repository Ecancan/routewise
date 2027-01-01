//! OpenCode Go subscription transport, independent of Hermes.
//! Never uses the pay-as-you-go endpoint or another provider's credential.

use crate::upstream::http::{Failure, Kind, Request};
use crate::{
    persistence::paths,
    upstream::proc,
    {util},
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const USAGE_URL: &str = "https://opencode.ai/inference/go/v1/usage";
pub const COMPLETIONS_URL: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";
const TIMEOUT: f64 = 30.0;
const BAD_TTL: f64 = 3600.0;

fn go_err(message: impl Into<String>, status: Option<u16>) -> Failure {
    Failure::new("GoSubscriptionError", Kind::Other, message).with_status(status)
}

fn request(url: &str, key: &str, body: Option<&Value>) -> Result<Value, Failure> {
    #[cfg(test)]
    if let Some(result) = fixture::respond(url, key) {
        return result;
    }
    if url != USAGE_URL && url != COMPLETIONS_URL {
        return Err(go_err("Unapproved Go endpoint", None));
    }
    let mut req = Request::new(url, TIMEOUT).bearer(key).no_redirects();
    let result = match body {
        Some(body) => {
            // Stable over tool continuations: the opening message remains unchanged.
            let opening: Vec<Value> = util::get(body, "messages")
                .as_array()
                .map(|m| m.iter().take(1).cloned().collect())
                .unwrap_or_default();
            let sid =
                util::sha256_hex(util::py_dumps(&Value::Array(opening), true, true).as_bytes());
            req = req.header("x-opencode-session", sid);
            req.post_json(body)
        }
        None => req.get_json(),
    };
    match result {
        Ok(data) if data.is_object() => Ok(data),
        Ok(_) => Err(go_err("Invalid Go response", None)),
        // Never expose upstream error bodies, which can echo credentials.
        Err(f) if f.kind == Kind::Http => Err(go_err(
            format!("Go request failed (HTTP {})", f.status.unwrap_or(0)),
            f.status,
        )),
        Err(_) => Err(go_err("Go transport or JSON response failed", None)),
    }
}

/// Parse the Go usage payload into pool limit windows.
pub fn usage_windows(payload: &Value) -> Vec<Value> {
    let usage = util::get(payload, "usage");
    let mut windows = Vec::new();
    for (name, label) in [
        ("rolling", "Go rolling (5h)"),
        ("weekly", "Go weekly"),
        ("monthly", "Go monthly"),
    ] {
        let meter = util::get(usage, name);
        let Some(percent) = util::num(util::get(meter, "percent")) else {
            continue;
        };
        if !(0.0..=100.0).contains(&percent) {
            continue;
        }
        windows.push(
            json!({"label": label, "used_percent": percent, "reset_at": null,
                            "scope": "account", "status": util::get(meter, "status")}),
        );
    }
    windows
}

/// Read-only Go allowance windows for pool balancing; fail-open (None).
pub fn fetch_usage_windows() -> Option<Value> {
    // Model permissions and usage permissions are independent.
    let payload = match read_go_key() {
        Some((key, _)) => match request(USAGE_URL, &key, None) {
            Ok(payload) => payload,
            Err(e) if matches!(e.status, Some(401 | 403)) => {
                request(USAGE_URL, &console_token()?, None).ok()?
            }
            Err(_) => return None,
        },
        None => request(USAGE_URL, &console_token()?, None).ok()?,
    };
    Some(json!({"windows": usage_windows(&payload)}))
}

/// Buffered OpenAI completion preserving tools and tool-result messages.
pub fn complete(body: &Value, model: &str) -> Result<Value, Failure> {
    let creds = go_credentials();
    if creds.is_empty() {
        return Err(go_err("No provider-scoped OpenCode Go credential", None));
    }
    let mut last = None;
    for (label, key) in creds {
        match complete_with(body, model, &key) {
            Ok(v) => return Ok(v),
            Err(e) if matches!(e.status, Some(401) | Some(403)) => {
                if let Ok(mut bad) = bad().lock() {
                    bad.insert(label, util::now());
                }
                last = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| go_err("No provider-scoped OpenCode Go credential", None)))
}

pub fn complete_exact(body: &Value, model: &str) -> Result<Value, Failure> {
    // The model and Go subscription transport stay fixed across an auth retry.
    complete(body, model)
}

fn complete_with(body: &Value, model: &str, key: &str) -> Result<Value, Failure> {
    allowance(key)?;
    let payload = completion_payload(body, model, false)?;
    let result = request(COMPLETIONS_URL, key, Some(&payload))?;
    billing(&result)?;
    if !result["choices"].as_array().is_some_and(|choices| !choices.is_empty()) {
        return Err(go_err("Invalid OpenAI Go completion", None));
    }
    Ok(result)
}

fn allowance(key: &str) -> Result<(), Failure> {
    let usage = request(USAGE_URL, key, None)?;
    let usage = util::get(&usage, "usage");
    for name in ["rolling", "weekly", "monthly"] {
        let meter = util::get(usage, name);
        let ok = util::get_str(meter, "status") == Some("ok")
            && util::num(util::get(meter, "percent"))
                .map(|p| (0.0..100.0).contains(&p))
                .unwrap_or(false);
        if !ok {
            return Err(go_err("Go allowance unavailable or exhausted", Some(429)));
        }
    }
    Ok(())
}

fn completion_payload(body: &Value, model: &str, stream: bool) -> Result<Value, Failure> {
    let model = model.strip_prefix("opencode-go/").unwrap_or(model);
    if model.is_empty() || model.contains('/') {
        return Err(go_err("Expected a Go model ID", None));
    }
    let mut payload = body.as_object().cloned().unwrap_or_default();
    payload.insert("model".into(), json!(model));
    payload.insert("stream".into(), json!(stream));
    if stream {
        payload.insert("stream_options".into(), json!({"include_usage": true}));
    } else {
        payload.remove("stream_options");
    }
    Ok(Value::Object(payload))
}

fn billing(result: &Value) -> Result<(), Failure> {
    let nested = util::get(util::get(&result, "usage"), "opencode");
    let sources = [
        util::get_str(util::get(&result, "opencode"), "billing_source"),
        util::get_str(nested, "billing_source"),
    ];
    let cost = util::num(util::get(&result, "cost")).unwrap_or(0.0);
    if sources
        .iter()
        .any(|s| matches!(s, Some("balance") | Some("byok")))
        || cost != 0.0
    {
        return Err(go_err(
            "Go response reported non-subscription billing; disable Extra Usage",
            None,
        ).with_safe("http", ""));
    }
    Ok(())
}

pub fn complete_inference(body: &Value, model: &str, seconds: u64) -> Result<Value, Failure> {
    inference_round_trip(body, model, seconds, None)?.ok_or_else(crate::upstream::inference::incomplete)
}

/// Callback receives each checked SSE event before the next upstream read.
/// `Ok(None)` means terminal `[DONE]`; `Ok(Some(..))` is the same POST's JSON reply.
pub fn stream_inference(
    body: &Value, model: &str, seconds: u64,
    mut on_event: impl FnMut(Value) -> Result<(), Failure>,
) -> Result<Option<Value>, Failure> {
    inference_round_trip(body, model, seconds, Some(&mut on_event))
}

fn inference_round_trip(
    body: &Value, model: &str, seconds: u64,
    mut on_event: Option<&mut dyn FnMut(Value) -> Result<(), Failure>>,
) -> Result<Option<Value>, Failure> {
    use crate::upstream::inference::{self, Response};
    let payload = completion_payload(body, model, on_event.is_some())?;
    let opening: Vec<_> = payload["messages"].as_array().into_iter().flatten().take(1).cloned().collect();
    let sid = util::sha256_hex(util::py_dumps(&Value::Array(opening), true, true).as_bytes());
    let mut last = None;
    for (label, key) in go_credentials() {
        let req = Request::new(COMPLETIONS_URL, TIMEOUT).bearer(&key).no_redirects().header("x-opencode-session", &sid);
        // Only provider-scoped auth rejection may try another seat. No auth retry
        // once a response (JSON or SSE) has been obtained.
        let output = allowance(&key).and_then(|_| {
            #[cfg(test)]
            if let Some(result) = fixture::respond(COMPLETIONS_URL, &key) {
                return result.map(Response::Json);
            }
            if on_event.is_some() { inference::post_sse(&req, &payload, seconds) }
            else { inference::post_json(&req, &payload, seconds).map(Response::Json) }
        });
        match output {
            Ok(Response::Json(value)) => return checked_json(value).map(Some),
            Ok(Response::Sse(mut stream)) => {
                let on_event = on_event.as_mut().expect("SSE requested");
                return relay_inference(&mut stream, on_event).map(|()| None);
            }
            Err(e) if matches!(e.status, Some(401 | 403)) => {
                if let Ok(mut bad) = bad().lock() { bad.insert(label, util::now()); }
                last = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| go_err("No provider-scoped OpenCode Go credential", None).with_safe("auth", "")))
}

fn relay_inference(
    stream: &mut crate::upstream::inference::Stream,
    on_event: &mut dyn FnMut(Value) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut usage = None;
    let mut model = None;
    let forwarded = (|| {
        while let Some(event) = stream.next_event()? {
            if event["usage"].is_object() { usage = Some(event["usage"].clone()); }
            if let Some(reported) = event["model"].as_str() { model = Some(reported.to_owned()); }
            billing(&event)?;
            on_event(event)?;
        }
        Ok(())
    })();
    forwarded.map_err(|mut f: Failure| {
        if f.usage.is_none() { f.usage = usage.map(Box::new); }
        if f.actual_model.is_none() { f.actual_model = model; }
        // Even without forwarded text, the upstream may have served the turn.
        f.kind = Kind::WorkerOutcomeUnknown;
        f
    })
}

fn checked_json(value: Value) -> Result<Value, Failure> {
    billing(&value).map_err(|mut f| {
        f.kind = Kind::WorkerOutcomeUnknown;
        f.actual_model = value["model"].as_str().map(str::to_owned);
        if value["usage"].is_object() { f.usage = Some(Box::new(value["usage"].clone())); }
        f
    })?;
    crate::upstream::inference::chat_json(value)
}

fn key_path() -> PathBuf {
    paths::config_dir().join("opencode-go-key.json")
}

pub fn verify_key(key: &str) -> Result<(), Failure> {
    let response = request(USAGE_URL, key, None)
        .map_err(|_| Failure::value("Could not verify OpenCode Go usage access"))?;
    if usage_windows(&response).is_empty() {
        return Err(Failure::value("No Go usage data for this key"));
    }
    Ok(())
}

pub fn store_key(key: Option<&str>, usage_only: bool) -> std::io::Result<()> {
    // A null marker disables external keys without changing other applications.
    util::atomic_json(
        &key_path(),
        &json!({"api_key": key, "usage_only": usage_only, "revision": util::hex(&util::random_bytes(16))}),
    )?;
    if let Ok(mut bad) = bad().lock() {
        bad.remove("api_key");
    }
    Ok(())
}

/// Read only explicitly Go-scoped API credentials (never Google/Zen).
pub fn read_go_key() -> Option<(String, bool)> {
    key_snapshot().0
}

pub fn key_snapshot() -> (Option<(String, bool)>, String) {
    let store = key_path();
    if !store.try_exists().unwrap_or(true) {
        let key = external_key().map(|key| (key, false));
        let revision = if key.is_some() { "external" } else { "absent" };
        return (key, revision.to_owned());
    }
    let record = util::read_json(&store).unwrap_or_default();
    let key = record["api_key"].as_str().filter(|s| !s.is_empty())
        .map(|s| (s.to_owned(), record["usage_only"].as_bool().unwrap_or(true)));
    (key, record["revision"].as_str().unwrap_or("legacy").to_owned())
}

fn external_key() -> Option<String> {
    let key = std::env::var("OPENCODE_GO_API_KEY").unwrap_or_default();
    if !key.trim().is_empty() {
        return Some(key.trim().to_string());
    }
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home().join(".local").join("share"));
    let data = util::read_json(&root.join("opencode").join("auth.json"))?;
    let entry = util::get(&data, "opencode-go");
    if util::get_str(entry, "type") == Some("api") {
        if let Some(k) = util::get_str(entry, "key")
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            return Some(k.to_string());
        }
    }
    None
}

fn bad() -> &'static Mutex<HashMap<String, f64>> {
    static B: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}

fn console() -> &'static Mutex<(Option<String>, f64)> {
    static C: OnceLock<Mutex<(Option<String>, f64)>> = OnceLock::new();
    C.get_or_init(|| Mutex::new((None, 0.0)))
}

fn console_cli() -> Option<String> {
    let explicit = std::env::var("OPENCODE_CONSOLE_CLI").unwrap_or_default();
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        return util::is_executable(std::path::Path::new(explicit)).then(|| explicit.to_string());
    }
    if let Some(found) = util::which("opencode-console") {
        return Some(found);
    }
    let local = paths::home().join(".local/share/opencode-console/cli/opencode-console");
    util::is_executable(&local).then(|| local.to_string_lossy().into_owned())
}

/// Access token from an OpenCode Console sign-in (`opencode-console login`).
pub fn console_token() -> Option<String> {
    if paths::env_var("ROUTEWISE_GO_CONSOLE").as_deref() == Some("0") {
        return None;
    }
    if let Ok(c) = console().lock() {
        if let Some(t) = &c.0 {
            if util::now() < c.1 {
                return Some(t.clone());
            }
        }
    }
    let cli = console_cli()?;
    let out = proc::quick(
        &cli,
        &["token", "--json", "--harness", "routewise/0.3.0"],
        30.0,
    )?;
    let text = out.stdout.trim();
    if !out.success() || text.is_empty() {
        return None;
    }
    let data: Value = serde_json::from_str(text.lines().last().unwrap_or("")).ok()?;
    let token = util::get_str(&data, "access_token")
        .map(str::trim)
        .filter(|t| !t.is_empty())?;
    let ttl = util::num(util::get(&data, "expires_in")).unwrap_or(600.0);
    let expires = util::now() + (ttl - 300.0).clamp(60.0, 3600.0);
    if let Ok(mut c) = console().lock() {
        *c = (Some(token.to_string()), expires);
    }
    Some(token.to_string())
}

/// Ordered (label, secret) list: Go API key, then Console sign-in; recently refused ones last.
pub fn go_credentials() -> Vec<(String, String)> {
    let mut found = Vec::new();
    if let Some((key, false)) = read_go_key() {
        found.push(("api_key".to_string(), key));
    }
    if let Some(token) = console_token() {
        found.push(("console".to_string(), token));
    }
    let now = util::now();
    let bad = bad().lock().map(|b| b.clone()).unwrap_or_default();
    let fresh: Vec<(String, String)> = found
        .iter()
        .filter(|(label, _)| now - bad.get(label).copied().unwrap_or(0.0) > BAD_TTL)
        .cloned()
        .collect();
    if fresh.is_empty() {
        found
    } else {
        fresh
    }
}

#[cfg(all(test, unix))]
#[test]
fn go_auth_order() {
    use std::{env, fs, os::unix::fs::PermissionsExt, process::Command};
    if let Ok(case) = env::var("RW_TEST_GO_CASE") {
        if case == "restricted" {
            store_key(Some("key"), true).unwrap();
            assert!(fetch_usage_windows().is_some());
            assert_eq!(fixture::usage_calls(), ["key"]);
            assert!(complete_exact(&json!({"messages": []}), "fixture").is_ok());
            assert_eq!(fixture::calls(), ["console"]);
            store_key(Some("key"), false).unwrap();
            assert_eq!(go_credentials()[0].0, "api_key");
            store_key(None, true).unwrap();
            assert!(read_go_key().is_none());
            assert!(fetch_usage_windows().is_some());
            assert_eq!(fixture::usage_calls().last().unwrap(), "console");
            return;
        }
        let result = complete_exact(&json!({"messages": []}), "fixture");
        let keys = fixture::calls();
        match case.as_str() {
            "both" => {
                assert!(result.is_ok());
                assert_eq!(keys, ["key", "console"]);
            }
            "console" => {
                assert!(result.is_ok());
                assert_eq!(keys, ["console"]);
            }
            "key" => {
                assert!(result.is_ok());
                assert_eq!(keys, ["key"]);
            }
            "quota" => {
                assert_eq!(result.unwrap_err().status, Some(429));
                assert_eq!(keys, ["key"]);
            }
            "denied" => {
                assert_eq!(result.unwrap_err().status, Some(403));
                assert_eq!(keys, ["key"]);
            }
            _ => unreachable!(),
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("console");
    fs::write(
        &cli,
        r#"#!/bin/sh
printf '%s\n' '{"access_token":"console"}'
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    for case in ["both", "console", "key", "quota", "denied", "restricted"] {
        assert!(
            Command::new(env::current_exe().unwrap())
                .args(["--exact", concat!(module_path!(), "::go_auth_order").split_once("::").unwrap().1])
                .env("RW_TEST_GO_CASE", case)
                .env("HOME", dir.path())
                .env("XDG_DATA_HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .env(
                    "ROUTEWISE_GO_CONSOLE",
                    if case == "denied" { "0" } else { "1" }
                )
                .env("OPENCODE_CONSOLE_CLI", &cli)
                .env(
                    "OPENCODE_GO_API_KEY",
                    if case == "console" { "" } else { "key" }
                )
                .status()
                .unwrap()
                .success(),
            "{case}"
        );
    }
}

#[cfg(test)]
mod fixture {
    use super::*;
    static USAGE: Mutex<Vec<String>> = Mutex::new(Vec::new());
    pub fn usage_calls() -> Vec<String> {
        USAGE.lock().unwrap().clone()
    }
    static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    pub fn calls() -> Vec<String> {
        CALLS.lock().unwrap().clone()
    }
    pub fn respond(url: &str, key: &str) -> Option<Result<Value, Failure>> {
        let case = std::env::var("RW_TEST_GO_CASE").ok()?;
        if url == USAGE_URL {
            USAGE.lock().unwrap().push(key.to_string());
            let meter = json!({"status":"ok", "percent":0});
            return Some(Ok(
                json!({"usage":{"rolling":meter,"weekly":meter,"monthly":meter}}),
            ));
        }
        CALLS.lock().unwrap().push(key.to_string());
        if key == "key" && case != "key" {
            return Some(Err(go_err(
                "fixture",
                Some(if case == "quota" { 429 } else { 403 }),
            )));
        }
        Some(Ok(
            json!({"choices":[{"message":{"content":"OK"}}],"usage":{"opencode":{"billing_source":"go"}}}),
        ))
    }
}

#[cfg(test)]
#[test]
fn go_sse_relays_before_finish_and_rejects_paid_usage() {
    use crate::upstream::inference::{self, Response};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;
    for paid in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (release, wait) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.ends_with(b"\r\n\r\n{}") {
                let n = socket.read(&mut buffer).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buffer[..n]);
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
            let frame = json!({"model":"go-fixture","choices":[{"delta":{"content":"first"}}]});
            write!(socket, "data: {frame}\n\n").unwrap();
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            let frame = json!({"model":"go-fixture","choices":[{"finish_reason":"stop"}],
                "usage":{"total_tokens":7,"opencode":{"billing_source":if paid { "balance" } else { "go" }}}});
            write!(socket, "data: {frame}\n\ndata: [DONE]\n\n").unwrap();
        });
        let Response::Sse(mut stream) = inference::post_sse(&Request::new(&url, 30.0), &json!({}), 3).unwrap() else {
            panic!("expected SSE")
        };
        let mut observed = Vec::new();
        let result = relay_inference(&mut stream, &mut |frame| {
            if observed.is_empty() {
                assert_eq!(frame["choices"][0]["delta"]["content"], "first");
                release.send(()).unwrap();
            }
            observed.push(frame);
            Ok(())
        });
        server.join().unwrap();
        if paid {
            let e = result.unwrap_err();
            assert_eq!(e.kind, Kind::WorkerOutcomeUnknown);
            assert_eq!(e.actual_model.as_deref(), Some("go-fixture"));
            assert_eq!(e.usage.unwrap()["total_tokens"], 7);
            assert_eq!(observed.len(), 1);
        } else {
            result.unwrap();
            assert_eq!(observed.len(), 2);
            assert_eq!(observed[1]["usage"]["total_tokens"], 7);
        }
    }
}

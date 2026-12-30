//! OpenCode Go subscription transport, independent of Hermes.
//! Never uses the pay-as-you-go endpoint or another provider's credential.

use crate::http::{Failure, Kind, Request};
use crate::{paths, proc, util};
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
    let model = model.strip_prefix("opencode-go/").unwrap_or(model);
    if model.is_empty() || model.contains('/') {
        return Err(go_err("Expected a Go model ID", None));
    }
    let mut payload = body.as_object().cloned().unwrap_or_default();
    payload.insert("model".into(), json!(model));
    payload.insert("stream".into(), json!(false));
    payload.remove("stream_options");
    let result = request(COMPLETIONS_URL, key, Some(&Value::Object(payload)))?;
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
        ));
    }
    if !util::get(&result, "choices")
        .as_array()
        .map(|c| !c.is_empty())
        .unwrap_or(false)
    {
        return Err(go_err("Invalid OpenAI Go completion", None));
    }
    Ok(result)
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
                .args(["--exact", "go::go_auth_order"])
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

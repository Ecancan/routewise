//! ACP v1 subscription transports. Only fixed executables, never dashboard commands.
use crate::{
    http::{Failure, Kind},
    util,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::Duration,
};
const AGENTS: [(&str, &str); 2] = [
    ("openai-codex", "codex-acp"),
    ("claude-code", "claude-agent-acp"),
];
pub fn validate(p: &Value) -> Result<(), Failure> {
    if !p["enabled"].is_boolean()
        || p.as_object().map(|o| o.len()) != Some(3)
        || AGENTS
            .iter()
            .any(|(k, _)| !matches!(p[*k].as_str(), Some("native" | "auto" | "acp")))
    {
        return Err(Failure::value("Invalid ACP settings"));
    }
    Ok(())
}
pub fn status(cfg: &Value) -> Value {
    let mut out = json!({"policy":{"enabled":cfg["acp"]["enabled"]==true},"installed":{}});
    for (k, bin) in AGENTS {
        out["policy"][k] = json!(cfg["acp"][k].as_str().unwrap_or("auto"));
        out["installed"][k] = json!(util::which(bin).is_some());
    }
    out
}
pub fn select(cfg: &Value, k: &str, b: &Value) -> Result<Option<String>, Failure> {
    let Some((_, bin)) = AGENTS.iter().find(|(id, _)| *id == k) else {
        return Ok(None);
    };
    let p = &cfg["acp"];
    if p["enabled"] != true || p[k] == "native" {
        return Ok(None);
    }
    let compatible = b["messages"].as_array().is_some_and(|ms| {
        !ms.is_empty()
            && ms.iter().all(|m| {
                m["content"].is_string()
                    && m["tool_calls"].is_null()
                    && matches!(
                        m["role"].as_str(),
                        Some("system" | "developer" | "assistant" | "user")
                    )
            })
    }) && !util::truthy(&b["tools"])
        && b["response_format"].is_null();
    let path = if compatible { util::which(bin) } else { None };
    if path.is_none() && p[k] == "acp" {
        return Err(Failure::value(
            "ACP requires an installed adapter and a text-only request",
        ));
    }
    Ok(path)
}
fn failed() -> Failure {
    Failure::new(
        "AcpError",
        Kind::WorkerOutcomeUnknown,
        "ACP adapter failed; no replay",
    )
}
pub fn complete(path: &str, b: &Value, model: &str) -> Result<Value, Failure> {
    complete_inference(path, b, model, crate::inference::DEFAULT)
}

pub fn complete_inference(path: &str, b: &Value, model: &str, seconds: u64) -> Result<Value, Failure> {
    enum Event { Prompt, Text, End(Result<Value, Failure>) }
    let cwd = std::env::current_dir().map_err(|_| failed())?;
    let mut cmd = Command::new(path);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.env_clear();
    for k in [
        "HOME",
        "PATH",
        "USER",
        "LANG",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "TMPDIR",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed())?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap().take(16 * 1024 * 1024));
    let model = model.to_owned();
    let observed_model = model.clone();
    let messages = b["messages"].clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let run = || -> Result<Value, Failure> {
            let mut text = String::new();
            let mut sid = String::new();
            let mut rpc =
                |id: u32, method: &str, params: Value, session: &str| -> Result<Value, Failure> {
                    writeln!(
                        input,
                        "{}",
                        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                    )
                    .map_err(|_| failed())?;
                    loop {
                        let mut line = String::new();
                        if output.read_line(&mut line).map_err(|_| failed())? == 0 {
                            return Err(failed());
                        }
                        let v: Value = serde_json::from_str(&line).map_err(|_| failed().with_safe("invalid_json", ""))?;
                        if v["jsonrpc"] != "2.0" {
                            return Err(failed());
                        }
                        if v.get("method").is_some() {
                            if v.get("id").is_some() {
                                return Err(failed());
                            }
                            let u = &v["params"]["update"];
                            if id == 4
                                && v["method"] == "session/update"
                                && v["params"]["sessionId"] == session
                                && u["sessionUpdate"] == "agent_message_chunk"
                            {
                                let delta = u["content"]["text"].as_str().ok_or_else(failed)?;
                                if !delta.is_empty() {
                                    text.push_str(delta);
                                    tx.send(Event::Text).map_err(|_| failed())?;
                                }
                            }
                            continue;
                        }
                        if v["id"] != id || v.get("error").is_some() {
                            return Err(failed());
                        }
                        return Ok(v["result"].clone());
                    }
                };
            if rpc(
                1,
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
                "",
            )?["protocolVersion"]
                != 1
            {
                return Err(failed());
            }
            let s = rpc(2, "session/new", json!({"cwd":cwd,"mcpServers":[]}), "")?;
            sid.push_str(s["sessionId"].as_str().ok_or_else(failed)?);
            if let Some(opt) = s["configOptions"].as_array().and_then(|opts| {
                opts.iter()
                    .find(|o| o["category"] == "model" || o["id"] == "model")
            }) {
                if opt["currentValue"] != model {
                    let result = rpc(
                        3,
                        "session/set_config_option",
                        json!({"sessionId":sid,"configId":opt["id"],"value":model}),
                        &sid,
                    )?;
                    if !result["configOptions"].as_array().is_some_and(|opts| {
                        opts.iter()
                            .any(|o| o["id"] == opt["id"] && o["currentValue"] == model)
                    }) {
                        return Err(failed());
                    }
                }
            } else if s["models"]["currentModelId"] != model {
                rpc(
                    3,
                    "session/set_model",
                    json!({"sessionId":sid,"modelId":model}),
                    &sid,
                )?;
            }
            let prompt = format!(
                "Answer the last user turn of this JSON conversation. Do not use tools.\n{}",
                messages
            );
            tx.send(Event::Prompt).map_err(|_| failed())?;
            let result = rpc(
                4,
                "session/prompt",
                json!({"sessionId":sid,"prompt":[{"type":"text","text":prompt}]}),
                &sid,
            )?;
            if result["stopReason"] != "end_turn" || text.is_empty() {
                return Err(failed());
            }
            Ok(
                json!({"id":"chatcmpl-acp","object":"chat.completion","model":model,"_execution_model":model,"choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}],"usage":{"prompt_tokens":result["usage"]["inputTokens"],"completion_tokens":result["usage"]["outputTokens"],"total_tokens":result["usage"]["totalTokens"]}}),
            )
        };
        let mut run = run;
        let _ = tx.send(Event::End(run()));
    });
    let setup = std::time::Instant::now() + Duration::from_secs(30);
    let mut clock: Option<crate::inference::Clock> = None;
    let mut result = loop {
        use std::sync::mpsc::RecvTimeoutError;
        let deadline = clock.map(|c| c.deadline()).unwrap_or(setup);
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        let event = rx.recv_timeout(wait);
        match if std::time::Instant::now() >= deadline { Err(RecvTimeoutError::Timeout) } else { event } {
            Ok(Event::Prompt) => clock = Some(crate::inference::Clock::new(seconds)),
            Ok(Event::Text) => { if let Some(c) = &mut clock { c.mark(); } }
            Ok(Event::End(result)) => break result,
            Err(RecvTimeoutError::Disconnected) => break Err(failed().with_safe("network", "")),
            Err(RecvTimeoutError::Timeout) => {
                let timeout = clock.map(|c| c.failure()).unwrap_or_else(|| crate::inference::timeout(crate::inference::Phase::Connect, 30));
                break Err(failed().with_status(Some(504)).with_safe("timeout", timeout.safe.unwrap().1));
            }
        }
    };
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    if let Err(f) = &mut result {
        if clock.is_some() { f.actual_model = Some(observed_model); }
    }
    result
}
#[test]
fn acp_adapter_turn() {
    let body = json!({"messages":[{"role":"user","content":"test"}]});
    let result = complete(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/acp-fixture.py"),
        &body,
        "fixture-model",
    )
    .unwrap();
    assert_eq!(result["choices"][0]["message"]["content"], "test answer");
    let cfg = json!({"acp":{"enabled":true,"openai-codex":"acp","claude-code":"native"}});
    assert!(select(&cfg, "openai-codex", &json!({"tools":[{}]})).is_err());
    assert!(select(&cfg, "claude-code", &body).unwrap().is_none());
    assert!(select(&cfg, "openai-api", &body).unwrap().is_none());
}
#[test]
fn acp_panel_is_private() {
    assert!(crate::management::session_only("/api/acp"));
}

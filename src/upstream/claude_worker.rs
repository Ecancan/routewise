//! Claude Code as a steerable worker behind Routewise.
//!
//! Not a Chat Completions transport: the unmodified `claude` binary, signed in
//! on this host by the account owner, runs the task with its own tools in a
//! dedicated workspace and its final report comes back as an assistant message.
//! No OAuth token is read, copied or forwarded; only the binary is executed.

use crate::upstream::http::{Failure, Kind};
use crate::{
    persistence::{live_events, paths, storage},
    upstream::{proc, skill_bridge},
    {util},
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const PROVIDER: &str = "claude-code";
const TOOL_ARGS_CHARS: usize = 2000;
const OLD_TOOL_RESULT_CHARS: usize = 2000;
const JOB_TTL: f64 = 6.0 * 3600.0;

pub const SYSTEM_NOTE: &str = "You are a worker agent steered by a supervising agent through a router. Do the task with your own tools inside the current workspace, then finish with a concise report: what you did, files changed, results/outputs, and anything unfinished or needing a decision. The supervisor will review your report and may hand follow-up work to you or to another model. Never ask interactive questions.";

pub fn defaults() -> Value {
    json!({
        "enabled": false,
        "binary": "",
        "workdir": "",
        "model": "",
        "permission_mode": "acceptEdits",
        "install_skills": true,
        "skills_dir": "",
        "allowed_tools": ["Skill", "Read", "Glob", "Grep", "Edit", "Write", "WebFetch", "WebSearch",
                          "Bash(git:*)", "Bash(ls:*)", "Bash(cat:*)", "Bash(python3:*)"],
        "disallowed_tools": ["Bash(sudo:*)", "Bash(ssh:*)", "Bash(rm -rf:*)"],
        "max_turns": 25,
        "timeout_seconds": 3600,
        "workloads": ["coding", "agentic"],
        "min_difficulty": "medium",
        "max_transcript_chars": 400000,
        "max_result_chars": 60000,
    })
}

fn difficulty_rank(s: &str) -> Option<i32> {
    match s {
        "simple" | "easy" => Some(0),
        "medium" | "moderate" => Some(1),
        "hard" | "complex" => Some(2),
        _ => None,
    }
}

const BINARY_ERRORS: [(&str, u16); 8] = [
    ("not logged in", 401),
    ("please run /login", 401),
    ("invalid api key", 401),
    ("oauth", 401),
    ("rate limit", 429),
    ("usage limit", 429),
    ("limit reached", 429),
    ("overloaded", 429),
];

pub fn worker_error(message: impl Into<String>, status: u16) -> Failure {
    Failure::new("ClaudeWorkerError", Kind::WorkerOutcomeUnknown, message).with_status(Some(status))
}

// Only preflight failures and Command::spawn errors can opt in to failover.
fn not_started(message: impl Into<String>, status: u16) -> Failure {
    Failure::new("ClaudeWorkerError", Kind::WorkerNotStarted, message).with_status(Some(status))
}

pub fn config(cfg: &Value) -> Value {
    let mut merged = defaults();
    if let (Some(m), Some(user)) = (
        merged.as_object_mut(),
        util::get(cfg, "claude_worker").as_object(),
    ) {
        for (k, v) in user {
            m.insert(k.clone(), v.clone());
        }
    }
    merged
}

pub fn enabled(cfg: &Value) -> bool {
    util::truthy(util::get(&config(cfg), "enabled"))
}

pub fn binary_path(wcfg: &Value) -> Option<String> {
    let explicit = util::str_or(wcfg, "binary", "");
    if !explicit.is_empty() {
        return util::is_executable(std::path::Path::new(explicit)).then(|| explicit.to_string());
    }
    if let Some(found) = util::which("claude") {
        return Some(found);
    }
    let local = paths::home().join(".local/bin/claude");
    util::is_executable(&local).then(|| local.to_string_lossy().into_owned())
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Policy: should this routed prompt be delegated to the worker?
pub fn wants(cfg: &Value, decision: &Value) -> bool {
    let wcfg = config(cfg);
    if !util::truthy(util::get(&wcfg, "enabled"))
        || util::get_str(decision, "provider") == Some(PROVIDER)
    {
        return false;
    }
    if util::get_str(decision, "route") == Some("budget")
        && util::str_or(decision, "reason", "").starts_with("all_subscriptions")
    {
        return false;
    }
    let workload = util::get_str(decision, "workload").unwrap_or("");
    if !str_list(util::get(&wcfg, "workloads"))
        .iter()
        .any(|w| w == workload)
    {
        return false;
    }
    let min = match util::get(&wcfg, "min_difficulty") {
        Value::String(s) => s.to_lowercase(),
        other => other.to_string().to_lowercase(),
    };
    let need = difficulty_rank(&min).unwrap_or(1);
    let have = difficulty_rank(&util::str_or(decision, "difficulty", "simple").to_lowercase())
        .unwrap_or(0);
    have >= need && binary_path(&wcfg).is_some()
}

// ---------------------------------------------------------------- session map

fn state_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn state_file() -> PathBuf {
    paths::var_dir().join("claude_worker_sessions.json")
}

fn load() -> Option<Map<String, Value>> {
    use std::io::{Error, ErrorKind};
    match std::fs::read(state_file()) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(db)) => return Some(db),
            _ => storage::SESSION_READ.record(Error::from(ErrorKind::InvalidData)),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(Map::new()),
        Err(e) => storage::SESSION_READ.record(e),
    }
    None
}

fn update_session(sid: &str, entry: Value) {
    let _guard = state_lock().lock().unwrap_or_else(|e| e.into_inner());
    // Only a missing file is an empty map. Never overwrite an unreadable map.
    let Some(mut db) = load() else { return; };
    db.insert(sid.to_string(), entry);
    let now = util::now();
    db.retain(|_, v| now - util::num(util::get(v, "ts")).unwrap_or(0.0) <= 7.0 * 86400.0);
    let text = Value::Object(db).to_string();
    if let Err(e) = util::atomic_write(&state_file(), text.as_bytes(), true) {
        storage::SESSION_WRITE.record(e);
    }
}

// ------------------------------------------------------------- prompt render

fn text(message: &Value) -> String {
    match util::get(message, "content") {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| util::get_str(p, "type") == Some("text"))
            .map(|p| util::str_or(p, "text", "").to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub const CLIENT_ONLY: &str = "This request needs a client tool-capable route. The VM worker cannot use client files or tools. Connect a compatible client route and retry.";

/// Determine ownership before routing, not from the worker's permission flags.
/// The skill bridge can request skill documents, not arbitrary client actions.
pub fn requires_client(body: &Value) -> Result<bool, &'static str> {
    const MISSING: &str = "Requested client tool unavailable. Enable it on the client and include its function definition.";
    let tools = match &body["tools"] {
        Value::Null => &[][..],
        Value::Array(list) => list.as_slice(),
        _ => return Err(MISSING),
    };
    let mut names = std::collections::HashSet::new();
    for tool in tools {
        let name = tool["function"]["name"].as_str().ok_or(MISSING)?;
        if tool["type"] != "function" || name.trim().is_empty() {
            return Err(MISSING);
        }
        names.insert(name);
    }
    let choice = &body["tool_choice"];
    let disabled = choice == "none";
    if choice == "required" {
        if tools.is_empty() { return Err(MISSING); }
    } else if !choice.is_null() && choice != "auto" && !disabled {
        let name = choice["function"]["name"].as_str().ok_or(MISSING)?;
        if choice["type"] != "function" || !names.contains(name) {
            return Err(MISSING);
        }
    }
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    // A pending client result must not be replayed as a new VM task, even
    // when the harness drops the tool list on its final round.
    let last = messages.iter().rposition(|m| m["role"] == "user");
    let tail = &messages[last.map_or(0, |i| i + 1)..];
    let mut skills = std::collections::HashSet::new();
    for m in tail {
        for call in m["tool_calls"].as_array().into_iter().flatten() {
            match (call["function"]["name"].as_str(), call["id"].as_str()) {
                (Some("skill_view" | "skill"), Some(id)) => { skills.insert(id); }
                _ => return Ok(true),
            }
        }
        if m["role"] == "function" || (m["role"] == "tool"
            && !skills.contains(util::str_or(m, "tool_call_id", ""))) {
            return Ok(true);
        }
    }
    // Explicit client references are hints only in the current user turn.
    // Never stat a caller's path or copy it into a diagnostic.
    let latest = last.map(|i| text(&messages[i])).unwrap_or_default();
    let local = latest.contains("/Users/") || latest.contains("/Volumes/");
    let actions = names.iter().any(|&n| !matches!(n, "skill_view" | "skill"));
    if local && (disabled || !actions) {
        return Err(MISSING);
    }
    for name in latest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        if name.starts_with("mcp__") && (disabled || !names.contains(name) && !names.contains("tool_call")) {
            return Err(MISSING);
        }
    }
    Ok(actions || (!choice.is_null() && choice != "auto"))
}

/// Keep the head and the tail of an oversized text (character based, like Python).
pub fn clip(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    let keep = limit.saturating_sub(50);
    let head = keep / 2;
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push_str(&format!(
        "\n[... {} characters omitted ...]\n",
        chars.len() - keep
    ));
    out.extend(chars[chars.len() - tail..].iter());
    out
}

fn call_summary(call: &Value) -> String {
    let func = util::get(call, "function");
    let args = match util::get(func, "arguments") {
        Value::String(s) => s.clone(),
        v if !util::truthy(v) => String::new(),
        v => util::py_dumps(v, false, false),
    };
    format!(
        "{}({})",
        util::str_or(func, "name", "?"),
        clip(&args, TOOL_ARGS_CHARS)
    )
}

fn size(parts: &[String]) -> usize {
    parts.iter().map(|p| util::char_len(p) + 2).sum()
}

/// Render messages[start..] as a transcript; the final user turn is the TASK.
pub fn render(messages: &[Value], start: usize, limit: usize) -> String {
    let mut system = Vec::new();
    let mut blocks: Vec<(String, String)> = Vec::new();
    for m in messages.iter().skip(start) {
        let role = util::str_or(m, "role", "").to_string();
        let mut t = text(m).trim().to_string();
        if role == "system" || role == "developer" {
            if start == 0 && !t.is_empty() {
                system.push(t);
            }
            continue;
        }
        if let Some(calls) = util::get(m, "tool_calls")
            .as_array()
            .filter(|c| !c.is_empty())
        {
            let summary = calls
                .iter()
                .map(call_summary)
                .collect::<Vec<_>>()
                .join(", ");
            t = format!(
                "{}[requested tools: {}]",
                if t.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", t)
                },
                summary
            );
        }
        if t.is_empty() {
            continue;
        }
        let label = match role.as_str() {
            "user" => "USER".to_string(),
            "assistant" => "ASSISTANT".to_string(),
            "tool" | "function" => "TOOL RESULT".to_string(),
            other => other.to_uppercase(),
        };
        blocks.push((role, format!("{}: {}", label, t)));
    }
    if blocks.is_empty() {
        return String::new();
    }
    let mut head: Vec<String> = Vec::new();
    if !system.is_empty() {
        head.push(format!(
            "SUPERVISOR'S SYSTEM PROMPT (background; the tools it mentions are not yours):\n{}",
            system.join("\n\n")
        ));
    }
    let mut texts: Vec<String> = blocks.iter().map(|(_, t)| t.clone()).collect();
    let fits = |head: &[String], texts: &[String]| size(head) + size(texts) <= limit;
    for i in 0..blocks.len() - 1 {
        if fits(&head, &texts) {
            break;
        }
        if blocks[i].0 == "tool" || blocks[i].0 == "function" {
            texts[i] = clip(&texts[i], OLD_TOOL_RESULT_CHARS);
        }
    }
    if fits(&head, &texts) {
        return head
            .into_iter()
            .chain(texts)
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    let head: Vec<String> = head.iter().map(|h| clip(h, limit / 4)).collect();
    let last = clip(texts.last().map(String::as_str).unwrap_or(""), limit / 2);
    let first = blocks[..blocks.len() - 1]
        .iter()
        .position(|(r, _)| r == "user");
    let opening: Vec<String> = first
        .map(|f| vec![clip(&texts[f], limit / 8)])
        .unwrap_or_default();
    let fixed: Vec<String> = head
        .iter()
        .chain(opening.iter())
        .cloned()
        .chain([last.clone()])
        .collect();
    let mut room = limit as i64 - size(&fixed) as i64 - 80;
    let mut recent: Vec<String> = Vec::new();
    let mut i = blocks.len() as i64 - 2;
    while i >= 0
        && Some(i as usize) != first
        && (util::char_len(&texts[i as usize]) + 2) as i64 <= room
    {
        room -= (util::char_len(&texts[i as usize]) + 2) as i64;
        recent.insert(0, texts[i as usize].clone());
        i -= 1;
    }
    let dropped = blocks.len() - 1 - recent.len() - opening.len();
    let gap: Vec<String> = if dropped > 0 {
        vec![format!(
            "[... {} earlier messages omitted to fit the context limit ...]",
            dropped
        )]
    } else {
        Vec::new()
    };
    head.into_iter()
        .chain(opening)
        .chain(gap)
        .chain(recent)
        .chain([last])
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Identifies the history a Claude session has already seen.
fn fingerprint(messages: &[Value]) -> String {
    let seen: Vec<Value> = messages
        .iter()
        .map(|m| {
            // Digest full text per message so the serialized history stays small.
            let mut entry = vec![m["role"].clone(), json!(util::sha256_hex(text(m).as_bytes()))];
            if let Some(calls) = m["tool_calls"].as_array().filter(|c| !c.is_empty()) {
                let functions: Vec<_> = calls.iter().map(|c| &c["function"]).collect();
                let data = util::py_dumps(&json!(functions), false, true);
                entry.push(json!(util::sha256_hex(data.as_bytes())));
            }
            for (index, part) in m["content"].as_array().into_iter().flatten().enumerate() {
                if part["type"] == "image_url" {
                    let image = &part["image_url"];
                    let url = image.as_str().or_else(|| image["url"].as_str()).unwrap_or("");
                    entry.push(json!([index, util::sha256_hex(url.as_bytes())]));
                }
            }
            Value::Array(entry)
        })
        .collect();
    util::sha256_hex(util::py_dumps(&Value::Array(seen), false, false).as_bytes())
}

/// `consumed` counts both the request and the reply returned to the client.
/// Pre-upgrade records lack a reply digest and only checked a text prefix;
/// start fresh once rather than trusting an unverifiable transcript.
fn resume_point(state: &Value, messages: &[Value]) -> Option<(String, usize)> {
    let session = util::get_str(state, "claude_session").filter(|s| !s.is_empty())?;
    let consumed = usize::try_from(state["consumed"].as_u64()?).ok()?;
    let sent = consumed.checked_sub(1)?;
    let next = messages.get(sent)?;
    let reply = util::get_str(state, "reply_history")?;
    if util::get_str(state, "history")? != fingerprint(&messages[..sent]) {
        return None;
    }
    if next["role"] != "assistant" {
        // Some clients omit the reply; don't skip their next user turn.
        return Some((session.to_owned(), sent));
    }
    (reply == fingerprint(std::slice::from_ref(next))).then(|| (session.to_owned(), consumed))
}

fn billing_rejected(result: &Value) -> bool {
    let text = result["result"].as_str().unwrap_or("").to_ascii_lowercase();
    result["type"] == "result" && result["is_error"] == true
        && text.contains("claude code can't use your claude subscription")
        && text.contains("payment is past due")
}

fn classify(text: &str) -> Option<u16> {
    let low = text.to_lowercase();
    BINARY_ERRORS
        .iter()
        .find(|(n, _)| low.contains(n))
        .map(|(_, c)| *c)
}

// --------------------------------------------------------------------- jobs

#[derive(Default)]
struct JobState {
    done: bool,
    result: Option<Value>,
    error: Option<Failure>,
    ts: f64,
}

struct Job {
    state: Mutex<JobState>,
    cv: Condvar,
}

fn jobs() -> &'static Mutex<HashMap<String, Arc<Job>>> {
    static J: OnceLock<Mutex<HashMap<String, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(|| Mutex::new(HashMap::new()))
}

fn job_key(body: &Value, sid: &str) -> String {
    let msgs = util::py_dumps(util::get(body, "messages"), false, true);
    format!("{}:{}", sid, util::sha256_hex(msgs.as_bytes()))
}

/// Idempotent worker turn: an identical retry attaches to the running job or
/// receives the finished result instead of re-running Claude.
pub fn complete(body: &Value, model: &str, sid: &str, cfg: &Value, replayed: &mut bool) -> Result<Value, Failure> {
    // Before skill writes, job lookup, session changes or process creation.
    if requires_client(body) != Ok(false) {
        return Err(worker_error(CLIENT_ONLY, 400));
    }
    let wcfg = config(cfg);
    let mut body = body.clone();
    if util::truthy(util::get(&wcfg, "enabled")) {
        let (reply, prepared) = skill_bridge::prepare(&body, &wcfg);
        if let Some(reply) = reply {
            return Ok(reply);
        }
        body = prepared;
    }
    let key = job_key(&body, sid);
    let now = util::now();
    let (job, owner) = {
        let mut map = jobs()
            .lock()
            .map_err(|_| Failure::runtime("job table poisoned"))?;
        map.retain(|_, j| {
            j.state
                .lock()
                .map(|s| !(s.done && now - s.ts > JOB_TTL))
                .unwrap_or(false)
        });
        match map.get(&key) {
            Some(j) => (Arc::clone(j), false),
            None => {
                let j = Arc::new(Job {
                    state: Mutex::new(JobState {
                        ts: now,
                        ..Default::default()
                    }),
                    cv: Condvar::new(),
                });
                map.insert(key.clone(), Arc::clone(&j));
                (j, true)
            }
        }
    };
    if !owner {
        // Only the job owner incurred provider usage, even on a shared failure.
        *replayed = true;
        let wait = util::num(util::get(&wcfg, "timeout_seconds")).unwrap_or(3600.0) + 60.0;
        let guard = job
            .state
            .lock()
            .map_err(|_| Failure::runtime("job poisoned"))?;
        let (guard, _) = job
            .cv
            .wait_timeout_while(guard, Duration::from_secs_f64(wait), |s| !s.done)
            .map_err(|_| Failure::runtime("job poisoned"))?;
        if let Some(result) = &guard.result {
            return Ok(util::merged(
                result,
                vec![("id", json!(format!("chatcmpl-rw-{}", util::uuid_hex())))],
            ));
        }
        return Err(guard
            .error
            .clone()
            .unwrap_or_else(|| worker_error("claude worker job did not finish", 504)));
    }
    let outcome = run_inner(&body, model, sid, cfg, false);
    if outcome.is_err() {
        if let Ok(mut map) = jobs().lock() {
            map.remove(&key);
        }
    }
    if let Ok(mut s) = job.state.lock() {
        match &outcome {
            Ok(v) => s.result = Some(v.clone()),
            Err(e) => s.error = Some(e.clone()),
        }
        s.ts = util::now();
        s.done = true;
    }
    job.cv.notify_all();
    outcome
}

fn worker_input(messages: &[Value], prompt: String, args: &mut Vec<String>) -> Result<String, Failure> {
    let mut blocks = Vec::new();
    for msg in messages.iter().filter(|m| m["role"] == "user") {
        for part in msg["content"].as_array().into_iter().flatten() {
            if part["type"] != "image_url" { continue; }
            let image = &part["image_url"];
            let block = image.as_str().or_else(|| image["url"].as_str())
                .filter(|url| url.starts_with("data:"))
                .and_then(crate::upstream::apikey::image_block)
                .ok_or_else(|| not_started("Claude Code requires a valid inline base64 PNG, JPEG, GIF or WebP image", 400))?;
            blocks.push(block);
        }
    }
    if blocks.is_empty() {
        if prompt.trim().is_empty() {
            return Err(not_started("nothing to send to claude worker", 400));
        }
        return Ok(prompt);
    }
    if !prompt.is_empty() {
        blocks.insert(0, json!({"type":"text", "text":prompt}));
    }
    args.extend(["--input-format".to_string(), "stream-json".to_string()]);
    let event = json!({"type":"user", "message":{"role":"user", "content":blocks}});
    Ok(format!("{event}\n"))
}

pub fn complete_exact(body: &Value, model: &str, sid: &str, cfg: &Value) -> Result<Value, Failure> {
    if requires_client(body) != Ok(false) {
        return Err(not_started(CLIENT_ONLY, 400));
    }
    let pin = config(cfg);
    let pin = util::str_or(&pin, "model", "");
    if model.is_empty() || model == PROVIDER || (!pin.is_empty() && pin != model) {
        return Err(not_started("Claude worker cannot serve the exact model", 400));
    }
    run_inner(body, model, sid, cfg, true)
}

fn run_inner(body: &Value, model: &str, sid: &str, cfg: &Value, exact: bool) -> Result<Value, Failure> {
    let wcfg = config(cfg);
    if !util::truthy(util::get(&wcfg, "enabled")) {
        return Err(not_started("claude worker disabled", 403));
    }
    let exe = binary_path(&wcfg).ok_or_else(|| not_started("claude binary not found", 503))?;
    let messages: Vec<Value> = util::get(body, "messages")
        .as_array()
        .cloned()
        .unwrap_or_default();
    let state = if exact { Value::Null } else {
        let _g = state_lock().lock();
        load().and_then(|mut db| db.remove(sid)).unwrap_or_else(|| json!({}))
    };
    let (mut resume, mut consumed) = match resume_point(&state, &messages) {
        Some((session, start)) => (Some(session), start),
        None => (None, 0),
    };
    // The worker's own session (with all its tool work) is over the context threshold:
    // continue in a fresh Claude session seeded with the (already compacted) transcript.
    let session_tokens = util::num(util::get(&state, "context_tokens")).unwrap_or(0.0) as usize;
    let window_model = match util::str_or(&wcfg, "model", "") {
        "" => model,
        m => m,
    };
    let mut rotated = false;
    if resume.is_some() && crate::application::compaction::worker_should_rotate(cfg, window_model, session_tokens) {
        resume = None;
        consumed = 0;
        rotated = true;
    }
    let max_chars =
        util::num(util::get(&wcfg, "max_transcript_chars")).unwrap_or(400000.0) as usize;
    let mut prompt = render(&messages, consumed, max_chars);
    // An image-only request has no rendered transcript.
    let convo = messages
        .iter()
        .filter(|m| matches!(util::str_or(m, "role", ""), "user" | "assistant" | "tool"))
        .count();
    if resume.is_none() && convo > 1 && !prompt.is_empty() {
        prompt = format!(
            "{}Conversation so far (earlier turns may have been answered by other models):\n\n{}",
            if rotated {
                "This is a fresh worker session: the previous one filled most of its context window. \
                 Your earlier reports are in the transcript below; continue the task without redoing finished work.\n\n"
            } else {
                ""
            },
            prompt
        );
    }
    let workdir_s = util::str_or(&wcfg, "workdir", "");
    let workdir = if workdir_s.is_empty() {
        paths::home().join("claude-workspace")
    } else {
        skill_bridge::expand_user(workdir_s)
    };
    let _ = std::fs::create_dir_all(&workdir);
    let max_turns = util::num(util::get(&wcfg, "max_turns")).unwrap_or(25.0) as i64;
    let mut args: Vec<String> = vec![
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--permission-mode".into(),
        util::str_or(&wcfg, "permission_mode", "acceptEdits").into(),
        "--max-turns".into(),
        max_turns.to_string(),
        "--append-system-prompt".into(),
        SYSTEM_NOTE.into(),
    ];
    let prompt = worker_input(&messages[consumed..], prompt, &mut args)?;
    let allowed = str_list(util::get(&wcfg, "allowed_tools"));
    if exact {
        // Direct chat is not a delegated VM task. No child agents or local tools
        // may start additional inference or mutate the workspace.
        args.extend(["--tools".into(), "".into(), "--no-session-persistence".into()]);
    } else if !allowed.is_empty() {
        args.push("--allowedTools".into());
        args.push(allowed.join(","));
    }
    let disallowed = str_list(util::get(&wcfg, "disallowed_tools"));
    if !disallowed.is_empty() {
        args.push("--disallowedTools".into());
        args.push(disallowed.join(","));
    }
    let configured = util::str_or(&wcfg, "model", "");
    let chosen = if !configured.is_empty() {
        configured.to_string()
    } else if !model.is_empty() && model != PROVIDER {
        model.to_string()
    } else {
        String::new()
    };
    if !chosen.is_empty() {
        args.push("--model".into());
        args.push(chosen.clone());
    }
    if let Some(r) = &resume {
        args.push("--resume".into());
        args.push(r.clone());
    }
    let exe_dir = std::path::Path::new(&exe)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            !matches!(
                k.as_str(),
                "ANTHROPIC_API_KEY" | "ANTHROPIC_AUTH_TOKEN" | "CLAUDE_CODE_OAUTH_TOKEN"
            )
        })
        .collect();
    let path = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    env.retain(|(k, _)| k != "PATH");
    env.push(("PATH".into(), format!("{}:{}", exe_dir, path)));
    let timeout = util::num(util::get(&wcfg, "timeout_seconds")).unwrap_or(3600.0);
    let budget = Duration::from_secs_f64(timeout);
    let deadline = Some(Instant::now() + budget);
    let timed_out = || {
        worker_error("Claude worker timed out", 504)
    };
    // Check the subscription with an isolated, tool-free prompt before the user's
    // job is started. Only an explicit billing rejection is safe to fail over:
    // timeouts and all other errors leave the normal unknown-outcome guard intact.
    let probe = proc::Spec {
        program: &exe,
        args: vec!["-p".into(), "Reply OK".into(), "--output-format".into(), "json".into(),
                   "--tools".into(), "".into(), "--no-session-persistence".into()],
        stdin: None,
        cwd: Some(&workdir),
        env: Some(env.clone()),
        timeout: Duration::from_secs(20),
    };
    if let Ok(out) = proc::run_live_with_deadline(probe, deadline, |_, _| {}) {
        if serde_json::from_str::<Value>(&out.stdout).ok().is_some_and(|v| billing_rejected(&v)) {
            return Err(not_started("Claude subscription billing unavailable", 402));
        }
    }

    // Share the turn tag and its progress counter with the reader thread.
    let turn = live_events::current_context();
    let progress = crate::api::client_progress::current();
    let mut pending = HashMap::new();
    let counters = std::sync::Arc::new(std::sync::Mutex::new(WorkerCounters::default()));
    let observed = counters.clone();
    let stream_sid = sid.to_owned();
    let finish = || std::mem::take(&mut *counters.lock().unwrap_or_else(|e| e.into_inner())).finish();
    let spec = proc::Spec {
        program: &exe,
        args,
        stdin: Some(prompt),
        cwd: Some(&workdir),
        env: Some(env),
        timeout: budget,
    };
    let clock = Arc::new(Mutex::new(crate::upstream::inference::Clock::new(crate::upstream::inference::seconds(cfg))));
    let callback_clock = Arc::clone(&clock);
    let observed_model = Arc::new(Mutex::new(None));
    let callback_model = Arc::clone(&observed_model);
    let started = std::cell::Cell::new(false);
    let outcome = proc::run_live_with_start(spec, deadline, Some(clock), || started.set(true), move |line, deadline| {
        let Ok(event) = serde_json::from_str::<Value>(line) else { return };
        observed.lock().unwrap_or_else(|e| e.into_inner()).observe(&event);
        let nonempty = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
        let block = |v: &Value| match v["type"].as_str() {
            Some("text") => nonempty(&v["text"]),
            Some("thinking") => nonempty(&v["thinking"]),
            Some("tool_use" | "server_tool_use") => nonempty(&v["name"]),
            _ => false,
        };
        let inner = &event["event"];
        let meaningful = match event["type"].as_str() {
            Some("assistant") => event["message"]["content"].as_array().is_some_and(|xs| xs.iter().any(block)),
            Some("user") => event["tool_use_result"].is_object(),
            Some("result") => nonempty(&event["result"]),
            Some("stream_event") => match inner["type"].as_str() {
                Some("content_block_start") => block(&inner["content_block"]),
                Some("content_block_delta") => ["text", "thinking", "partial_json"].iter()
                    .any(|key| nonempty(&inner["delta"][*key])),
                _ => false,
            },
            _ => false,
        };
        if meaningful {
            let mut clock = callback_clock.lock().unwrap_or_else(|e| e.into_inner());
            if Instant::now() < deadline {
                clock.mark();
            }
        }
        if let Some(m) = event["message"]["model"].as_str().filter(|m| !m.is_empty()) {
            *callback_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.to_owned());
        }
        if let Some(ev) = live_event(&event, &mut pending) {
            crate::api::client_progress::with(progress.clone(), || {
                live_events::with_context(turn.clone(), || live_events::emit_until(&stream_sid, "claude-code", "stream", ev, Some(deadline)));
            });
        }
    });
    if rotated && started.get() {
        crate::application::compaction::record(
            PROVIDER, window_model, "worker_rotation", "fresh_session",
            crate::application::compaction::threshold(cfg), session_tokens, None, None,
        );
    }
    let out = match outcome {
        Ok(o) => o,
        Err(error @ (proc::RunError::Timeout | proc::RunError::ProgressTimeout(_) | proc::RunError::Wait)) => {
            let mut result = match error {
                proc::RunError::Timeout => timed_out().with_safe("timeout", crate::upstream::inference::timeout(
                    crate::upstream::inference::Phase::OperationalCap, budget.as_secs(),
                ).safe.unwrap().1),
                proc::RunError::ProgressTimeout(clock) => timed_out().with_safe("timeout", clock.failure().safe.unwrap().1),
                _ => worker_error("Claude worker status unavailable", 502),
            }.with_usage(finish());
            result.actual_model = observed_model.lock().unwrap_or_else(|e| e.into_inner()).clone();
            return Err(result);
        }
        Err(proc::RunError::Spawn(e)) => {
            let name = if e.kind() == std::io::ErrorKind::NotFound {
                "FileNotFoundError"
            } else {
                "OSError"
            };
            return Err(not_started(
                format!("claude worker could not start ({})", name),
                503,
            ));
        }
    };
    let (data, limits) = parse_stream(&out.stdout);
    if let Some(l) = &limits {
        save_limits(l);
    }
    let result_text = data.get("result").and_then(Value::as_str);
    if !out.success() || util::truthy(util::get(&data, "is_error")) || result_text.is_none() {
        let result_s = match data.get("result") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => String::new(),
        };
        let mut code = classify(&format!("{}{}", result_s, out.stderr));
        if code.is_none()
            && limits.as_ref().and_then(|l| util::get_str(l, "status")) == Some("rejected")
        {
            code = Some(429);
        }
        let code = code.unwrap_or(502);
        // No handoff: a session-scoped progress note could leak into a later turn.
        let detail = failure_summary(out.code, &data, &out.stderr, code, limits.as_ref());
        let mut err =
            worker_error(format!("claude worker failed (status {})", code), code).with_detail(detail);
        err.safe = if matches!(code, 401 | 403 | 429 | 402) {
            crate::upstream::inference::status(code).safe
        } else if result_text.is_none() {
            Some(("incomplete_response", String::new()))
        } else {
            crate::upstream::inference::status(code).safe
        };
        err.actual_model = data["_execution_model"].as_str().map(str::to_owned)
            .or_else(|| observed_model.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if code == 429 {
            // Bench the plan until Claude's own reset, not a fixed default.
            let text = format!("{} {}", result_s, out.stderr);
            if let Some(secs) = reset_after(limits.as_ref(), &text, util::now()) {
                err.retry_after = Some((secs as u64).to_string());
            }
        }
        return Err(err.with_usage(finish()));
    }
    let session = util::get_str(&data, "session_id")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(resume);
    let max_result = util::num(util::get(&wcfg, "max_result_chars")).unwrap_or(60000.0) as usize;
    let result = util::take_chars(result_text.unwrap_or(""), max_result);
    let reply = json!({"role": "assistant", "content": result});
    let history = fingerprint(&messages);
    let reply_history = fingerprint(std::slice::from_ref(&reply));
    // Do not replay a completed, potentially side-effecting worker on a storage failure.
    if !exact {
        update_session(sid, json!({"claude_session": session, "consumed": messages.len() + 1,
            "history": history, "reply_history": reply_history, "ts": util::now_i(),
            "context_tokens": context_tokens(&out.stdout)}));
    }
    Ok(json!({
        "id": format!("chatcmpl-rw-{}", util::uuid_hex()), "object": "chat.completion",
        "created": util::now_i(), "model": "auto",
        "_execution_model": data["_execution_model"].as_str(),
        "_configured_model": (!exact && !chosen.is_empty()).then_some(chosen.as_str()),
        "choices": [{"index": 0, "message": reply, "finish_reason": "stop"}],
        "usage": finish(),
    }))
}

// Capture only sanitized counts, including on timeout before parse_stream runs.
#[derive(Default)]
struct WorkerCounters {
    last: Value,
    result: Value,
}

impl WorkerCounters {
    fn observe(&mut self, event: &Value) {
        if !event["parent_tool_use_id"].is_null() { return; }
        if event["type"] == "assistant" {
            self.last = worker_usage(&event["message"]["usage"]);
        } else if event["type"] == "result" || (event.get("type").is_none() && event.get("result").is_some()) {
            self.result = worker_usage(&event["usage"]);
        }
    }

    fn finish(self) -> Value {
        let measured = |v: &Value| v.as_object().is_some_and(|m| m.values().any(Value::is_number));
        let mut usage = self.result;
        if measured(&self.last) {
            if !measured(&usage) {
                usage = self.last.clone();
                usage["_last_only"] = json!(true);
            }
            usage["_last_step"] = self.last;
        }
        usage
    }
}

/// Only the final result is cumulative. Chat prompt tokens include both cache
/// buckets; the ledger records fresh input separately from that inclusive sum.
pub(crate) fn worker_usage(u: &Value) -> Value {
    let n = |k: &str| u[k].as_i64().filter(|v| *v >= 0);
    let input = n("input_tokens");
    let read = n("cache_read_input_tokens");
    let write = n("cache_creation_input_tokens");
    let output = n("output_tokens");
    let prompt = input.and_then(|i| i.checked_add(read?)?.checked_add(write?));
    json!({
        "input_tokens": input, "cache_read_tokens": read, "cache_write_tokens": write,
        "prompt_tokens": prompt, "completion_tokens": output,
        "raw_total_tokens": n("total_tokens"),
        "total_tokens": n("total_tokens").or_else(|| prompt.and_then(|p| p.checked_add(output?))),
    })
}

/// Diagnostic one-liner for a failed run (dashboard Activity details).
pub fn failure_summary(
    returncode: Option<i32>,
    data: &Value,
    stderr: &str,
    code: u16,
    limits: Option<&Value>,
) -> String {
    let rc = returncode
        .map(|c| c.to_string())
        .unwrap_or_else(|| "None".into());
    let mut parts = vec![format!(
        "claude worker failed (status {}, exit {})",
        code, rc
    )];
    for key in ["subtype", "terminal_reason", "stop_reason"] {
        let v = util::get(data, key);
        if util::truthy(v) {
            parts.push(format!(
                "{}={}",
                key,
                v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string())
            ));
        }
    }
    if let Some(turns) = data.get("num_turns").filter(|v| !v.is_null()) {
        parts.push(format!("turns={}", turns));
    }
    if let Some(status) = limits
        .and_then(|l| util::get_str(l, "status"))
        .filter(|s| !s.is_empty() && *s != "allowed")
    {
        parts.push(format!("rate_limit={}", status));
    }
    let result = util::get_str(data, "result").unwrap_or("");
    if util::truthy(util::get(data, "is_error")) && !result.trim().is_empty() {
        parts.push(format!(
            "error: {}",
            util::take_chars(&util::squash_ws(result), 400)
        ));
    } else if !util::truthy(data) {
        parts.push("no result event in Claude Code output".into());
    }
    let squashed = util::squash_ws(stderr);
    let chars: Vec<char> = squashed.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(400)..].iter().collect();
    if !tail.is_empty() {
        parts.push(format!("stderr: {}", tail));
    }
    parts.join("; ")
}

fn window_label(key: &str) -> String {
    match key {
        "five_hour" => "Claude 5h".into(),
        "seven_day" => "Claude weekly".into(),
        "seven_day_opus" => "Claude weekly (Opus)".into(),
        "seven_day_sonnet" => "Claude weekly (Sonnet)".into(),
        other => format!("Claude {}", other.replace('_', " ")),
    }
}

/// Build only tool lifecycle metadata. Correlation IDs stay private to this
/// CLI invocation; results can arrive out of order or without a matching call.
#[cfg(test)]
fn live_event_from_line(line: &str, pending: &mut HashMap<String, String>) -> Option<Value> {
    live_event(&serde_json::from_str::<Value>(line).ok()?, pending)
}

fn live_event(event: &Value, pending: &mut HashMap<String, String>) -> Option<Value> {
    let blocks = event["message"]["content"].as_array()?;
    match event["type"].as_str()? {
        "assistant" => {
            let mut parts = Vec::new();
            for block in blocks.iter().filter(|b| b["type"] == "tool_use") {
                let name = live_events::tool_name(block["name"].as_str().unwrap_or(""));
                if let Some(id) = block["id"].as_str().filter(|s| !s.is_empty()) {
                    pending.insert(id.to_owned(), name.to_owned());
                }
                parts.push(json!({"type": "tool_call", "name": name}));
            }
            (!parts.is_empty()).then(|| json!({"parts": parts}))
        }
        "user" => {
            let mut results = Vec::new();
            for block in blocks.iter().filter(|b| b["type"] == "tool_result") {
                let name = block["tool_use_id"].as_str().and_then(|id| pending.remove(id));
                results.push(json!({
                    "name": name.as_deref().unwrap_or("tool"),
                    "is_error": block["is_error"] == true,
                }));
            }
            (!results.is_empty()).then(|| json!({"tool_results": results}))
        }
        _ => None,
    }
}

/// Keep interrupted-worker handoffs subject to the same metadata-only policy.
#[cfg(test)]
pub fn progress_digest(stdout: &str) -> String {
    let mut lines = Vec::new();
    let mut pending = HashMap::new();
    for line in stdout.lines() {
        let Some(ev) = live_event_from_line(line, &mut pending) else { continue };
        for call in ev["parts"].as_array().into_iter().flatten() {
            lines.push(format!("- started {}", call["name"].as_str().unwrap_or("tool")));
        }
        for result in ev["tool_results"].as_array().into_iter().flatten() {
            let status = if result["is_error"] == true { "failed" } else { "finished" };
            lines.push(format!("  {}: {status}", result["name"].as_str().unwrap_or("tool")));
        }
    }
    let keep = lines.len().saturating_sub(60);
    clip(&lines[keep..].join("\n"), 8000)
}

fn valid_model(m: &str) -> bool {
    m.starts_with("claude-") && m != PROVIDER && m.len() > 7 && m.len() <= 128
        && m.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

/// Context size of the session after the run: the last top-level assistant call's input
/// (fresh + cache read + cache creation). The result event's usage is summed over all calls,
/// so it would overstate the context.
pub fn context_tokens(text: &str) -> i64 {
    let mut last = 0;
    for line in text.lines().map(str::trim).filter(|l| l.starts_with('{')) {
        let Ok(ev) = serde_json::from_str::<Value>(line) else { continue };
        if ev["type"] != "assistant" || !ev["parent_tool_use_id"].is_null() {
            continue;
        }
        let u = &ev["message"]["usage"];
        let n = |k: &str| util::num(&u[k]).unwrap_or(0.0) as i64;
        let total = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
        if total > 0 {
            last = total;
        }
    }
    last
}

/// (final result event, latest rate-limit info) from `stream-json` output.
pub fn parse_stream(text: &str) -> (Value, Option<Value>) {
    let mut result = json!({});
    let mut assistant_model = None;
    let mut limits = None;
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !event.is_object() {
            continue;
        }
        let kind = event.get("type");
        if event["type"] == "assistant" && event["parent_tool_use_id"].is_null() {
            assistant_model = event.pointer("/message/model").and_then(Value::as_str)
                .filter(|m| valid_model(m)).map(str::to_owned);
        }
        if kind.and_then(Value::as_str) == Some("rate_limit_event")
            && util::get(&event, "rate_limit_info").is_object()
        {
            limits = Some(event["rate_limit_info"].clone());
        } else if kind.and_then(Value::as_str) == Some("result")
            || (event.get("result").is_some() && kind.is_none())
        {
            result = event;
            let actual = assistant_model.take().or_else(|| {
                let usage = result.get("modelUsage")?.as_object()?;
                if usage.len() != 1 { return None; }
                usage.keys().next().filter(|m| valid_model(m)).cloned()
            });
            result["_execution_model"] = json!(actual);
        }
    }
    (result, limits)
}

/// Seconds until the Claude limit that rejected a run resets (plus a short grace),
/// if known. Prefers the stream's own `resetsAt`; falls back to Claude's
/// "resets 6:50pm (Zone)" text, read in the host's local time.
pub fn reset_after(limits: Option<&Value>, text: &str, now: f64) -> Option<f64> {
    let epoch = |v: &Value| util::num(v).map(|n| if n > 1e12 { n / 1000.0 } else { n });
    let mut best: Option<f64> = None;
    let mut take = |t: Option<f64>| {
        if let Some(t) = t.filter(|t| *t > now) {
            best = Some(best.map_or(t, |b| b.max(t)));
        }
    };
    if let Some(l) = limits {
        if util::get_str(l, "status") == Some("rejected") {
            take(epoch(util::get(l, "resetsAt")));
        }
        for win in util::get(l, "unifiedWindows").as_object().into_iter().flatten().map(|(_, w)| w) {
            if util::get_str(win, "status") == Some("rejected") {
                take(epoch(util::get(win, "resetsAt")));
            }
        }
    }
    let secs = match best {
        Some(t) => t - now,
        None => clock_reset_after(text, chrono::Local::now())?,
    };
    Some(secs.min(8.0 * 86400.0) + 30.0)
}

fn clock_reset_after<Tz: chrono::TimeZone>(text: &str, now: chrono::DateTime<Tz>) -> Option<f64> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?i)resets\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*([ap]m)\b").expect("regex")
    });
    let c = re.captures(text)?;
    let hour: u32 = c[1].parse().ok()?;
    let minute: u32 = match c.get(2) {
        Some(m) => m.as_str().parse().ok()?,
        None => 0,
    };
    if hour == 0 || hour > 12 || minute > 59 {
        return None;
    }
    let hour = hour % 12 + if c[3].eq_ignore_ascii_case("pm") { 12 } else { 0 };
    let local = now.naive_local();
    let mut at = local.date().and_time(chrono::NaiveTime::from_hms_opt(hour, minute, 0)?);
    if at <= local {
        at += chrono::Duration::days(1);
    }
    Some((at - local).num_seconds() as f64)
}

fn limits_file() -> PathBuf {
    paths::var_dir().join("claude_limits.json")
}

fn save_limits(info: &Value) {
    let mut windows = Vec::new();
    for (key, win) in util::get(info, "unifiedWindows")
        .as_object()
        .into_iter()
        .flatten()
    {
        if !win.is_object() {
            continue;
        }
        if let Some(util_v) = util::num(util::get(win, "utilization")) {
            windows.push(json!({
                "label": window_label(key),
                "used_percent": util::round_to(util_v * 100.0, 1),
                "reset_at": util::get(win, "resetsAt"),
                "status": util::get(win, "status"),
            }));
        }
    }
    if windows.is_empty() {
        return;
    }
    let payload = json!({"observed_at": util::now_i(), "status": util::get(info, "status"), "windows": windows});
    let _ = util::replace_write(&limits_file(), payload.to_string().as_bytes(), None);
}

/// Windows observed on the most recent worker run (not a live query).
pub fn last_limits() -> Option<Value> {
    let data = util::read_json(&limits_file())?;
    let observed = util::get(&data, "observed_at").clone();
    let observed_n = util::num(&observed).unwrap_or(0.0);
    if util::now() - observed_n > 7.0 * 86400.0 {
        return None;
    }
    let windows: Vec<Value> = util::get(&data, "windows")
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            util::merged(
                w,
                vec![(
                    "observed_at",
                    if observed.is_null() {
                        json!(0)
                    } else {
                        observed.clone()
                    },
                )],
            )
        })
        .collect();
    Some(Value::Array(windows))
}

#[cfg(test)]
mod tests {
    fn preflight_fixture(exact: bool, mode: &str, timeout: f64) -> (Result<Value, Failure>, String, Duration) {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("claude-fixture");
        std::fs::write(dir.path().join("mode"), mode).unwrap();
        std::fs::write(&cli, r#"#!/bin/sh
set -eu
mode=$(/bin/cat mode)
if [ "$2" = 'Reply OK' ]; then
    [ "$#" = 7 ] && [ "$3" = --output-format ] && [ "$4" = json ] &&
        [ "$5" = --tools ] && [ -z "$6" ] && [ "$7" = --no-session-persistence ] || exit 2
    printf 'probe\n' >> calls
    case "$mode" in
        billing) printf '%s\n' "{\"type\":\"result\",\"is_error\":true,\"result\":\"Claude Code can't use your Claude subscription; payment is past due\"}"; exit 1 ;;
        probe-malformed) printf 'invalid JSON\n'; exit 0 ;;
        probe-timeout) exec /bin/sleep 6 ;;
        probe-pipes) /bin/sleep 6 & ;;
        shared) /bin/sleep 1.1 ;;
    esac
    printf '%s\n' '{"type":"result","is_error":false,"result":"OK"}'
else
    [ "$2" = --output-format ] && [ "$3" = stream-json ] || exit 2
    printf 'job\n' >> calls
    [ "$(/bin/cat)" = 'USER: Finish the task' ] || exit 2
    case "$mode" in
        job-malformed) printf 'invalid JSON\n'; exit 0 ;;
        shared) /bin/sleep 1.9 ;;
    esac
    printf '%s\n' '{"type":"result","is_error":false,"result":"done"}'
fi
"#).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cfg = json!({"claude_worker": {
            "enabled": true, "binary": cli, "workdir": dir.path(),
            "install_skills": false, "timeout_seconds": timeout,
        }});
        let body = json!({"messages":[{"role":"user","content":"Finish the task"}]});
        let sid = util::uuid_hex();
        let start = Instant::now();
        let result = if exact {
            complete_exact(&body, "claude-test", &sid, &cfg)
        } else {
            complete(&body, "claude-test", &sid, &cfg, &mut false)
        };
        let elapsed = start.elapsed();
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
        (result, calls, elapsed)
    }

    #[test]
    fn preflight_and_job_share_timeout() {
        let mut unexpected = Vec::new();
        for exact in [false, true] {
            for (mode, timeout, expected_calls) in [
                ("zero", 0.0, ""),
                // Leave time for the fake CLI to start under parallel test load.
                // Its six-second sleep must still exceed the request deadline.
                ("probe-timeout", 1.5, "probe\n"),
                ("probe-pipes", 1.5, "probe\n"),
                // The 1.1 s probe leaves 1.1 s for process overhead and job startup.
                // The 1.9 s job still times out only when it shares the deadline.
                ("shared", 2.2, "probe\njob\n"),
            ] {
                let (result, calls, elapsed) = preflight_fixture(exact, mode, timeout);
                let outcome = result.as_ref().err().map(|e| (e.status, e.kind));
                eprintln!("exact={exact} {mode}: {elapsed:?}, {calls:?}, {outcome:?}");
                if calls != expected_calls
                    || outcome != Some((Some(504), Kind::WorkerOutcomeUnknown))
                    || elapsed > Duration::from_secs_f64(timeout + 0.7)
                {
                    unexpected.push((exact, mode, calls, outcome, elapsed));
                }
            }
        }
        assert!(unexpected.is_empty(), "{unexpected:?}");
    }

    #[test]
    fn preflight_preserves_billing_and_single_job_outcomes() {
        for exact in [false, true] {
            for (mode, status, expected_calls) in [
                ("billing", 402, "probe\n"),
                ("job-malformed", 502, "probe\njob\n"),
                ("probe-malformed", 200, "probe\njob\n"),
                ("success", 200, "probe\njob\n"),
            ] {
                let (result, calls, _) = preflight_fixture(exact, mode, 2.0);
                assert_eq!(calls, expected_calls, "exact={exact} {mode}");
                match status {
                    200 => assert_eq!(result.unwrap()["choices"][0]["message"]["content"], "done"),
                    _ => {
                        let err = result.unwrap_err();
                        assert_eq!(err.status, Some(status));
                        assert_eq!(err.kind, if status == 402 { Kind::WorkerNotStarted } else { Kind::WorkerOutcomeUnknown });
                    }
                }
            }
        }
    }

    #[test]
    fn billing_preflight_requires_explicit_provider_error() {
        let msg = "Claude Code can't use your Claude subscription, usually because a payment is past due";
        assert!(super::billing_rejected(&serde_json::json!({"type":"result","is_error":true,"result":msg})));
        assert!(!super::billing_rejected(&serde_json::json!({"type":"result","is_error":false,"result":msg})));
        assert!(!super::billing_rejected(&serde_json::json!({"type":"result","is_error":true,"result":"temporary error"})));
        assert!(!super::billing_rejected(&serde_json::json!({"type":"assistant","is_error":true,"result":msg})));
    }
    #[test]
    fn storage_faults() {
        // Child process isolates var_dir, counters and actual warning output.
        if std::env::var_os("RW_STORAGE_TEST_CHILD").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", concat!(module_path!(), "::storage_faults").split_once("::").unwrap().1, "--nocapture"])
                .env("RW_STORAGE_TEST_CHILD", "1")
                .output().unwrap();
            let log = String::from_utf8(out.stderr).unwrap();
            assert!(out.status.success(), "{log}");
            for op in ["session_write", "journal_write"] {
                for class in ["ENOSPC", "EROFS"] {
                    assert!(log.contains(&format!("op={op} error={class} ")), "{log}");
                }
            }
            assert!(!log.contains("CANARY") && !log.contains('/'));
            assert!(!log.contains(&util::sha256_hex(b"CANARY")));
            eprint!("{log}");
            return;
        }
        use std::fs;
        let dir = tempfile::Builder::new().prefix("CANARY").tempdir().unwrap();
        std::env::set_var("ROUTEWISE_VAR_DIR", dir.path());
        assert_eq!(paths::var_dir(), dir.path());
        let sid = "CANARY";
        let entry = |id: &str| json!({"claude_session":id, "ts":util::now_i()});
        update_session(sid, entry("CANARY-old"));
        live_events::claude(sid, "turn_start", json!({}));
        let original = fs::read(state_file()).unwrap();
        let journal = fs::read(live_events::file_for(sid)).unwrap();
        let turn = live_events::StreamTurn::new(sid, "storage-fault".into());
        let mut seen = 0;
        for (n, errno) in [(1, libc::ENOSPC), (2, libc::EROFS)] {
            util::WRITE_FAULT.with(|f| f.set(Some(errno)));
            update_session(sid, entry("CANARY-new"));
            util::WRITE_FAULT.with(|f| f.set(Some(errno)));
            live_events::with_context(Some(turn.clone()), || {
                live_events::codex(sid, "turn_start", json!({}));
            });
            assert!(turn.progress(&mut seen).is_empty());
            assert_eq!(seen, 0);
            assert_eq!(fs::read(state_file()).unwrap(), original);
            assert_eq!(fs::read(live_events::file_for(sid)).unwrap(), journal);
            assert_eq!(load().unwrap()[sid]["claude_session"], "CANARY-old");
            assert_eq!(fs::read_dir(paths::var_dir()).unwrap().count(), 3);
            assert_eq!(storage::health()["session_write_errors_total"], n);
            assert_eq!(storage::health()["journal_write_errors_total"], n);
        }
        update_session(sid, entry("recovered"));
        live_events::claude(sid, "done", json!({}));
        assert_eq!(load().unwrap()[sid]["claude_session"], "recovered");
        assert_eq!(live_events::read(sid, 0)["events"].as_array().unwrap().len(), 2);
        live_events::with_context(Some(turn.clone()), || {
            live_events::codex(sid, "turn_start", json!({}));
        });
        assert_eq!(turn.progress(&mut seen), ["Codex · working\n"]);
        assert!(turn.progress(&mut seen).is_empty());
        fs::write(state_file(), b"{CANARY").unwrap();
        update_session(sid, entry("ignored"));
        assert_eq!(fs::read(state_file()).unwrap(), b"{CANARY");
        assert_eq!(storage::health()["session_read_errors_total"], 1);
    }

    #[test]
    fn history_detects_edits_through_the_end_of_each_message() {
        for n in [200, 201, 4096] {
            let prefix = format!("{} FACT=", "x".repeat(n - 7));
            let before = json!({"role":"user", "content":format!("{prefix}A")});
            let after = json!({"role":"user", "content":format!("{prefix}B")});
            assert_ne!(fingerprint(&[before]), fingerprint(&[after]), "position {n}");
        }
        for role in ["system", "developer", "assistant", "tool"] {
            let mut messages = [
                json!({"role":"user", "content":"start"}),
                json!({"role":role, "content":[{"type":"text", "text":"ü".repeat(300)},
                                               {"type":"text", "text":"A"}]}),
            ];
            let saved = fingerprint(&messages);
            messages[1]["content"][1]["text"] = json!("B");
            assert_ne!(saved, fingerprint(&messages), "role {role}");
        }
    }

    #[test]
    fn resume_checks_the_consumed_prefix_including_the_returned_reply() {
        let mut messages = [
            json!({"role":"user", "content":format!("{} FACT=A", "x".repeat(4089))}),
            json!({"role":"assistant", "content":"ACK-1"}),
            json!({"role":"user", "content":"NEXT"}),
        ];
        let state = json!({
            "claude_session":"fixture-1", "consumed":2,
            "history":fingerprint(&messages[..1]), "reply_history":fingerprint(&messages[1..2]),
        });
        let (_, start) = resume_point(&state, &messages).unwrap();
        assert_eq!(render(&messages, start, 10000), "USER: NEXT");
        assert!(resume_point(&state, &messages[..1]).is_none());
        messages[1]["content"] = json!("ACK-B");
        assert!(resume_point(&state, &messages).is_none());
        messages[1] = messages[2].clone();
        assert_eq!(resume_point(&state, &messages[..2]), Some(("fixture-1".into(), 1)));
        messages[0]["content"] = json!(format!("{} FACT=B", "x".repeat(4089)));
        assert!(resume_point(&state, &messages[..2]).is_none());
    }

    #[test]
    fn legacy_history_cannot_authorize_resume() {
        let messages = [
            json!({"role":"user", "content":"x".repeat(201)}),
            json!({"role":"assistant", "content":"ACK-1"}),
            json!({"role":"user", "content":"NEXT"}),
        ];
        let mut state = json!({"claude_session":"old", "consumed":2});
        assert!(resume_point(&state, &messages).is_none());
        let prefix = json!([["user", "x".repeat(200)]]);
        state["history"] = json!(util::sha256_hex(util::py_dumps(&prefix, false, false).as_bytes()));
        assert!(resume_point(&state, &messages).is_none());
    }

    #[test]
    fn history_detects_changes_in_tool_arguments() {
        let mut message = json!({"role":"assistant", "tool_calls":[{
            "function":{"name":"lookup", "arguments":format!("{}A", "x".repeat(4096))}
        }]});
        let original = fingerprint(std::slice::from_ref(&message));
        message["tool_calls"][0]["function"]["arguments"] = json!(format!("{}B", "x".repeat(4096)));
        assert_ne!(original, fingerprint(&[message]));
    }

    #[test]
    fn inline_image_stdin_skips_consumed_history() {
        let msgs = vec![json!({"role":"user","content":[{"type":"image_url","image_url":"https://example.org/a"}]}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]})];
        let mut args = Vec::new();
        assert!(worker_input(&msgs, String::new(), &mut args).is_err());
        assert_ne!(fingerprint(&msgs[..1]), fingerprint(&msgs[1..]));
        let line = worker_input(&msgs[1..], String::new(), &mut args).unwrap();
        assert_eq!(args, ["--input-format", "stream-json"]);
        assert!(line.ends_with('\n') && line.lines().count() == 1);
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["type"], "user");
        assert_eq!(event["message"]["role"], "user");
        assert_eq!(event["message"]["content"][0]["source"]["data"], "AAAA");
        args.clear();
        assert_eq!(worker_input(&[], "plain".into(), &mut args).unwrap(), "plain");
        assert!(args.is_empty());
    }

    #[test]
    fn client_scope_checks_local_references_without_reading_history_as_instructions() {
        let mut body = json!({"messages":[
            {"role":"system","content":"mcp__old__unused /Users/old"},
            {"role":"user","content":"Read /Volumes/old"},
            {"role":"user","content":"Work in the VM"}
        ]});
        assert_eq!(requires_client(&body), Ok(false));
        body["tools"] = json!([{"type":"function","function":{"name":"unrelated"}}]);
        body["messages"][2]["content"] = json!([{"type":"text","text":"Use `mcp__local__missing`"}]);
        assert!(requires_client(&body).is_err());
        body["tools"][0]["function"]["name"] = json!("mcp__local__missing");
        assert_eq!(requires_client(&body), Ok(true));
        let failure = complete(&body, "", "client", &json!({}), &mut false).unwrap_err();
        assert_eq!(failure.status, Some(400));
        assert_eq!(failure.message, CLIENT_ONLY);
    }

    #[test]
    fn skill_bridge_roundtrip_is_not_an_action_but_other_results_stay_on_client() {
        let mut body = json!({"messages":[{"role":"user","content":"Work in VM"},
          {"role":"assistant","tool_calls":[{"id":"s","type":"function","function":{"name":"skill_view","arguments":"{\"name\":\"demo\"}"}}]},
          {"role":"tool","tool_call_id":"s","content":"doc"}],
          "tools":[{"type":"function","function":{"name":"skill_view"}}]});
        assert_eq!(requires_client(&body), Ok(false));
        body["messages"][1]["tool_calls"][0]["function"]["name"] = json!("read_file");
        assert_eq!(requires_client(&body), Ok(true));
        body["tools"] = json!([]);
        assert_eq!(requires_client(&body), Ok(true));
    }

    #[test]
    fn reset_after_prefers_stream_reset_time() {
        let now = 1_000_000.0;
        let l = json!({"status": "rejected", "unifiedWindows": {
            "five_hour": {"status": "rejected", "resetsAt": 1_003_600, "utilization": 1.0},
            "seven_day": {"status": "allowed", "resetsAt": 1_500_000, "utilization": 0.8}}});
        assert_eq!(reset_after(Some(&l), "resets 6:50pm (Europe/Istanbul)", now), Some(3630.0));
        // Millisecond epochs are accepted too.
        let ms = json!({"status": "rejected", "resetsAt": 1_797_000_600_000u64});
        assert_eq!(reset_after(Some(&ms), "", 1_797_000_000.0), Some(630.0));
        // Unknown everywhere: caller keeps its default backoff.
        assert_eq!(reset_after(Some(&json!({"status": "rejected"})), "boom", now), None);
    }

    #[test]
    fn reset_after_reads_claude_clock_text() {
        use chrono::TimeZone;
        let tz = chrono::FixedOffset::east_opt(3 * 3600).unwrap();
        let now = tz.with_ymd_and_hms(2026, 12, 13, 18, 46, 0).unwrap();
        let t = "You've hit your 5-hour limit \u{b7} resets 6:50pm (Europe/Istanbul)";
        assert_eq!(clock_reset_after(t, now), Some(240.0));
        // Already past today: next day.
        assert_eq!(clock_reset_after("resets 4am (Europe/Istanbul)", now), Some((9 * 3600 + 14 * 60) as f64));
        assert_eq!(clock_reset_after("resets 12am", now), Some((5 * 3600 + 14 * 60) as f64));
        assert_eq!(clock_reset_after("no reset here", now), None);
    }

    use super::*;

    #[test]
    fn render_marks_roles_and_system() {
        let msgs = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "do it"}),
        ];
        let out = render(&msgs, 0, 10000);
        assert!(out.starts_with("SUPERVISOR'S SYSTEM PROMPT"));
        assert!(out.ends_with("USER: do it"));
    }

    #[test]
    fn render_drops_old_messages_over_limit() {
        let mut msgs = vec![json!({"role": "user", "content": "first"})];
        for i in 0..50 {
            msgs.push(
                json!({"role": "assistant", "content": format!("{} {}", i, "x".repeat(200))}),
            );
        }
        msgs.push(json!({"role": "user", "content": "last"}));
        let out = render(&msgs, 0, 2000);
        assert!(out.contains("USER: first"));
        assert!(out.contains("earlier messages omitted"));
        assert!(out.ends_with("USER: last"));
    }

    #[test]
    fn clip_keeps_head_and_tail() {
        let s = "a".repeat(100) + &"b".repeat(100);
        let c = clip(&s, 100);
        assert!(
            c.starts_with("aaaa") && c.ends_with("bbbb") && c.contains("150 characters omitted")
        );
    }

    #[test]
    fn stream_execution_model() {
        let (r, _) = parse_stream(r#"{"type":"assistant","message":{"model":"claude-opus-5-5"}}
{"type":"assistant","parent_tool_use_id":"sub","message":{"model":"claude-haiku-5-5"}}
{"type":"result","modelUsage":{"claude-haiku-5-5":{},"claude-opus-5-5":{}}}"#);
        assert_eq!(r["_execution_model"], "claude-opus-5-5");
        let (single, _) = parse_stream(r#"{"type":"result","modelUsage":{"claude-sonnet-5-5":{}}}"#);
        assert_eq!(single["_execution_model"], "claude-sonnet-5-5");
        let (mixed, _) = parse_stream(r#"{"type":"result","modelUsage":{"claude-a":{},"claude-b":{}}}"#);
        assert!(mixed["_execution_model"].is_null());
    }

    #[test]
    fn stream_parsing() {
        let text = "{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"allowed\"}}\n{\"type\":\"result\",\"result\":\"ok\",\"session_id\":\"s\"}";
        let (r, l) = parse_stream(text);
        assert_eq!(r["result"], "ok");
        assert_eq!(l.unwrap()["status"], "allowed");
    }

    #[test]
    fn named_progress_claude() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Skill"},{"type":"tool_use","id":"b","name":"Bash"}]}}"#;
        let mut pending = HashMap::new();
        live_event_from_line(line, &mut pending).unwrap();
        let results = live_event_from_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true},{"type":"tool_result","tool_use_id":"a"}]}}"#,
            &mut pending,
        ).unwrap();
        let sid = util::uuid_hex();
        live_events::claude(&sid, "stream", results);
        let page = live_events::read(&sid, 0);
        assert_eq!(live_events::render(&page["events"][0]).unwrap(), "  ↳ Bash · failed\n  ↳ Skill · finished\n");
        assert!(pending.is_empty());
        let _ = std::fs::remove_file(live_events::file_for(&sid));
    }

    #[test]
    fn assistant_tool_use_becomes_live_event() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}"#;
        let ev = live_event_from_line(line, &mut HashMap::new()).expect("event");
        let parts = util::get(&ev, "parts").as_array().cloned().unwrap_or_default();
        assert_eq!(parts.len(), 1);
        assert_eq!(util::get_str(&parts[0], "type"), Some("tool_call"));
        assert_eq!(util::get_str(&parts[0], "name"), Some("Bash"));
    }

    #[test]
    fn non_tool_lines_are_not_live_events() {
        for line in [
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"PRIVATE_MARK"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"TEXT_MARK"}]}}"#,
            r#"{"type":"system","subtype":"PRIVATE_MARK"}"#,
            r#"{"type":"rate_limit_event"}"#,
            r#"{"type":"result","result":"FINAL_MARK"}"#,
        ] {
            assert!(live_event_from_line(line, &mut HashMap::new()).is_none());
        }
    }

    #[test]
    fn error_retains_only_last_top_level_step_without_result_usage() {
        let mut counts = WorkerCounters::default();
        for event in [json!({"type":"assistant","message":{"usage":{"input_tokens":8}}}),
            json!({"type":"assistant","message":{"usage":{"output_tokens":0}}}),
            json!({"type":"assistant","parent_tool_use_id":"child","message":{"usage":{"input_tokens":99}}}),
            json!({"type":"result","is_error":true})] {
            counts.observe(&event);
        }
        let usage = counts.finish();
        assert_eq!(usage["_last_only"], true);
        assert_eq!(usage["completion_tokens"], 0);
        assert!(usage["input_tokens"].is_null());
    }

    #[test]
    fn usage_keeps_partial_counters_without_inventing_totals() {
        let usage = worker_usage(&json!({"input_tokens":3,"cache_read_input_tokens":0,
            "output_tokens":-1}));
        assert_eq!(usage["input_tokens"], 3);
        assert_eq!(usage["cache_read_tokens"], 0);
        assert!(usage["cache_write_tokens"].is_null());
        assert!(usage["completion_tokens"].is_null());
        assert!(usage["prompt_tokens"].is_null() && usage["total_tokens"].is_null());
    }

    #[test]
    fn context_tokens_uses_last_top_level_call() {
        let out = [
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"usage":{"input_tokens":10,"cache_read_input_tokens":1000}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"usage":{"input_tokens":99999}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"usage":{"input_tokens":5,"cache_read_input_tokens":2000,"cache_creation_input_tokens":300}}}"#,
            r#"{"type":"result","result":"ok","usage":{"input_tokens":50000}}"#,
        ]
        .join("\n");
        assert_eq!(context_tokens(&out), 2305);
        assert_eq!(context_tokens("not json"), 0);
    }

    #[test]
    fn claude_live_metadata_only() {
        let calls = json!({"type":"assistant","message":{"content":[
            {"type":"thinking","thinking":"PRIVATE_MARK"},
            {"type":"text","text":"TEXT_MARK"},
            {"type":"tool_use","id":"ID_MARK","name":"Read","input":{"path":"ARG_MARK"}},
            {"type":"tool_use","id":"b","name":"NAME_MARK"}
        ]}}).to_string();
        let results = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"b","is_error":true,"content":"RESULT_MARK"},
            {"type":"tool_result","tool_use_id":"ID_MARK","content":[{"text":"NESTED_MARK"}]}
        ]}}).to_string();
        let mut pending = HashMap::new();
        let sid = util::uuid_hex();
        let mut events = Vec::new();
        for line in [&calls, &results] {
            let event = live_event_from_line(line, &mut pending).unwrap();
            events.push(event.clone());
            live_events::claude(&sid, "stream", event);
        }
        let path = live_events::file_for(&sid);
        let journal = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let digest = progress_digest(&[calls, results].join("\n"));
        for (stage, text) in [("journal", journal), ("live", json!(events).to_string()), ("digest", digest)] {
            assert_eq!(text.matches("_MARK").count(), 0, "{stage}");
            assert!(text.contains("Read"));
        }
        assert_eq!(events[0], json!({"parts":[
            {"type":"tool_call","name":"Read"}, {"type":"tool_call","name":"tool"}
        ]}));
        assert_eq!(events[1], json!({"tool_results":[
            {"name":"tool","is_error":true}, {"name":"Read","is_error":false}
        ]}));
    }

    #[test]
    fn non_json_lines_are_skipped() {
        let mut pending = HashMap::new();
        assert!(live_event_from_line("not json", &mut pending).is_none());
        assert!(live_event_from_line("{\"type\":\"other\"}", &mut pending).is_none());
    }}

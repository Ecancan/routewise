//! Claude Code as a steerable worker behind Routewise.
//!
//! Not a Chat Completions transport: the unmodified `claude` binary, signed in
//! on this host by the account owner, runs the task with its own tools in a
//! dedicated workspace and its final report comes back as an assistant message.
//! No OAuth token is read, copied or forwarded; only the binary is executed.

use crate::http::{Failure, Kind};
use crate::{live_events, paths, proc, skill_bridge, util};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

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
    Failure::new("ClaudeWorkerError", Kind::Other, message).with_status(Some(status))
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

fn load() -> Map<String, Value> {
    util::read_json(&state_file())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn save(data: &Map<String, Value>) {
    let _ = util::replace_write(
        &state_file(),
        Value::Object(data.clone()).to_string().as_bytes(),
        Some(0o600),
    );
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
        .filter(|m| !matches!(util::str_or(m, "role", ""), "system" | "developer"))
        .map(|m| {
            let mut entry = vec![m["role"].clone(), json!(util::take_chars(text(m).trim(), 200))];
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
pub fn complete(body: &Value, model: &str, sid: &str, cfg: &Value) -> Result<Value, Failure> {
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
    let outcome = run(&body, model, sid, cfg);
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
                .and_then(crate::apikey::image_block)
                .ok_or_else(|| worker_error("Claude Code requires a valid inline base64 PNG, JPEG, GIF or WebP image", 400))?;
            blocks.push(block);
        }
    }
    if blocks.is_empty() {
        if prompt.trim().is_empty() {
            return Err(worker_error("nothing to send to claude worker", 400));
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

fn run(body: &Value, model: &str, sid: &str, cfg: &Value) -> Result<Value, Failure> {
    let wcfg = config(cfg);
    if !util::truthy(util::get(&wcfg, "enabled")) {
        return Err(worker_error("claude worker disabled", 403));
    }
    let exe = binary_path(&wcfg).ok_or_else(|| worker_error("claude binary not found", 503))?;
    let messages: Vec<Value> = util::get(body, "messages")
        .as_array()
        .cloned()
        .unwrap_or_default();
    let state = {
        let _g = state_lock().lock();
        load().get(sid).cloned().unwrap_or_else(|| json!({}))
    };
    let mut resume = util::get_str(&state, "claude_session")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut consumed = if resume.is_some() {
        util::num(util::get(&state, "consumed")).unwrap_or(0.0) as usize
    } else {
        0
    };
    let sent = consumed.saturating_sub(1);
    let history = util::get_str(&state, "history").unwrap_or("");
    if consumed > messages.len()
        || (resume.is_some()
            && !history.is_empty()
            && history != fingerprint(&messages[..sent.min(messages.len())]))
    {
        resume = None;
        consumed = 0;
    } else if resume.is_some()
        && consumed > 0
        && util::get_str(&messages[consumed - 1], "role") != Some("assistant")
    {
        consumed -= 1;
    }
    // The worker's own session (with all its tool work) is over the context threshold:
    // continue in a fresh Claude session seeded with the (already compacted) transcript.
    let session_tokens = util::num(util::get(&state, "context_tokens")).unwrap_or(0.0) as usize;
    let window_model = match util::str_or(&wcfg, "model", "") {
        "" => model,
        m => m,
    };
    let mut rotated = false;
    if resume.is_some() && crate::compaction::worker_should_rotate(cfg, window_model, session_tokens) {
        crate::info!(
            "routewise.compaction",
            "session={} claude worker session at ~{} tokens is over the context threshold; starting a fresh session",
            sid,
            session_tokens
        );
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
    if !allowed.is_empty() {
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
    let spec = proc::Spec {
        program: &exe,
        args,
        stdin: Some(prompt),
        cwd: Some(&workdir),
        env: Some(env),
        timeout: Duration::from_secs_f64(timeout),
    };
    // The line callback runs on a reader thread; carry the caller's turn tag across.
    let turn = live_events::current_turn();
    let mut pending = std::collections::HashMap::new();
    let out = match proc::run_live(spec, &mut |line| {
        if let Some(mut ev) = live_event_from_line(line) {
            pair_tools(&mut ev, &mut pending);
            live_events::with_turn(turn.clone(), || live_events::claude(sid, "stream", ev));
        }
    }) {
        Ok(o) => o,
        Err(proc::RunError::Timeout) => {
            return Err(worker_error(
                format!("claude worker timed out after {}s", timeout as i64),
                504,
            ))
        }
        Err(proc::RunError::Spawn(e)) => {
            let name = if e.kind() == std::io::ErrorKind::NotFound {
                "FileNotFoundError"
            } else {
                "OSError"
            };
            return Err(worker_error(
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
        crate::handoff::note_progress(sid, &progress_digest(&out.stdout));
        let detail = failure_summary(out.code, &data, &out.stderr, code, limits.as_ref());
        let mut err =
            worker_error(format!("claude worker failed (status {})", code), code).with_detail(detail);
        if code == 429 {
            // Bench the plan until Claude's own reset, not a fixed default.
            let text = format!("{} {}", result_s, out.stderr);
            if let Some(secs) = reset_after(limits.as_ref(), &text, util::now()) {
                err.retry_after = Some((secs as u64).to_string());
            }
        }
        return Err(err);
    }
    let session = util::get_str(&data, "session_id")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(resume);
    let max_result = util::num(util::get(&wcfg, "max_result_chars")).unwrap_or(60000.0) as usize;
    let result = util::take_chars(result_text.unwrap_or(""), max_result);
    {
        let _g = state_lock().lock();
        let mut db = load();
        db.insert(
            sid.to_string(),
            json!({"claude_session": session, "consumed": messages.len() + 1,
                   "history": fingerprint(&messages), "ts": util::now_i(),
                   "context_tokens": context_tokens(&out.stdout)}),
        );
        let now = util::now();
        db.retain(|_, v| now - util::num(util::get(v, "ts")).unwrap_or(0.0) <= 7.0 * 86400.0);
        save(&db);
    }
    let usage = util::get(&data, "usage");
    let n = |k: &str| util::num(util::get(usage, k)).unwrap_or(0.0) as i64;
    let prompt_tokens =
        n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
    let completion_tokens = n("output_tokens");
    Ok(json!({
        "id": format!("chatcmpl-rw-{}", util::uuid_hex()), "object": "chat.completion",
        "created": util::now_i(), "model": "auto",
        "_execution_model": data["_execution_model"].as_str()
            .or_else(|| (!chosen.is_empty()).then_some(chosen.as_str())),
        "choices": [{"index": 0, "message": {"role": "assistant", "content": result}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens,
                  "total_tokens": prompt_tokens + completion_tokens},
    }))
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

/// Map one `stream-json` line to a live event (or None to skip).
fn pair_tools(ev: &mut Value, pending: &mut std::collections::HashMap<String, String>) {
    // Private to one CLI invocation. Results may arrive out of order.
    for part in ev["parts"].as_array().into_iter().flatten() {
        if let (Some(id), Some(name)) = (part["id"].as_str(), part["name"].as_str()) {
            if !id.is_empty() { pending.insert(id.to_owned(), name.to_owned()); }
        }
    }
    if let Some(results) = ev.get_mut("tool_results").and_then(Value::as_array_mut) {
        for result in results {
            if let Some(name) = result["id"].as_str().and_then(|id| pending.remove(id)) {
                result["name"] = Value::String(name);
            }
        }
    }
}

fn live_event_from_line(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
        return None;
    };
    let kind = util::get_str(&event, "type").unwrap_or("");
    match kind {
        "system" => {
            let subtype = util::get_str(&event, "subtype").unwrap_or("");
            Some(json!({"label": format!("system {}", subtype)}))
        }
        "assistant" => {
            let msg = util::get(&event, "message");
            let mut parts: Vec<Value> = Vec::new();
            if let Some(blocks) = util::get(msg, "content").as_array() {
                for block in blocks {
                    match util::get_str(block, "type").unwrap_or("") {
                        "text" => {
                            let t = util::str_or(block, "text", "");
                            if !t.trim().is_empty() {
                                parts.push(json!({"type": "text", "text_head": util::take_chars(t, 1500)}));
                            }
                        }
                        "thinking" => {
                            let t = util::str_or(block, "thinking", "");
                            if !t.trim().is_empty() {
                                parts.push(json!({"type": "thinking", "text_head": util::take_chars(t, 1500)}));
                            }
                        }
                        "tool_use" => {
                            let name = util::get_str(block, "name").unwrap_or("?");
                            let args = util::py_dumps(util::get(block, "input"), false, false);
                            parts.push(json!({
                                "type": "tool_call",
                                "id": block["id"],
                                "name": name,
                                "args_head": util::take_chars(&args, 160),
                            }));
                        }
                        _ => {}
                    }
                }
            }
            (!parts.is_empty()).then(|| json!({"parts": parts}))
        }
        "user" => {
            // Tool results arrive as user messages; summarize the head only.
            let msg = util::get(&event, "message");
            let mut heads: Vec<Value> = Vec::new();
            if let Some(blocks) = util::get(msg, "content").as_array() {
                for block in blocks {
                    if util::get_str(block, "type") == Some("tool_result") {
                        let content = util::get(block, "content");
                        let text = match content {
                            Value::String(s) => s.clone(),
                            v => util::py_dumps(v, false, false),
                        };
                        heads.push(json!({"id":block["tool_use_id"], "is_error":block["is_error"] == true,
                            "tool_result_head": util::take_chars(&text, 160)}));
                    }
                }
            }
            (!heads.is_empty()).then(|| json!({"tool_results": heads}))
        }
        "rate_limit_event" => Some(json!({"label": "rate limit update"})),
        _ => None,
    }
}


/// What the worker did before it stopped: assistant notes and tool calls, newest last.
pub fn progress_digest(stdout: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let Some(ev) = live_event_from_line(line) else { continue };
        for p in ev["parts"].as_array().into_iter().flatten() {
            match p["type"].as_str() {
                Some("text") => lines.push(format!("- said: {}", clip(p["text_head"].as_str().unwrap_or(""), 600))),
                Some("tool_call") => lines.push(format!(
                    "- ran {}({})",
                    p["name"].as_str().unwrap_or("?"),
                    p["args_head"].as_str().unwrap_or("")
                )),
                _ => {}
            }
        }
        for r in ev["tool_results"].as_array().into_iter().flatten() {
            let tag = if r["is_error"] == true { "error" } else { "result" };
            lines.push(format!("  {}: {}", tag, r["tool_result_head"].as_str().unwrap_or("")));
        }
    }
    let keep = lines.len().saturating_sub(60);
    clip(&lines[keep..].join("\n"), 8000)
}

fn valid_model(m: &str) -> bool {
    m.starts_with("claude-") && m != PROVIDER && m.len() > 7 && m.len() <= 128
        && m.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

/// (final result event, latest rate-limit info) from `stream-json` output.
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
        let ev = live_event_from_line(line).unwrap();
        let mut pending = std::collections::HashMap::new();
        pair_tools(&mut ev.clone(), &mut pending);
        let mut results = live_event_from_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true},{"type":"tool_result","tool_use_id":"a"}]}}"#).unwrap();
        pair_tools(&mut results, &mut pending);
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
        let ev = live_event_from_line(line).expect("event");
        let parts = util::get(&ev, "parts").as_array().cloned().unwrap_or_default();
        assert_eq!(parts.len(), 1);
        assert_eq!(util::get_str(&parts[0], "type"), Some("tool_call"));
        assert_eq!(util::get_str(&parts[0], "name"), Some("Bash"));
    }

    #[test]
    fn thinking_becomes_live_event() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"plan the fix"}]}}"#;
        let ev = live_event_from_line(line).expect("event");
        let parts = util::get(&ev, "parts").as_array().cloned().unwrap_or_default();
        assert_eq!(util::get_str(&parts[0], "type"), Some("thinking"));
        assert_eq!(util::get_str(&parts[0], "text_head"), Some("plan the fix"));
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
    fn tool_result_is_summarized() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"12 files"}]}}"#;
        let ev = live_event_from_line(line).expect("event");
        assert_eq!(
            util::get_str(util::get(&ev, "tool_results").pointer("/0").expect("pointer"), "tool_result_head"),
            Some("12 files")
        );
    }

    #[test]
    fn non_json_lines_are_skipped() {
        assert!(live_event_from_line("not json").is_none());
        assert!(live_event_from_line("{\"type\":\"other\"}").is_none());
    }}

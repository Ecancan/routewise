//! Context handoff when a failover switches the upstream model mid-task.
//!
//! The harness only ever sees final assistant messages. When the Claude worker (or any
//! provider) runs out of quota, the next model would otherwise start nearly from scratch:
//! the worker's tool work lives in its own session. `prepare` compresses the earlier
//! conversation (plus the interrupted worker's partial progress) into one summary system
//! message and keeps only the current task tail verbatim.

use crate::upstream::http::Failure;
use crate::{upstream::{claude_worker, codex, go}, {util, warn}};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const LOG: &str = "routewise.handoff";
const DEFAULT_MIN_CHARS: usize = 30_000;
const DEFAULT_TRANSCRIPT_CHARS: usize = 120_000;
const DEFAULT_TAIL_TOOL_CHARS: usize = 4_000;
const NOTE_TTL_SECS: f64 = 6.0 * 3600.0;

const SUMMARY_PROMPT: &str = "You are compressing a conversation so another AI model can continue the same task \
without starting over (the previous model ran out of quota). Write a dense handoff briefing: \
1) the user's overall goal and constraints, 2) what has been done so far (files touched, commands run, results, decisions), \
3) the current state and exactly what remains, 4) any errors, open questions, or facts that must not be lost \
(paths, names, IDs, versions). Do not invent anything. Do not address the user. Plain text, no preamble.";

// ------------------------------------------------------------- interrupted progress

fn notes() -> &'static Mutex<HashMap<String, (f64, String)>> {
    static N: OnceLock<Mutex<HashMap<String, (f64, String)>>> = OnceLock::new();
    N.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Only tests may seed progress: an interrupted worker cannot be handed off safely.
#[cfg(test)]
pub fn note_progress(sid: &str, digest: &str) {
    if digest.trim().is_empty() {
        return;
    }
    if let Ok(mut n) = notes().lock() {
        let now = util::now();
        n.retain(|_, (ts, _)| now - *ts <= NOTE_TTL_SECS);
        n.insert(sid.to_string(), (now, digest.to_string()));
    }
}

fn take_progress(sid: &str) -> Option<String> {
    let mut n = notes().lock().ok()?;
    let (ts, text) = n.remove(sid)?;
    (util::now() - ts <= NOTE_TTL_SECS).then_some(text)
}

// ------------------------------------------------------------------- compression

fn role(m: &Value) -> &str {
    util::str_or(m, "role", "")
}

fn is_system(m: &Value) -> bool {
    matches!(role(m), "system" | "developer")
}

fn msg_chars(m: &Value) -> usize {
    util::char_len(&m.to_string())
}

/// Index of the last user message (start of the current task), if any.
fn task_start(messages: &[Value]) -> Option<usize> {
    messages.iter().rposition(|m| role(m) == "user")
}

pub(crate) fn clip_tool_results(tail: &mut [Value], limit: usize) {
    for m in tail.iter_mut() {
        if role(m) == "tool" {
            if let Some(Value::String(s)) = m.get("content") {
                if util::char_len(s) > limit {
                    m["content"] = json!(claude_worker::clip(s, limit));
                }
            }
        }
    }
}

/// Deterministic fallback: an extractive digest of the old messages.
fn extractive(old: &[Value], limit: usize) -> String {
    claude_worker::render(old, 0, limit)
}

fn summarize(
    old: &[Value],
    progress: Option<&str>,
    target: &str,
    model: &str,
    transcript_chars: usize,
) -> Option<String> {
    summarize_with(SUMMARY_PROMPT, old, progress, target, model, transcript_chars).map(|(text, _)| text)
}

/// LLM summary of `old` via a Codex/OpenCode model; `None` for other targets or on error.
pub(crate) fn summarize_with(
    prompt: &str,
    old: &[Value],
    progress: Option<&str>,
    target: &str,
    model: &str,
    transcript_chars: usize,
) -> Option<(String, String)> {
    let mut transcript = claude_worker::render(old, 0, transcript_chars);
    if let Some(p) = progress {
        transcript.push_str(&format!(
            "\n\nINTERRUPTED WORK (the previous model was cut off mid-task; this is what it had done):\n{}",
            p
        ));
    }
    if transcript.trim().is_empty() {
        return None;
    }
    let body = json!({
        "stream": false,
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": transcript},
        ],
    });
    let result: Result<Value, Failure> = match target {
        "openai-codex" => codex::complete(&body, model, "handoff"),
        "opencode-console" | "opencode-go" => go::complete(&body, model),
        _ => return None,
    };
    match result {
        Ok(v) => {
            let t = util::get_str(&v["choices"][0]["message"], "content")
                .unwrap_or("")
                .trim()
                .to_string();
            let actual = util::get_str(&v, "model").filter(|s| !s.trim().is_empty()).unwrap_or(model);
            (!t.is_empty()).then(|| (t, format!("{target}/{actual}")))
        }
        Err(e) => {
            warn!(LOG, "handoff summary via {} failed: {}", target, e.message);
            None
        }
    }
}

/// LLM summary via a verified zero-price OpenRouter model, for when no subscription
/// summarizer can serve (none configured, or its quota is exhausted) and policy allows
/// free fallback (`fallback_free_only: true`). The request pins `max_price` to zero, so a
/// model that stopped being free is refused upstream instead of billing. `None` on any error.
pub(crate) fn free_summarize_with(
    cfg: &Value,
    prompt: &str,
    old: &[Value],
    transcript_chars: usize,
) -> Option<(String, String)> {
    if util::get(cfg, "fallback_free_only") != &Value::Bool(true) {
        return None;
    }
    let key = crate::access::credentials::key(crate::access::credentials::Api::OpenRouter);
    if key.is_empty() {
        return None;
    }
    let transcript = claude_worker::render(old, 0, transcript_chars);
    if transcript.trim().is_empty() {
        return None;
    }
    let mut candidates = crate::routing::catalog::free_models(&key, false, 0.0).ok()?;
    if candidates.is_empty() {
        return None;
    }
    let (scores, _) = crate::routing::catalog::benchmark_scores(&key, "general");
    let by_key = crate::routing::catalog::index_scores_by_key(&scores);
    let sort_key = |m: &Value| {
        (
            crate::routing::catalog::catalog_score(&by_key, m).unwrap_or(-1.0),
            util::num(util::get(m, "created")).unwrap_or(0.0),
        )
    };
    candidates.sort_by(|a, b| {
        sort_key(b)
            .partial_cmp(&sort_key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let base = crate::access::credentials::base_url(crate::access::credentials::Api::OpenRouter);
    let endpoint = format!("{base}/chat/completions");
    for model in candidates.iter().take(3) {
        let id = util::str_or(model, "id", "");
        if id.is_empty() {
            continue;
        }
        let body = json!({
            "model": id,
            "stream": false,
            "messages": [
                {"role": "system", "content": prompt},
                {"role": "user", "content": transcript},
            ],
            "provider": {"max_price": {"prompt": 0, "completion": 0, "request": 0}},
        });
        let req = crate::upstream::http::Request::new(&endpoint, 180.0)
            .bearer(&key)
            .no_redirects();
        let Ok(raw) = crate::upstream::inference::post_json(&req, &body, 180) else {
            continue;
        };
        let Ok(value) = crate::upstream::inference::chat_json(raw) else {
            continue;
        };
        let text = util::get_str(&value["choices"][0]["message"], "content")
            .unwrap_or("")
            .trim()
            .to_string();
        if !text.is_empty() {
            let actual = util::get_str(&value, "model")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(id);
            return Some((text, format!("openrouter/{actual}")));
        }
    }
    None
}

/// Build the body the next model should receive. Returns `None` when no change is needed.
/// `target`/`model` is the provider about to take over; `failed` the one that just gave up.
pub fn prepare(
    cfg: &Value,
    body: &Value,
    sid: &str,
    failed: &str,
    target: &str,
    model: &str,
) -> Option<Value> {
    let hcfg = util::get(cfg, "handoff");
    if util::get(hcfg, "enabled") == &Value::Bool(false) {
        return None;
    }
    let min_chars = util::num(util::get(hcfg, "min_chars")).unwrap_or(DEFAULT_MIN_CHARS as f64) as usize;
    let transcript_chars =
        util::num(util::get(hcfg, "transcript_chars")).unwrap_or(DEFAULT_TRANSCRIPT_CHARS as f64) as usize;
    let tail_tool = util::num(util::get(hcfg, "tail_tool_chars")).unwrap_or(DEFAULT_TAIL_TOOL_CHARS as f64) as usize;

    let messages = body.get("messages")?.as_array()?;
    let progress = take_progress(sid);
    let start = task_start(messages).unwrap_or(0);
    let old: Vec<Value> = messages[..start].iter().filter(|m| !is_system(m)).cloned().collect();
    let old_chars: usize = old.iter().map(msg_chars).sum();
    if progress.is_none() && old_chars < min_chars {
        return None;
    }

    let from_worker = failed == claude_worker::PROVIDER;
    // The Claude worker keeps its own session and gets the transcript; only other
    // providers need an LLM-written briefing.
    let summary = if target == claude_worker::PROVIDER || target == "anthropic" {
        None
    } else {
        summarize(&old, progress.as_deref(), target, model, transcript_chars)
    };
    let (heading, text) = match summary {
        Some(t) => ("Handoff briefing (LLM summary)", t),
        None => {
            let mut t = extractive(&old, transcript_chars.min(40_000));
            if let Some(p) = &progress {
                t.push_str(&format!("\n\nINTERRUPTED WORK:\n{}", p));
            }
            ("Handoff briefing (excerpt)", t)
        }
    };
    if text.trim().is_empty() {
        return None;
    }
    let note = format!(
        "{}. The previous model{} stopped (quota/limit) while working on this conversation. \
         Continue the task from here; do NOT restart or redo finished work. Earlier context:\n\n{}",
        heading,
        if from_worker { " (Claude Code worker)" } else { "" },
        text
    );

    let mut out: Vec<Value> = messages.iter().filter(|m| is_system(m)).cloned().collect();
    out.push(json!({"role": "system", "content": note}));
    let mut tail: Vec<Value> = messages[start..].iter().filter(|m| !is_system(m)).cloned().collect();
    clip_tool_results(&mut tail, tail_tool);
    out.extend(tail);
    Some(util::merged(body, vec![("messages", Value::Array(out))]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(n: usize) -> Value {
        let mut m = vec![json!({"role":"system","content":"sys"})];
        for i in 0..n {
            m.push(json!({"role":"user","content":format!("q{} {}", i, "x".repeat(2000))}));
            m.push(json!({"role":"assistant","content":format!("a{} {}", i, "y".repeat(2000))}));
        }
        m.push(json!({"role":"user","content":"current task"}));
        json!({"messages": m, "stream": false})
    }

    #[test]
    fn small_conversation_untouched() {
        assert!(prepare(&json!({}), &conv(2), "s-small", "openai-codex", "opencode-go", "m").is_none());
    }

    #[test]
    fn large_conversation_compressed_keeps_task_tail() {
        let body = conv(30);
        // "anthropic" target skips the LLM call -> deterministic excerpt.
        let out = prepare(&json!({}), &body, "s-big", "openai-codex", "anthropic", "m").unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert!(msgs.len() < 6, "{}", msgs.len());
        assert_eq!(msgs[0]["content"], "sys");
        assert!(msgs[1]["content"].as_str().unwrap().contains("Handoff briefing"));
        assert_eq!(msgs.last().unwrap()["content"], "current task");
    }

    #[test]
    fn worker_progress_forces_handoff() {
        note_progress("s-prog", "ran `cargo build`, edited src/a.rs");
        let out = prepare(&json!({}), &conv(1), "s-prog", "claude-code", "anthropic", "m").unwrap();
        let note = out["messages"][1]["content"].as_str().unwrap();
        assert!(note.contains("edited src/a.rs") && note.contains("Claude Code worker"));
        // consumed once
        assert!(prepare(&json!({}), &conv(1), "s-prog", "claude-code", "anthropic", "m").is_none());
    }

    #[test]
    fn disabled_by_config() {
        let cfg = json!({"handoff": {"enabled": false}});
        assert!(prepare(&cfg, &conv(30), "s-off", "x", "anthropic", "m").is_none());
    }

    #[test]
    fn tool_tail_is_clipped_not_orphaned() {
        let mut body = conv(30);
        let m = body["messages"].as_array_mut().unwrap();
        m.push(json!({"role":"assistant","content":"","tool_calls":[{"id":"1","type":"function","function":{"name":"t","arguments":"{}"}}]}));
        m.push(json!({"role":"tool","tool_call_id":"1","content":"z".repeat(20000)}));
        let out = prepare(&json!({}), &body, "s-tool", "x", "anthropic", "m").unwrap();
        let msgs = out["messages"].as_array().unwrap();
        let last = msgs.last().unwrap();
        assert_eq!(last["role"], "tool");
        assert!(util::char_len(last["content"].as_str().unwrap()) < 5000);
        assert!(msgs[msgs.len() - 2]["tool_calls"].is_array());
    }
}

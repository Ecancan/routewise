//! Proactive context compaction.
//!
//! Harnesses resend the whole history every turn. Once the estimated prompt passes
//! `context_compaction.threshold` (default 60%) of the target model's context window,
//! the older part of the conversation is summarized into one system message and only a
//! recent tail is sent verbatim. The summary is cached per router session and reused while
//! the client keeps resending the same prefix, so the LLM summary runs once per compaction,
//! not once per turn. When the compacted prompt fills up again, the previous summary plus the
//! newly old messages are summarized again (rolling compaction).
//!
//! The Claude worker keeps its own Claude Code session; its context also grows with the tool
//! work the proxy never sees. `worker_should_rotate` tells the worker to drop `--resume` and
//! continue in a fresh session (seeded with the transcript) once that session passes the same
//! threshold.

use crate::{
    upstream::claude_worker,
    application::handoff,
    {info, util},
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const LOG: &str = "routewise.compaction";
const DEFAULT_THRESHOLD: f64 = 0.6;
const DEFAULT_TAIL_FRACTION: f64 = 0.2;
const DEFAULT_TRANSCRIPT_CHARS: usize = 120_000;
const DEFAULT_WINDOW: usize = 128_000;
const CHARS_PER_TOKEN: f64 = 4.0;
const CACHE_TTL_SECS: f64 = 24.0 * 3600.0;

const COMPACT_PROMPT: &str = "You are compacting the earlier part of a long conversation so the same AI \
assistant can keep working with a smaller context. Write a dense briefing: 1) the user's overall goal, \
preferences and constraints, 2) what has been done so far (files touched, commands run, results, decisions), \
3) the current state and what remains open, 4) facts that must not be lost (paths, names, IDs, versions, \
errors). If the transcript starts with an earlier summary, merge it in; drop nothing important from it. \
Do not invent anything. Do not address the user. Plain text, no preamble.";

fn ccfg(cfg: &Value) -> &Value {
    util::get(cfg, "context_compaction")
}

pub fn enabled(cfg: &Value) -> bool {
    util::get(ccfg(cfg), "enabled") != &Value::Bool(false)
}

pub fn threshold(cfg: &Value) -> f64 {
    util::num(util::get(ccfg(cfg), "threshold"))
        .filter(|t| *t > 0.05 && *t < 1.0)
        .unwrap_or(DEFAULT_THRESHOLD)
}

fn builtin_window(provider: &str, model: &str) -> usize {
    let m = model.to_lowercase();
    if m.contains("[1m]") || m.ends_with("-1m") {
        return 1_000_000;
    }
    match provider {
        "claude-code" | "anthropic" | "anthropic-api" => 200_000,
        "openai-codex" | "openai-api" => 272_000,
        _ => DEFAULT_WINDOW,
    }
}

/// Context window (tokens) for `provider`/`model`. Overrides in
/// `context_compaction.windows` are matched as "provider/model", "model", then "provider".
pub fn window_tokens(cfg: &Value, provider: &str, model: &str) -> usize {
    let windows = util::get(ccfg(cfg), "windows");
    for key in [format!("{}/{}", provider, model), model.to_string(), provider.to_string()] {
        if let Some(n) = util::num(util::get(windows, &key)).filter(|n| *n > 1000.0) {
            return n as usize;
        }
    }
    util::num(util::get(ccfg(cfg), "default_window"))
        .filter(|n| *n > 1000.0)
        .map(|n| n as usize)
        .unwrap_or_else(|| builtin_window(provider, model))
}

/// Rough token estimate: serialized JSON characters / 4.
pub fn estimate_tokens(messages: &[Value]) -> usize {
    let chars: usize = messages.iter().map(|m| util::char_len(&m.to_string())).sum();
    (chars as f64 / CHARS_PER_TOKEN).ceil() as usize
}

fn role(m: &Value) -> &str {
    util::str_or(m, "role", "")
}

fn is_system(m: &Value) -> bool {
    matches!(role(m), "system" | "developer")
}

fn fingerprint(messages: &[Value]) -> String {
    let seen: Vec<&Value> = messages.iter().filter(|m| !is_system(m)).collect();
    util::sha256_hex(serde_json::to_string(&seen).unwrap_or_default().as_bytes())
}

// ------------------------------------------------------------------------ cache

#[derive(Clone)]
struct Entry {
    covered: usize,
    fp: String,
    summary: String,
    ts: f64,
}

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    static C: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached(sid: &str, messages: &[Value]) -> Option<Entry> {
    let c = cache().lock().ok()?;
    let e = c.get(sid)?;
    (e.covered <= messages.len()
        && util::now() - e.ts <= CACHE_TTL_SECS
        && e.fp == fingerprint(&messages[..e.covered]))
    .then(|| e.clone())
}

fn store(sid: &str, covered: usize, messages: &[Value], summary: &str) {
    if let Ok(mut c) = cache().lock() {
        let now = util::now();
        c.retain(|_, e| now - e.ts <= CACHE_TTL_SECS);
        c.insert(
            sid.to_string(),
            Entry { covered, fp: fingerprint(&messages[..covered]), summary: summary.to_string(), ts: now },
        );
    }
}

// ---------------------------------------------------------------------- building

fn note(summary: &str, pct: u32) -> Value {
    json!({"role": "system", "content": format!(
        "Context compaction: the earlier part of this conversation passed {}% of the model's context \
         window and was summarized below. Continue from the recent messages that follow; do NOT restart \
         or redo finished work.\n\n{}", pct, summary)})
}

/// System messages, the summary note, then the non-system messages from `cut` on.
fn build(messages: &[Value], cut: usize, summary: &str, pct: u32) -> Vec<Value> {
    let mut out: Vec<Value> = messages.iter().filter(|m| is_system(m)).cloned().collect();
    out.push(note(summary, pct));
    out.extend(messages[cut..].iter().filter(|m| !is_system(m)).cloned());
    out
}

/// Earliest index > `base` where a verbatim tail fits `budget` tokens. The tail starts on a
/// user/assistant message so tool results are never orphaned; at least the last such message
/// is kept even when it alone exceeds the budget.
fn choose_cut(messages: &[Value], base: usize, budget: usize) -> Option<usize> {
    let mut best = None;
    let mut used = 0usize;
    for i in (base + 1..messages.len()).rev() {
        if !is_system(&messages[i]) {
            used += estimate_tokens(std::slice::from_ref(&messages[i]));
        }
        let boundary = matches!(role(&messages[i]), "user" | "assistant");
        if boundary && (used <= budget || best.is_none()) {
            best = Some(i);
        }
        if used > budget && best.is_some() {
            break;
        }
    }
    best
}

/// Custom override, then a supported target, then the first supported subscription.
fn summarizer(cfg: &Value, provider: &str, model: &str) -> Option<(String, String)> {
    let can = |p: &str| matches!(p, "openai-codex" | "opencode-console" | "opencode-go");
    let sc = util::get(ccfg(cfg), "summarizer");
    if let (Some(p), Some(m)) = (util::get_str(sc, "provider"), util::get_str(sc, "model")) {
        if can(p) {
            return Some((p.to_string(), m.to_string()));
        }
    }
    if can(provider) {
        return Some((provider.to_string(), model.to_string()));
    }
    let subs = util::get(util::get(cfg, "routes"), "subscription");
    subs.as_array().into_iter().flatten().find_map(|c| {
        let p = util::get_str(c, "provider")?;
        can(p).then(|| (p.to_string(), util::str_or(c, "model", "").to_string()))
    })
}

/// A transcript suffix is a poor rolling summary: a single long turn can hide every
/// correction since the cached summary. Budget the opening and each new exchange
/// independently, then emit in source order so later decisions still supersede earlier ones.
fn rolling_excerpt(old: &[Value], limit: usize) -> String {
    // Keep each assistant request and all its consecutive results together. Render
    // without suffix truncation; a tool exchange is included in full or not at all.
    let groups = old.chunk_by(|_, next| matches!(role(next), "tool" | "function"));
    let mut blocks = Vec::new();
    let mut total = 0;
    for (i, group) in groups.enumerate() {
        let text = claude_worker::render(group, 0, usize::MAX);
        if text.is_empty() {
            continue;
        }
        let len = util::char_len(&text);
        let exchange = group.len() > 1 || group[0].get("tool_calls").is_some();
        let prose = role(&group[0]) != "user" && !exchange;
        // First reserve the opening, then prefer compact updates and tool evidence
        // over bulky messages or assistant prose. Break ties by recency.
        let key = (i != 0, len > limit / 4, prose, std::cmp::Reverse(i));
        blocks.push((key, i, exchange, text));
        total += len + 2;
    }
    let mut room = limit.saturating_add(2); // no separator before the first part
    if total > room {
        blocks.sort_unstable_by_key(|b| b.0);
        for (_, i, exchange, text) in &mut blocks {
            let available = room.saturating_sub(2);
            if !*exchange {
                let cap = if *i == 0 { limit / 2 } else { limit / 4 };
                *text = claude_worker::clip(text, cap.min(available));
            }
            let cost = util::char_len(text) + 2;
            if cost <= room {
                room -= cost;
            } else {
                text.clear();
            }
        }
        blocks.sort_unstable_by_key(|b| b.1);
    }
    blocks.into_iter().map(|b| b.3).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n")
}

fn summarize(cfg: &Value, old: &[Value], provider: &str, model: &str, window: usize, rolling: bool) -> (String, &'static str, Option<String>) {
    let transcript_chars = util::num(util::get(ccfg(cfg), "transcript_chars"))
        .unwrap_or(DEFAULT_TRANSCRIPT_CHARS as f64) as usize;
    if let Some((p, m)) = summarizer(cfg, provider, model) {
        if let Some((t, actual)) = handoff::summarize_with(COMPACT_PROMPT, old, None, &p, &m, transcript_chars) {
            return (t, "model_summary", Some(actual));
        }
    }
    // No subscription summary (none chosen, or its quota/limit refused it): with
    // fallback_free_only the same zero-price fallback the router uses for chat writes it.
    if let Some((t, actual)) = handoff::free_summarize_with(cfg, COMPACT_PROMPT, old, transcript_chars) {
        return (t, "model_summary", Some(actual));
    }
    // Deterministic fallback: an extractive excerpt of ~15% of the window.
    let limit = ((window as f64 * 0.15 * CHARS_PER_TOKEN) as usize).min(transcript_chars);
    let excerpt = if rolling {
        rolling_excerpt(old, limit)
    } else {
        claude_worker::render(old, 0, limit)
    };
    (excerpt, "extractive_fallback", None)
}

pub fn record(provider: &str, model: &str, reason: &str, method: &str, threshold: f64, before: usize, after: Option<usize>, actual: Option<&str>) {
    if crate::persistence::ledger::record_compaction(provider, model, reason, method, threshold, before, after, actual).is_err() {
        crate::warn!(LOG, "Could not record compaction activity");
    }
}

/// True when `prepare` would have to write a new summary (a slow LLM call); callers use it
/// to keep a streaming client alive with heartbeats only when needed.
pub fn needs_summary(cfg: &Value, body: &Value, sid: &str, provider: &str, model: &str) -> bool {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else { return false };
    if !enabled(cfg) {
        return false;
    }
    let limit = (window_tokens(cfg, provider, model) as f64 * threshold(cfg)) as usize;
    let current = match cached(sid, messages) {
        Some(e) => build(messages, e.covered, &e.summary, 0),
        None => messages.clone(),
    };
    estimate_tokens(&current) > limit
}

/// Compact with heartbeats only when a new summary must be written.
pub fn prepare_with<F>(cfg: &Value, body: &Value, sid: &str, provider: &str, model: &str, beat: F) -> Option<Value>
where
    F: FnOnce(&dyn Fn() -> Option<Value>) -> Option<Value>,
{
    if needs_summary(cfg, body, sid, provider, model) {
        beat(&|| prepare(cfg, body, sid, provider, model))
    } else {
        prepare(cfg, body, sid, provider, model)
    }
}

/// The body to send to `provider`/`model`, compacted when the prompt is over the threshold.
/// Returns `None` when the original body should be sent unchanged.
pub fn prepare(cfg: &Value, body: &Value, sid: &str, provider: &str, model: &str) -> Option<Value> {
    if !enabled(cfg) {
        return None;
    }
    let messages = body.get("messages")?.as_array()?;
    let thr = threshold(cfg);
    let pct = (thr * 100.0).round() as u32;
    let window = window_tokens(cfg, provider, model);
    let limit = (window as f64 * thr) as usize;

    let prior = cached(sid, messages);
    let current = match &prior {
        Some(e) => build(messages, e.covered, &e.summary, pct),
        None => messages.clone(),
    };
    let before = estimate_tokens(&current);
    if before <= limit {
        return prior.map(|_| util::merged(body, vec![("messages", Value::Array(current))]));
    }

    let base = prior.as_ref().map(|e| e.covered).unwrap_or(0);
    let tail_fraction = util::num(util::get(ccfg(cfg), "tail_fraction"))
        .filter(|f| *f > 0.0 && *f < thr)
        .unwrap_or(DEFAULT_TAIL_FRACTION);
    let cut = choose_cut(messages, base, (window as f64 * tail_fraction) as usize)?;
    let mut old: Vec<Value> = Vec::new();
    if let Some(e) = &prior {
        old.push(json!({"role": "user", "content": format!("[Earlier summary]\n{}", e.summary)}));
    }
    old.extend(messages[base..cut].iter().filter(|m| !is_system(m)).cloned());
    if old.is_empty() {
        return None;
    }
    let (summary, method, actual) = summarize(cfg, &old, provider, model, window, prior.is_some());
    if summary.trim().is_empty() {
        return None;
    }
    let mut out = build(messages, cut, &summary, pct);
    if estimate_tokens(&out) > limit {
        // A single huge tool result in the tail: clip it rather than overflow.
        handoff::clip_tool_results(&mut out, (window as f64 * 0.05 * CHARS_PER_TOKEN) as usize);
    }
    let after = estimate_tokens(&out);
    if after >= before {
        return prior.map(|_| util::merged(body, vec![("messages", Value::Array(current))]));
    }
    store(sid, cut, messages, &summary);
    let reason = if prior.is_some() { "rolling" } else { "initial" };
    if !cfg!(test) {
        record(provider, model, reason, method, thr, before, Some(after), actual.as_deref());
    }
    info!(
        LOG,
        "compacted {} -> {} est. tokens (window {} for {}/{}, threshold {}%, kept {} recent messages)",
        before,
        after,
        window,
        provider,
        model,
        pct,
        messages.len() - cut
    );
    Some(util::merged(body, vec![("messages", Value::Array(out))]))
}

/// The Claude worker's own session should be replaced by a fresh one.
pub fn worker_should_rotate(cfg: &Value, model: &str, context_tokens: usize) -> bool {
    enabled(cfg)
        && context_tokens > 0
        && context_tokens as f64 > window_tokens(cfg, claude_worker::PROVIDER, model) as f64 * threshold(cfg)
}

#[cfg(all(test, unix))]
#[path = "../../tests/rust/compaction_retention.rs"]
mod compaction_retention;

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(n: usize, size: usize) -> Vec<Value> {
        let mut m = vec![json!({"role":"system","content":"sys"})];
        for i in 0..n {
            m.push(json!({"role":"user","content":format!("q{} {}", i, "x".repeat(size))}));
            m.push(json!({"role":"assistant","content":format!("a{} {}", i, "y".repeat(size))}));
        }
        m.push(json!({"role":"user","content":"current task"}));
        m
    }

    // A small window and the "anthropic" provider (no LLM summarizer without routes) keep tests offline.
    fn cfg() -> Value {
        json!({"context_compaction": {"windows": {"anthropic": 10000}}})
    }

    #[test]
    fn under_threshold_untouched() {
        let body = json!({"messages": conv(2, 1000)});
        assert!(prepare(&cfg(), &body, "c-small", "anthropic", "m").is_none());
    }

    #[test]
    fn over_threshold_compacts_and_keeps_tail() {
        let msgs = conv(20, 1000); // ~10k tokens > 6k
        let body = json!({"messages": msgs, "stream": false});
        let out = prepare(&cfg(), &body, "c-big", "anthropic", "m").unwrap();
        let m = out["messages"].as_array().unwrap();
        assert_eq!(m[0]["content"], "sys");
        assert!(m[1]["content"].as_str().unwrap().starts_with("Context compaction"));
        assert_eq!(m.last().unwrap()["content"], "current task");
        assert!(estimate_tokens(m) <= 6000, "{}", estimate_tokens(m));
        assert_eq!(out["stream"], false);
    }

    #[test]
    fn summary_reused_on_next_turn() {
        let mut msgs = conv(20, 1000);
        let first = prepare(&cfg(), &json!({"messages": msgs.clone()}), "c-reuse", "anthropic", "m").unwrap();
        let covered = cached("c-reuse", &msgs).unwrap().covered;
        msgs.push(json!({"role":"assistant","content":"done"}));
        msgs.push(json!({"role":"user","content":"next"}));
        let second = prepare(&cfg(), &json!({"messages": msgs.clone()}), "c-reuse", "anthropic", "m").unwrap();
        assert_eq!(first["messages"][1], second["messages"][1]);
        assert_eq!(second["messages"].as_array().unwrap().last().unwrap()["content"], "next");
        assert_eq!(cached("c-reuse", &msgs).unwrap().covered, covered);
    }

    #[test]
    fn rolling_recompaction_when_full_again() {
        let mut msgs = conv(20, 1000);
        prepare(&cfg(), &json!({"messages": msgs.clone()}), "c-roll", "anthropic", "m").unwrap();
        let covered = cached("c-roll", &msgs).unwrap().covered;
        for i in 0..20 {
            msgs.push(json!({"role":"assistant","content":format!("more {} {}", i, "z".repeat(1000))}));
            msgs.push(json!({"role":"user","content":format!("go {}", i)}));
        }
        let out = prepare(&cfg(), &json!({"messages": msgs.clone()}), "c-roll", "anthropic", "m").unwrap();
        assert!(cached("c-roll", &msgs).unwrap().covered > covered);
        assert!(out["messages"][1]["content"].as_str().unwrap().contains("Earlier summary"));
        assert!(estimate_tokens(out["messages"].as_array().unwrap()) <= 6000);
    }

    #[test]
    fn rolling_fallback_keeps_correction_and_tool_evidence_across_large_turns() {
        let sid = "c-rolling-evidence";
        let mut msgs = vec![
            json!({"role":"user","content":"Ship by rail; use EUR and signed receipts."}),
            json!({"role":"assistant","content":"a".repeat(24000)}),
            json!({"role":"user","content":"Check availability"}),
            json!({"role":"assistant","tool_calls":[{"id":"order-9","type":"function",
                "function":{"name":"stock","arguments":"{\"sku\":72}"}}]}),
            json!({"role":"tool","tool_call_id":"order-9","content":"in stock"}),
            json!({"role":"user","content":"Prepare invoice"}),
        ];
        let first = prepare(&cfg(), &json!({"messages":msgs}), sid, "anthropic", "m").unwrap();
        let prior = cached(sid, &msgs).unwrap();
        assert_eq!(prior.covered, 2);
        assert_eq!(first["messages"][2], msgs[3]);
        assert_eq!(first["messages"][3], msgs[4]);

        msgs.extend([
            json!({"role":"assistant","content":"OK"}),
            json!({"role":"user","content":"Correction: ship by sea only."}),
            json!({"role":"assistant","content":"OK"}),
            json!({"role":"user","content":"ü".repeat(9000)}),
            json!({"role":"assistant","content":"b".repeat(16000)}),
            json!({"role":"user","content":"Review invoice"}),
        ]);
        let second = prepare(&cfg(), &json!({"messages":msgs}), sid, "anthropic", "m").unwrap();
        let entry = cached(sid, &msgs).unwrap();
        assert_eq!(entry.covered, msgs.len() - 1);
        assert!(util::char_len(&entry.summary) <= 6000);
        assert_eq!(second["messages"][1], *msgs.last().unwrap());
        msgs.push(json!({"role":"assistant","content":"OK"}));
        msgs.push(json!({"role":"user","content":"Send invoice"}));
        let follow = prepare_with(&cfg(), &json!({"messages":msgs}), sid, "anthropic", "m", |_| {
            panic!("expected cache hit")
        }).unwrap();
        assert_eq!(second["messages"][0], follow["messages"][0]);
        for body in [&second, &follow] {
            let sent = body["messages"].as_array().unwrap();
            assert!(estimate_tokens(sent) <= 6000);
            let text = claude_worker::render(sent, 0, 400_000);
            assert!(text.ends_with(sent.last().unwrap()["content"].as_str().unwrap()));
            assert!(text.contains("EUR") && text.contains("signed receipts"));
            assert!(text.contains("ship by sea only"));
            assert!(text.rfind("ship by sea only") > text.rfind("by rail"));
            let call = r#"stock({"sku":72})"#;
            let result = "TOOL RESULT: in stock";
            assert_eq!(text.matches(call).count(), 1);
            assert_eq!(text.matches(result).count(), 1);
            assert!(text.find(call) < text.find(result));
        }
        msgs[4]["content"] = json!("sold out");
        assert!(cached(sid, &msgs).is_none());
    }

    #[test]
    fn rolling_excerpt_prioritizes_short_updates_and_complete_exchanges() {
        let mut old = vec![
            json!({"role":"user","content":"[Earlier summary]\nUse draft"}),
            json!({"role":"assistant","tool_calls":[{"id":"check","function":{"name":"verify","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"check","content":"approved"}),
            json!({"role":"user","content":"Use final instead"}),
        ];
        old.extend((0..5).map(|_| json!({"role":"user","content":"界".repeat(2000)})));
        let text = rolling_excerpt(&old, 1000);
        assert!(text.contains("Use final instead"));
        assert!(text.contains("verify({})") && text.contains("TOOL RESULT: approved"));
        for cap in [0, 32, 100, 150, 1000] {
            let text = rolling_excerpt(&old, cap);
            assert!(util::char_len(&text) <= cap);
            assert_eq!(text.contains("verify({})"), text.contains("TOOL RESULT: approved"));
        }
    }

    #[test]
    fn changed_history_invalidates_cache() {
        let msgs = conv(20, 1000);
        prepare(&cfg(), &json!({"messages": msgs.clone()}), "c-inv", "anthropic", "m").unwrap();
        let other = conv(2, 10);
        assert!(prepare(&cfg(), &json!({"messages": other}), "c-inv", "anthropic", "m").is_none());
    }

    #[test]
    fn tail_never_starts_with_tool_result() {
        let mut msgs = conv(20, 1000);
        msgs.push(json!({"role":"assistant","content":"","tool_calls":[{"id":"1","type":"function","function":{"name":"t","arguments":"{}"}}]}));
        msgs.push(json!({"role":"tool","tool_call_id":"1","content":"r".repeat(100)}));
        let out = prepare(&cfg(), &json!({"messages": msgs}), "c-tool", "anthropic", "m").unwrap();
        let m = out["messages"].as_array().unwrap();
        assert_ne!(m[2]["role"], "tool");
        assert_eq!(m.last().unwrap()["role"], "tool");
    }

    #[test]
    fn disabled_and_windows() {
        let off = json!({"context_compaction": {"enabled": false}});
        assert!(prepare(&off, &json!({"messages": conv(200, 1000)}), "c-off", "anthropic", "m").is_none());
        assert_eq!(window_tokens(&json!({}), "claude-code", "opus"), 200_000);
        assert_eq!(window_tokens(&json!({}), "anthropic", "claude-opus-5[1m]"), 1_000_000);
        assert_eq!(window_tokens(&cfg(), "anthropic", "x"), 10000);
        assert!(worker_should_rotate(&json!({}), "", 130_000));
        assert!(!worker_should_rotate(&json!({}), "", 110_000));
        assert!(!worker_should_rotate(&off, "", 190_000));
    }
}

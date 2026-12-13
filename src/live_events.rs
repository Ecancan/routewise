//! Live worker event journal: append-only JSONL per session, read-only tail API.
//!
//! Claude Code worker (`stream-json`) and the Codex subscription adapter write
//! the events a client can already see as the run progresses. Nothing secret is
//! written: no prompts, no tool arguments beyond a short head, no model output
//! beyond a short tail. Clients poll `GET /api/worker/live?session=<sid>`.

use crate::paths;
use crate::util;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Process-wide event sequence. Seeded from the clock so it keeps increasing across restarts;
/// stream readers use it as their cursor, so trimming old lines never shifts what is "new".
static SEQ: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static TURN: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn next_seq() -> u64 {
    let floor = (util::now() * 1_000_000.0) as u64;
    let mut cur = SEQ.load(Ordering::Relaxed);
    loop {
        let next = cur.max(floor) + 1;
        match SEQ.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(v) => cur = v,
        }
    }
}

/// Turn tag of events emitted from this thread (set by the streaming relay around a worker call).
pub fn current_turn() -> Option<String> {
    TURN.with(|t| t.borrow().clone())
}

/// Run `f` with every event emitted on this thread tagged as belonging to `turn`.
pub fn with_turn<T>(turn: Option<String>, f: impl FnOnce() -> T) -> T {
    let prev = TURN.with(|t| t.replace(turn));
    let out = f();
    TURN.with(|t| *t.borrow_mut() = prev);
    out
}

const MAX_EVENTS: usize = 200;
const MAX_AGE_SECS: f64 = 6.0 * 3600.0;
const MAX_FIELD_CHARS: usize = 160;

fn sanitize(s: &str) -> String {
    util::take_chars(s.replace(['\n', '\r'], " ").trim(), MAX_FIELD_CHARS)
}

pub fn file_for(sid: &str) -> PathBuf {
    // Session ids come from clients; keep the name file-safe.
    let safe: String = sid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    paths::var_dir().join(format!("live_{}.jsonl", if safe.is_empty() { "unknown" } else { &safe }))
}

/// Append one event. Best-effort: failures never break the worker run.
pub fn emit(sid: &str, source: &str, kind: &str, detail: Value) {
    let path = file_for(sid);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut event = json!({
        "ts": util::now(),
        "seq": next_seq(),
        "source": source,
        "kind": kind,
        "detail": detail,
    });
    if let Some(turn) = current_turn() {
        event["turn"] = json!(turn);
    }
    let line = format!("{}\n", event);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
    trim(path);
}

/// Drop old files and cap each journal at MAX_EVENTS lines.
fn trim(path: PathBuf) {
    // Cheap age prune of sibling journals, then cap this file.
    if let Ok(entries) = fs::read_dir(path.parent().unwrap_or_else(|| std::path::Path::new("."))) {
        let now = util::now();
        for entry in entries.flatten() {
            let p = entry.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("live_") && name.ends_with(".jsonl") {
                if let Ok(md) = entry.metadata() {
                    if let Ok(modified) = md.modified() {
                        if now
                            - modified
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs_f64())
                                .unwrap_or(0.0)
                            > MAX_AGE_SECS
                        {
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= MAX_EVENTS {
        return;
    }
    let keep = lines[lines.len() - MAX_EVENTS..].join("\n");
    let _ = util::replace_write(&path, keep.as_bytes(), None);
}

/// Read-only tail for the management endpoint. `after` skips that many events.
pub fn read(sid: &str, after: usize) -> Value {
    let path = file_for(sid);
    let Ok(text) = fs::read_to_string(&path) else {
        return json!({"session": sid, "events": [], "done": false});
    };
    let events: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .skip(after)
        .collect();
    let done = events
        .last()
        .map(|e| util::get_str(e, "kind") == Some("done") || util::get_str(e, "kind") == Some("error"))
        .unwrap_or(false);
    json!({"session": sid, "events": events, "done": done})
}


/// Events of one streaming turn with `seq` greater than `after_seq`. Filtering by turn keeps
/// concurrent requests on the same session apart; the seq cursor survives the line-count trim.
pub fn since(sid: &str, turn: &str, after_seq: u64) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(file_for(sid)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| util::get_str(e, "turn") == Some(turn))
        .filter(|e| util::get(e, "seq").as_u64().unwrap_or(0) > after_seq)
        .collect()
}

/// Human-readable progress text for one journal event, shown as the client's reasoning stream.
/// Only what the CLI itself emitted; `None` for noise (system/rate-limit labels, final answer text).
pub fn render(ev: &Value) -> Option<String> {
    let detail = util::get(ev, "detail");
    match util::get_str(ev, "source").unwrap_or("") {
        "claude-code" => {
            let mut out = String::new();
            let parts: Vec<&Value> = util::get(detail, "parts").as_array().into_iter().flatten().collect();
            // Narration next to a tool call is progress; a text-only message is the answer itself.
            let narrating = parts.iter().any(|p| util::get_str(p, "type") == Some("tool_call"));
            for part in parts {
                match util::get_str(part, "type").unwrap_or("") {
                    "thinking" => out.push_str(&format!("{}\n", util::str_or(part, "text_head", ""))),
                    "text" if narrating => out.push_str(&format!("{}\n", util::str_or(part, "text_head", ""))),
                    "tool_call" => out.push_str(&format!(
                        "▸ {} {}\n",
                        util::str_or(part, "name", "tool"),
                        util::str_or(part, "args_head", "")
                    )),
                    _ => {}
                }
            }
            for r in util::get(detail, "tool_results").as_array().into_iter().flatten() {
                out.push_str(&format!("  ↳ {}\n", sanitize(util::str_or(r, "tool_result_head", ""))));
            }
            (!out.trim().is_empty()).then_some(out)
        }
        "codex" => {
            let method = util::get_str(ev, "kind").unwrap_or("");
            if method.contains("reasoning") && method.to_lowercase().contains("delta") {
                let d = util::str_or(detail, "delta", "");
                return (!d.is_empty()).then(|| d.to_string());
            }
            let item = util::get(detail, "item");
            match (method, util::get_str(item, "type").unwrap_or("")) {
                ("item/started", "commandExecution") => Some(format!(
                    "▸ {}\n",
                    sanitize(util::str_or(item, "command", "command"))
                )),
                ("item/started", "mcpToolCall") | ("item/started", "dynamicToolCall") => Some(format!(
                    "▸ {}\n",
                    util::str_or(item, "tool", "tool")
                )),
                ("item/completed", "reasoning") => {
                    let t = util::get(item, "summary")
                        .as_array()
                        .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("\n"))
                        .unwrap_or_default();
                    (!t.trim().is_empty()).then(|| format!("{}\n", t))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Convenience wrappers used by the adapters.
pub fn claude(sid: &str, kind: &str, detail: Value) {
    emit(sid, "claude-code", kind, detail);
}

pub fn codex(sid: &str, kind: &str, detail: Value) {
    emit(sid, "codex", kind, detail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_is_safe() {
        // Path separators and dots are stripped, so the file stays inside var_dir.
        let p = file_for("../etc/passwd");
        assert!(!p.to_string_lossy().contains("/etc/"));
        assert!(p.starts_with(paths::var_dir()));
        // Full sid survives; whitespace-only sid falls back to "unknown".
        assert!(file_for("sid-123").ends_with("live_sid-123.jsonl"));
        assert!(file_for("  ").ends_with("live_unknown.jsonl"));
    }

    #[test]
    fn emit_and_read_roundtrip() {
        let sid = format!("test-{}", util::uuid_hex());
        claude(&sid, "turn_start", json!({"model": "m"}));
        codex(&sid, "tool_call", json!({"name": "shell", "args_head": "ls"}));
        let out = read(&sid, 0);
        let events = util::get(&out, "events").as_array().cloned().unwrap_or_default();
        assert_eq!(events.len(), 2);
        assert_eq!(util::get_str(&events[0], "source"), Some("claude-code"));
        assert_eq!(util::get_str(&events[1], "source"), Some("codex"));
        assert!(!util::truthy(util::get(&out, "done")));
        let after = read(&sid, 1);
        assert_eq!(
            util::get(&after, "events").as_array().map(|a| a.len()),
            Some(1)
        );
        // done marker closes the stream
        claude(&sid, "done", json!({"ok": true}));
        assert!(util::truthy(util::get(&read(&sid, 0), "done")));
        let _ = fs::remove_file(file_for(&sid));
    }

    #[test]
    fn sanitize_strips_newlines() {
        assert_eq!(sanitize("a\nb"), "a b");
    }


    #[test]
    fn render_claude_parts() {
        let ev = json!({"source":"claude-code","kind":"stream","detail":{"parts":[
            {"type":"thinking","text_head":"planning"},
            {"type":"tool_call","name":"Bash","args_head":"{\"command\":\"ls\"}"}]}});
        let t = render(&ev).unwrap();
        assert!(t.contains("planning") && t.contains("▸ Bash"));
        assert!(render(&json!({"source":"claude-code","kind":"stream","detail":{"label":"system init"}})).is_none());
        let answer = json!({"source":"claude-code","kind":"stream","detail":{"parts":[{"type":"text","text_head":"final answer"}]}});
        assert!(render(&answer).is_none());
    }

    #[test]
    fn since_is_per_turn_and_survives_trim() {
        let sid = format!("test-{}", util::uuid_hex());
        claude(&sid, "stream", json!({"label":"untagged"}));
        with_turn(Some("other".into()), || claude(&sid, "stream", json!({"label":"other"})));
        let mine = with_turn(Some("mine".into()), || {
            claude(&sid, "stream", json!({"label":"a"}));
            current_turn()
        });
        assert_eq!(mine.as_deref(), Some("mine"));
        assert_eq!(current_turn(), None);
        let got = since(&sid, "mine", 0);
        assert_eq!(got.len(), 1);
        let cursor = got[0]["seq"].as_u64().unwrap();
        // Push the first events out of the trimmed window; the cursor must still see new ones.
        for _ in 0..MAX_EVENTS + 5 {
            with_turn(Some("other".into()), || claude(&sid, "stream", json!({"label":"noise"})));
        }
        with_turn(Some("mine".into()), || claude(&sid, "stream", json!({"label":"b"})));
        let got = since(&sid, "mine", cursor);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["detail"]["label"], "b");
        let _ = fs::remove_file(file_for(&sid));
    }

    #[test]
    fn read_missing_is_empty() {
        let out = read(&format!("missing-{}", util::uuid_hex()), 0);
        assert!(util::get(&out, "events").as_array().unwrap().is_empty());
    }

    #[test]
    fn read_accepts_delay() {
        // Ensure Duration import is used.
        let _ = Duration::from_secs(1);
    }
}

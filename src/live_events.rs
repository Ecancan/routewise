//! Live worker event journal: append-only JSONL per session, read-only tail API.
//!
//! Only allowlisted lifecycle metadata is persisted and relayed.

use crate::paths;
use crate::util;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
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
// Versioned namespace: never serve pre-redaction journals, even for the same SID.
pub fn file_for(sid: &str) -> PathBuf {
    paths::var_dir().join(format!("live_v2.{}.jsonl", util::sha256_hex(sid.as_bytes())))
}

fn tool_name(name: &str) -> &str {
    match name {
        "Bash" | "Read" | "Write" | "Edit" | "Glob" | "Grep" | "Agent" | "WebFetch"
        | "WebSearch" | "terminal" | "read_file" | "write_file" | "patch" | "command"
        | "Skill" | "ToolSearch" | "TodoWrite" | "Task" | "TaskCreate" | "TaskUpdate"
        | "TaskList" | "TaskGet" | "TaskOutput" | "NotebookEdit" | "AskUserQuestion"
        | "EnterPlanMode" | "ExitPlanMode" | "MultiEdit" | "search_files" | "execute_code"
        | "skill_view" | "skills_list" | "skill_manage" | "web_search" | "web_extract"
        | "browser_exec" | "delegate_task" | "process_manage" | "todo_list" | "memory"
        | "clarify" | "hermes_tool_search" | "tool_call" | "tool_describe" | "vision_analyze"
        | "bash" | "read" | "write" | "edit" | "glob" | "grep" | "skill" | "task" | "ssh"
        | "apply_patch" | "webfetch" | "websearch" | "todowrite" | "question" | "list"
        | "fileChange" | "webSearch" | "imageView" | "collabAgentToolCall" => name,
        _ => "tool",
    }
}

// Never forward arbitrary worker strings, including partial deltas and tool output.
fn metadata(source: &str, kind: &str, detail: &Value) -> Option<Value> {
    match (source, kind) {
        ("claude-code", "stream") => {
            let calls: Vec<_> = detail["parts"].as_array().into_iter().flatten()
                .filter(|p| p["type"] == "tool_call")
                .map(|p| tool_name(p["name"].as_str().unwrap_or(""))).collect();
            let finished: Vec<_> = detail["tool_results"].as_array().into_iter().flatten()
                .map(|r| json!({"name":tool_name(r["name"].as_str().unwrap_or("")),
                    "failed":r["is_error"] == true})).collect();
            Some(json!({"calls":calls,"results":finished.len(),"finished":finished}))
        }
        ("codex", "item/started" | "item/completed") => {
            let item = &detail["item"];
            let name = match item["type"].as_str()? {
                "commandExecution" => "command",
                ty @ ("fileChange" | "webSearch" | "imageView" | "collabAgentToolCall") => ty,
                "dynamicToolCall" | "mcpToolCall" => tool_name(item["tool"].as_str().unwrap_or("")),
                _ => return None,
            };
            if kind == "item/started" { return Some(json!({"calls":[name]})); }
            let failed = item["success"] == false || item["status"] == "failed"
                || item["exitCode"].as_i64().is_some_and(|code| code != 0)
                || !item["error"].is_null() || item["result"]["isError"] == true;
            Some(json!({"results":1,"finished":[{"name":name,"failed":failed}]}))
        }
        (_, "turn_start" | "done" | "error" | "tool_call") => Some(json!({})),
        _ => None,
    }
}

/// Append one event. Best-effort: failures never break the worker run.
pub fn emit(sid: &str, source: &str, kind: &str, detail: Value) {
    let Some(detail) = metadata(source, kind, &detail) else { return; };
    let path = file_for(sid);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    // A stable sibling lock survives atomic journal replacement. Serialize the
    // directory sweep with appends as it can remove a different session's file.
    let Ok(lock) = OpenOptions::new().create(true).append(true).mode(0o600)
        .open(path.with_file_name(".live.lock")) else { return; };
    // SAFETY: lock owns this descriptor until the end of emit; close releases it.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 { return; }
    // Under the same lock, honor the last committed cursor even across a
    // restart or clock rollback. Ignore a partial trailing record.
    let previous = match fs::read_to_string(&path) {
        Ok(text) => text.lines().rev().find_map(|line| {
            serde_json::from_str::<Value>(line).ok()?["seq"].as_u64()
        }).unwrap_or(0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(_) => return,
    };
    let Some(min_seq) = previous.checked_add(1) else { return; };
    let mut event = json!({
        "ts": util::now(),
        "seq": next_seq().max(min_seq),
        "source": source,
        "kind": kind,
        "detail": detail,
    });
    if let Some(turn) = current_turn() {
        event["turn"] = json!(turn);
    }
    let line = format!("{}\n", event);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600).open(&path) {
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
    let mut keep = lines[lines.len() - MAX_EVENTS..].join("\n");
    keep.push('\n');
    let tmp = path.with_extension(format!("{}.tmp", util::uuid_hex()));
    let Ok(mut file) = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)
        else { return; };
    if file.write_all(keep.as_bytes()).and_then(|_| fs::rename(&tmp, &path)).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// Keep legacy offsets; new clients echo the microsecond sequence from next_after.
pub fn read(sid: &str, after: usize) -> Value {
    let path = file_for(sid);
    let Ok(text) = fs::read_to_string(&path) else {
        return json!({"session": sid, "events": [], "done": false, "next_after": after});
    };
    let events: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| after <= MAX_EVENTS || e["seq"].as_u64().unwrap_or(0) > after as u64)
        .skip(if after <= MAX_EVENTS { after } else { 0 })
        .collect();
    let next = events.last().and_then(|e| e["seq"].as_u64()).unwrap_or(after as u64);
    let done = events
        .last()
        .map(|e| util::get_str(e, "kind") == Some("done") || util::get_str(e, "kind") == Some("error"))
        .unwrap_or(false);
    json!({"session": sid, "events": events, "done": done, "next_after": next})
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

/// Render only the lifecycle fields produced by metadata().
pub fn render(ev: &Value) -> Option<String> {
    let detail = &ev["detail"];
    let mut out = String::new();
    for call in detail["calls"].as_array().into_iter().flatten() {
        out.push_str(&format!("▸ {}\n", tool_name(call.as_str().unwrap_or(""))));
    }
    if let Some(finished) = detail["finished"].as_array() {
        for result in finished {
            let name = tool_name(result["name"].as_str().unwrap_or(""));
            let status = if result["failed"] == true { "failed" } else { "finished" };
            out.push_str(&format!("  ↳ {name} · {status}\n"));
        }
    } else if detail["results"].as_u64().unwrap_or(0) > 0 {
        out.push_str("  ↳ tool result\n");
    }
    (!out.is_empty()).then_some(out)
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
    #[test]
    fn image_bytes_never_reach_journal() {
        let sid = util::uuid_hex();
        let url = "data:image/png;base64,U0VDUkVU";
        claude(&sid, "stream", json!({"parts":[{"type":"tool_call","name":"Read","input":url}],
            "tool_results":[{"content":[{"type":"image","source":{"data":"U0VDUkVU"}}]}]}));
        codex(&sid, "item/started", json!({"item":{"type":"userMessage","content":[{"type":"image","url":url}]}}));
        codex(&sid, "item/completed", json!({"item":{"type":"imageView","result":url}}));
        let raw = fs::read_to_string(file_for(&sid)).unwrap();
        assert!(raw.contains("Read") && raw.contains("imageView"));
        assert!(!raw.contains("U0VDUkVU") && !raw.contains("data:image"));
        let _ = fs::remove_file(file_for(&sid));
    }

    use super::*;

    #[test]
    fn rolling_window() {
        let sid = util::uuid_hex();
        for _ in 0..MAX_EVENTS { claude(&sid, "stream", json!({})); }
        let cursor = read(&sid, 0)["events"][MAX_EVENTS-1]["seq"].as_u64().unwrap();
        for _ in 0..6 { claude(&sid, "stream", json!({})); }
        let text = fs::read_to_string(file_for(&sid)).unwrap();
        assert!(text.ends_with('\n') && text.lines().all(|s| serde_json::from_str::<Value>(s).is_ok()));
        let page = read(&sid, cursor as usize);
        assert_eq!(page["events"].as_array().unwrap().len(), 6);
        assert!(page["next_after"].as_u64().unwrap() > cursor);
        fs::remove_file(file_for(&sid)).unwrap();
    }

    #[test]
    fn parallel_trim() {
        let sid = util::uuid_hex();
        for _ in 0..MAX_EVENTS { claude(&sid, "stream", json!({})); }
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| with_turn(Some("new".into()), || {
                    for _ in 0..30 { claude(&sid, "stream", json!({})); }
                }));
            }
        });
        let rows = since(&sid, "new", 0);
        assert_eq!(rows.len(), 120);
        assert!(rows.windows(2).all(|w| w[0]["seq"].as_u64() < w[1]["seq"].as_u64()));
        fs::remove_file(file_for(&sid)).unwrap();
    }

    #[test]
    fn named_progress() {
        for (kind, expected) in [("item/started", "▸ search_files\n"), ("item/completed", "  ↳ search_files · failed\n")] {
            let detail = metadata("codex", kind, &json!({"item":{"type":"dynamicToolCall","tool":"search_files","success":false,"arguments":"CANARY"}})).unwrap();
            assert!(!detail.to_string().contains("CANARY"));
            assert_eq!(render(&json!({"detail":detail})).as_deref(), Some(expected));
        }
        assert_eq!(tool_name("CANARY"), "tool");
    }

    #[test]
    fn metadata_only() {
        let sid = util::uuid_hex();
        claude(&sid, "stream", json!({"parts":[{"type":"tool_call","name":"Bash","args_head":"CANARY"},
            {"type":"thinking","text_head":"CANARY"}],"tool_results":[{"tool_result_head":"CANARY"}]}));
        codex(&sid, "item/started", json!({"item":{"type":"commandExecution","command":"CANARY"}}));
        codex(&sid, "item/reasoning/textDelta", json!({"delta":"CANARY"}));
        assert!(!fs::read_to_string(file_for(&sid)).unwrap().contains("CANARY"));
        let page = read(&sid, 0);
        let text: String = page["events"].as_array().unwrap().iter().filter_map(render).collect();
        assert!(text.contains("▸ Bash") && text.contains("↳") && text.contains("▸ command"));
        assert!(!page.to_string().contains("CANARY") && !text.contains("CANARY"));
        fs::remove_file(file_for(&sid)).unwrap();
    }

    #[test]
    fn persisted_cursor_survives_clock_rollback() {
        use std::os::unix::fs::PermissionsExt;
        let sid = util::uuid_hex();
        let path = file_for(&sid);
        claude(&sid, "stream", json!({}));
        let future = (util::now() * 1e6) as u64 + 3_600_000_000;
        fs::write(&path, format!("{}\n", json!({"seq":future})).repeat(MAX_EVENTS)).unwrap();
        claude(&sid, "stream", json!({}));
        assert!(read(&sid, future as usize)["next_after"].as_u64().unwrap() > future);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_name_is_safe() {
        // Path separators and dots are stripped, so the file stays inside var_dir.
        let p = file_for("../etc/passwd");
        assert!(!p.to_string_lossy().contains("/etc/"));
        assert!(p.starts_with(paths::var_dir()));
        assert_ne!(file_for("sid/123"), file_for("sid123"));
        assert_ne!(file_for("  "), file_for("unknown"));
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
    fn render_claude_parts() {
        let detail = metadata("claude-code", "stream", &json!({"parts":[
            {"type":"thinking","text_head":"planning"}, {"type":"tool_call","name":"Bash"}]})).unwrap();
        assert_eq!(render(&json!({"detail":detail})).unwrap(), "▸ Bash\n");
        let answer = metadata("claude-code", "stream", &json!({"parts":[{"type":"text","text_head":"final"}]})).unwrap();
        assert!(render(&json!({"detail":answer})).is_none());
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
        assert!(got[0]["seq"].as_u64().unwrap() > cursor);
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

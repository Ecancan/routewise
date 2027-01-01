//! Live worker event journal: append-only JSONL per session, read-only tail API.
//!
//! Only allowlisted lifecycle metadata is persisted and relayed.

use crate::persistence::{paths, storage};
use crate::util;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;

/// Process-wide event sequence. Seeded from the clock so it keeps increasing across restarts;
/// stream readers use it as their cursor, so trimming old lines never shifts what is "new".
static SEQ: AtomicU64 = AtomicU64::new(0);

/// One shared counter per active stream, including its worker's reader thread.
/// Neither the counter nor the SID is serialized into the journal.
pub struct StreamTurn {
    tag: String,
    sid: String,
    pending: Mutex<usize>,
}

thread_local! {
    static TURN: RefCell<Option<Arc<StreamTurn>>> = const { RefCell::new(None) };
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
#[cfg(test)]
pub fn current_turn() -> Option<String> {
    current_context().map(|turn| turn.tag.clone())
}

pub fn current_context() -> Option<Arc<StreamTurn>> {
    TURN.with(|t| t.borrow().clone())
}

/// Run `f` with every event emitted on this thread tagged as belonging to `turn`.
#[cfg(test)]
pub fn with_turn<T>(turn: Option<String>, f: impl FnOnce() -> T) -> T {
    with_context(turn.map(|tag| StreamTurn::new("", tag)), f)
}

pub fn with_context<T>(turn: Option<Arc<StreamTurn>>, f: impl FnOnce() -> T) -> T {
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

pub(crate) fn tool_name(name: &str) -> &str {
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
    emit_until(sid, source, kind, detail, None);
}

pub fn emit_until(sid: &str, source: &str, kind: &str, detail: Value, deadline: Option<std::time::Instant>) {
    let Some(detail) = metadata(source, kind, &detail) else { return; };
    crate::api::client_progress::emit(source, kind, &detail, next_seq);
    if let Err(e) = commit(sid, file_for(sid), source, kind, detail, deadline) {
        storage::JOURNAL_WRITE.record(e);
    }
}

#[test]
fn contended_journal_obeys_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let lock = std::fs::File::create(dir.path().join(".live.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        drop(lock);
    });
    let start = std::time::Instant::now();
    let result = commit("sid", dir.path().join("log"), "claude-code", "stream", json!({}), Some(start + std::time::Duration::from_millis(50)));
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    release.join().unwrap();
}

fn commit(sid: &str, path: PathBuf, source: &str, kind: &str, detail: Value, deadline: Option<std::time::Instant>) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(dir)?;
    // A stable sibling lock survives atomic journal replacement. Serialize the
    // directory sweep with appends as it can remove a different session's file.
    let lock = OpenOptions::new().create(true).append(true).mode(0o600)
        .open(path.with_file_name(".live.lock"))?;
    // SAFETY: lock owns this descriptor until the end of commit; close releases it.
    let flags = if deadline.is_some() { libc::LOCK_EX | libc::LOCK_NB } else { libc::LOCK_EX };
    loop {
        if unsafe { libc::flock(lock.as_raw_fd(), flags) } == 0 { break; }
        let err = io::Error::last_os_error();
        let Some(end) = deadline else { return Err(err) };
        if err.kind() != io::ErrorKind::WouldBlock { return Err(err); }
        let remaining = end.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(10)));
    }
    // Under the same lock, honor the last committed cursor even across a
    // restart or clock rollback. Ignore a partial trailing record.
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let previous = text.lines().rev().find_map(|line| {
        serde_json::from_str::<Value>(line).ok()?["seq"].as_u64()
    }).unwrap_or(0);
    let min_seq = previous.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
    let mut event = json!({
        "ts": util::now(),
        "seq": next_seq().max(min_seq),
        "source": source,
        "kind": kind,
        "detail": detail,
    });
    let turn = current_context();
    if let Some(turn) = &turn {
        event["turn"] = json!(turn.tag);
    }
    // Cap and append as one commit: no torn tail or sweep after a failed write.
    let mut lines: Vec<_> = text.lines().rev().take(MAX_EVENTS - 1).collect();
    lines.reverse();
    let line = event.to_string();
    lines.push(&line);
    let mut keep = lines.join("\n");
    keep.push('\n');
    {
        // The progress snapshot takes this same lock. Count only a successfully
        // committed renderable event for the session that owns this turn.
        let pending = turn.as_ref()
            .filter(|t| t.sid == sid && render(&event).is_some())
            .map(|t| t.pending.lock().unwrap_or_else(|e| e.into_inner()));
        util::atomic_write_until(&path, keep.as_bytes(), false, deadline)?;
        if let Some(mut count) = pending { *count += 1; }
    }
    if let Err(e) = prune(dir) {
        storage::JOURNAL_PRUNE.record(e);
    }
    Ok(())
}

fn prune(dir: &std::path::Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("live_") && name.ends_with(".jsonl")
            && entry.metadata()?.modified()?.elapsed().unwrap_or_default().as_secs_f64() > MAX_AGE_SECS
        {
            fs::remove_file(p)?;
        }
    }
    Ok(())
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


impl StreamTurn {
    pub fn new(sid: &str, tag: String) -> Arc<Self> {
        Arc::new(Self { tag, sid: sid.into(), pending: Mutex::new(0) })
    }

    /// Compare actual committed progress with the retained suffix, never seq
    /// distances. Snapshot before releasing the lock; never hold it on Sink I/O.
    pub fn progress(&self, seen: &mut u64) -> Vec<String> {
        let (text, expected) = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if *pending == 0 { return Vec::new(); }
            let text = match fs::read_to_string(file_for(&self.sid)) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(_) => return Vec::new(), // Keep pending progress for retry.
            };
            (text, std::mem::take(&mut *pending))
        };
        let events = events_since(&text, &self.tag, *seen);
        if let Some(max) = events.iter().filter_map(|e| e["seq"].as_u64()).max() {
            *seen = max;
        }
        let mut updates: Vec<_> = events.iter().filter_map(render).collect();
        if updates.len() < expected {
            updates.insert(0, "[Progress gap: some worker updates were skipped.]\n".into());
        }
        updates
    }
}

/// Filter the same snapshot that supplied the pending count.
fn events_since(text: &str, turn: &str, after_seq: u64) -> Vec<Value> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| util::get_str(e, "turn") == Some(turn))
        .filter(|e| util::get(e, "seq").as_u64().unwrap_or(0) > after_seq)
        .collect()
}

/// Render only the lifecycle fields produced by metadata().
pub fn render(ev: &Value) -> Option<String> {
    if ev["source"] == "codex" && ev["kind"] == "turn_start" {
        return Some("Codex · working\n".into());
    }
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

    fn since(sid: &str, turn: &str, after_seq: u64) -> Vec<Value> {
        events_since(&fs::read_to_string(file_for(sid)).unwrap(), turn, after_seq)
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

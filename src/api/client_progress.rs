//! Opt-in request-local progress, independent of the dashboard journal and SSE.
use crate::{api::server::{App, Req, Sink}, {util}};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const HEADER: &str = "x-routewise-progress";
const SESSION: &str = "x-routewise-session";
const ACTIVE_TTL: Duration = Duration::from_secs(3600);
const DONE_TTL: Duration = Duration::from_secs(120);
const MAX_REQUESTS: usize = 256;
const MAX_EVENTS: usize = 200;

type Key = (String, String);
#[derive(Default)]
pub struct Registry(Mutex<HashMap<Key, Arc<Request>>>);

pub struct Request {
    images: bool,
    session: String,
    state: Mutex<State>,
}
struct State {
    png: Option<std::fs::File>,
    until: Instant,
    done: bool,
    events: VecDeque<Value>,
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Request>>> = const { RefCell::new(None) };
}

pub fn current() -> Option<Arc<Request>> {
    CURRENT.with(|current| current.borrow().clone())
}

pub fn with<T>(request: Option<Arc<Request>>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<Request>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|current| current.replace(self.0.take()));
        }
    }
    let _restore = Restore(CURRENT.with(|current| current.replace(request)));
    f()
}

pub struct Finish(Arc<Request>);
impl Drop for Finish {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.done = true;
        state.until = state.until.min(Instant::now() + DONE_TTL);
    }
}

// The secret never goes in a query, response, routing key, worker input or journal.
fn key(req: &Req) -> Option<Key> {
    let nonce = req.header(HEADER);
    if req.headers.get_all(HEADER).iter().count() != 1
        || nonce.len() != 64
        || !nonce
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return None;
    }
    Some((
        util::sha256_hex(req.header("authorization").as_bytes()),
        util::sha256_hex(nonce.as_bytes()),
    ))
}

fn valid_session(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && s.bytes().all(|c| (0x21..=0x7e).contains(&c))
}

impl Registry {
    fn start(&self, req: &Req) -> Result<Option<Arc<Request>>, (u16, &'static str)> {
        if !req.headers.contains_key(HEADER) {
            return Ok(None);
        }
        let session = req.header(SESSION);
        let Some(key) = key(req)
            .filter(|_| valid_session(session) && req.headers.get_all(SESSION).iter().count() == 1)
        else {
            return Err((400, "Invalid progress scope"));
        };
        let now = Instant::now();
        let mut requests = self.0.lock().unwrap_or_else(|e| e.into_inner());
        requests.retain(|_, r| r.state.lock().unwrap_or_else(|e| e.into_inner()).until > now);
        if requests.contains_key(&key) {
            return Err((409, "Progress scope already in use"));
        }
        if requests.len() >= MAX_REQUESTS {
            return Err((429, "Progress capacity reached"));
        }
        let request = Arc::new(Request {
            images: req.header("x-routewise-images") == "png",
            session: session.into(),
            state: Mutex::new(State {
                png: None,
                until: now + ACTIVE_TTL,
                done: false,
                events: VecDeque::new(),
            }),
        });
        requests.insert(key, request.clone());
        Ok(Some(request))
    }
}

pub fn run(
    app: &App,
    req: &Req,
    sink: &Sink,
    f: impl FnOnce() -> Result<(), crate::upstream::http::Failure>,
) -> Result<(), crate::upstream::http::Failure> {
    match app.progress.start(req) {
        Ok(Some(request)) => {
            let _finish = Finish(request.clone());
            with(Some(request), f)
        }
        Ok(None) => f(),
        Err((status, message)) => {
            sink.error(status, message);
            Ok(())
        }
    }
}

pub fn attach_png(open: impl FnOnce() -> Option<std::fs::File>) -> bool {
    let Some(request) = current().filter(|r| r.images) else { return false };
    let Some(file) = open() else { return false };
    let mut state = request.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.done || state.until <= Instant::now() { return false; }
    state.png = Some(file);
    true
}

pub fn get(app: &App, req: &Req, sink: &Sink) {
    if crate::access::client_tokens::authenticate(req).is_none() {
        return sink.error(401, "Invalid inference bearer");
    }
    let query = req.query();
    let session = query
        .get("session")
        .filter(|v| v.len() == 1)
        .map(|v| v[0].as_str());
    let request = key(req).and_then(|key| {
        app.progress
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    });
    let Some(request) = request.filter(|r| Some(r.session.as_str()) == session) else {
        return sink.error(404, "Progress scope not found");
    };
    let after = req
        .q1("after")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let mut state = request.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.until <= Instant::now() {
        return sink.error(404, "Progress scope not found");
    }
    if req.header("accept") == "image/png" {
        use std::io::Read;
        let Some(file) = state.png.take() else { return sink.error(404, "No image"); };
        drop(state);
        let mut bytes = Vec::new();
        const MAX: u64 = 10 * 1024 * 1024;
        if file.take(MAX + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > MAX || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return sink.error(422, "Invalid image");
        }
        return sink.send(200, vec![("Content-Type".into(), "image/png".into()),
            ("Cache-Control".into(), "no-store".into()),
            ("X-Content-Type-Options".into(), "nosniff".into())], bytes);
    }
    let events: Vec<_> = if after <= MAX_EVENTS as u64 {
        state.events.iter().skip(after as usize).collect()
    } else {
        state
            .events
            .iter()
            .filter(|event| event["seq"].as_u64().unwrap_or(0) > after)
            .collect()
    };
    let next = events
        .last()
        .and_then(|e| e["seq"].as_u64())
        .unwrap_or(after);
    let page = json!({"events": events, "done": state.done, "next_after": next});
    drop(state);
    sink.send_json(200, &page);
}

/// Input is the allowlisted lifecycle projection, never a worker payload.
pub fn emit(source: &str, kind: &str, detail: &Value, seq: impl FnOnce() -> u64) {
    let Some(request) = current() else {
        return;
    };
    if !matches!(
        (source, kind),
        ("claude-code", "stream" | "turn_start")
            | ("codex", "turn_start" | "item/started" | "item/completed")
    ) {
        return;
    }
    let mut state = request.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.done || state.until <= Instant::now() {
        return;
    }
    let calls: Vec<_> = detail["calls"]
        .as_array()
        .into_iter()
        .flatten()
        .take(16)
        .map(|v| crate::persistence::live_events::tool_name(v.as_str().unwrap_or("")))
        .collect();
    let finished: Vec<_> = detail["finished"].as_array().into_iter().flatten().take(16)
        .map(|v| json!({"name": crate::persistence::live_events::tool_name(v["name"].as_str().unwrap_or("")), "failed": v["failed"] == true})).collect();
    if kind != "turn_start" && calls.is_empty() && finished.is_empty() {
        return;
    }
    let event = json!({"seq": seq(), "source": source, "kind": kind,
        "detail": {"calls": calls, "results": finished.len(), "finished": finished}});
    if state.events.len() == MAX_EVENTS {
        state.events.pop_front();
    }
    state.events.push_back(event);
}

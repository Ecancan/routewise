//! Shared first-response and progress-idle policy. Handshake/probe deadlines are separate.
use crate::upstream::http::{Failure, Kind, Request};
use serde_json::{json, Value};
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

pub const FIELD: &str = "inference_timeout_seconds";
const LEGACY: [&str; 2] = ["codex_first_seconds", "codex_idle_seconds"];
pub const DEFAULT: u64 = 120;
const CONNECT: u64 = 10;
const MAX_JSON: usize = 64 * 1024 * 1024;
const MAX_EVENT: usize = 4 * 1024 * 1024;

pub fn seconds(cfg: &Value) -> u64 {
    cfg.get(FIELD)
        .or_else(|| LEGACY.iter().find_map(|k| cfg.get(k)))
        .and_then(Value::as_u64)
        .filter(|n| (1..=300).contains(n))
        .unwrap_or(DEFAULT)
}

pub fn resolve_config(cfg: &mut Value) {
    let effective = seconds(cfg);
    if let Some(o) = cfg.as_object_mut() {
        o.entry(FIELD).or_insert(json!(effective));
        for key in LEGACY {
            o.remove(key);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Phase {
    Connect,
    FirstResponse,
    StreamIdle,
    OperationalCap,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::FirstResponse => "first_response",
            Self::StreamIdle => "stream_idle",
            Self::OperationalCap => "operational_cap",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    seconds: u64,
    deadline: Instant,
    progressed: bool,
}

impl Clock {
    pub fn new(seconds: u64) -> Self {
        Self {
            seconds,
            deadline: Instant::now() + Duration::from_secs(seconds),
            progressed: false,
        }
    }
    pub fn deadline(self) -> Instant {
        self.deadline
    }
    pub fn mark(&mut self) {
        self.progressed = true;
        self.deadline = Instant::now() + Duration::from_secs(self.seconds);
    }
    pub fn failure(self) -> Failure {
        timeout(
            if self.progressed {
                Phase::StreamIdle
            } else {
                Phase::FirstResponse
            },
            self.seconds,
        )
    }
}

pub fn timeout(phase: Phase, seconds: u64) -> Failure {
    Failure::timeout("Inference timed out")
        .with_safe("timeout", format!("{} {}s", phase.label(), seconds))
}

pub fn invalid_json() -> Failure {
    Failure::new("JSONDecodeError", Kind::Value, "Invalid inference JSON")
        .with_safe("invalid_json", "")
}

pub fn incomplete() -> Failure {
    Failure::runtime("Incomplete inference response").with_safe("incomplete_response", "")
}

pub fn network() -> Failure {
    Failure::new(
        "ConnectionError",
        Kind::Connection,
        "Inference connection failed",
    )
    .with_safe("network", "")
}

pub fn status(code: u16) -> Failure {
    Failure::new("HTTPError", Kind::Http, format!("Inference HTTP {code}"))
        .with_status(Some(code))
        .with_safe(
            if matches!(code, 401 | 403) {
                "auth"
            } else {
                "http"
            },
            format!("HTTP {code}"),
        )
}

fn io<T>(f: impl std::future::Future<Output = T>) -> T {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("routewise-inference")
            .build()
            .expect("inference runtime")
    });
    runtime.block_on(f)
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(CONNECT))
            .user_agent("routewise/0.4.0")
            .build()
            .expect("inference client")
    })
}

struct Body {
    response: reqwest::Response,
    clock: Clock,
}
impl Body {
    fn chunk(&mut self) -> Result<Option<axum::body::Bytes>, Failure> {
        let result = io(async {
            tokio::time::timeout_at(self.clock.deadline.into(), self.response.chunk()).await
        });
        match result {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(e)) if e.is_body() || e.is_decode() => Err(incomplete()),
            Ok(Err(_)) => Err(network()),
            Err(_) => Err(self.clock.failure()),
        }
    }
    fn json(mut self) -> Result<Value, Failure> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.chunk()? {
            if bytes.len() + chunk.len() > MAX_JSON {
                return Err(incomplete());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|e| {
            if e.is_eof() {
                incomplete()
            } else {
                invalid_json()
            }
        })
    }
}

fn send(request: &Request<'_>, payload: &Value, seconds: u64) -> Result<Body, Failure> {
    let clock = Clock::new(seconds);
    let mut req = client().post(request.url).json(payload);
    for (name, value) in &request.headers {
        req = req.header(*name, value);
    }
    let res = io(async { tokio::time::timeout_at(clock.deadline.into(), req.send()).await });
    let response = match res {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) if e.is_connect() && e.is_timeout() => {
            return Err(timeout(Phase::Connect, CONNECT))
        }
        Ok(Err(_)) => return Err(network()),
        Err(_) => return Err(clock.failure()),
    };
    let code = response.status().as_u16();
    if !(200..300).contains(&code) {
        let mut failure = status(code);
        failure.retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        return Err(failure);
    }
    Ok(Body { response, clock })
}

pub fn post_json(request: &Request<'_>, payload: &Value, seconds: u64) -> Result<Value, Failure> {
    send(request, payload, seconds)?.json()
}

pub enum Response {
    Json(Value),
    Sse(Stream),
}

/// A provider that responds with JSON to a streaming request is handled without a second POST.
pub fn post_sse(request: &Request<'_>, payload: &Value, seconds: u64) -> Result<Response, Failure> {
    let body = send(request, payload, seconds)?;
    if body
        .response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/event-stream"))
        })
    {
        Ok(Response::Sse(Stream {
            body,
            buffer: Vec::new(),
            offset: 0,
            data: Vec::new(),
            done: false,
            progress: false,
            finished: false,
        }))
    } else {
        Ok(Response::Json(body.json()?))
    }
}

pub struct Stream {
    body: Body,
    buffer: Vec<u8>,
    offset: usize,
    data: Vec<u8>,
    done: bool,
    progress: bool,
    finished: bool,
}

impl Stream {
    pub fn status(&self) -> u16 {
        self.body.response.status().as_u16()
    }
    /// `None` means a framed `[DONE]` after meaningful output, never plain EOF.
    pub fn next_event(&mut self) -> Result<Option<Value>, Failure> {
        if self.done {
            return Ok(None);
        }
        loop {
            if Instant::now() >= self.body.clock.deadline() {
                return Err(self.body.clock.failure());
            }
            if let Some(n) = self.buffer[self.offset..].iter().position(|b| *b == b'\n') {
                let end = self.offset + n;
                let line = &self.buffer[self.offset..end];
                self.offset = end + 1;
                if line.len() > MAX_EVENT {
                    return Err(incomplete());
                }
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if line.is_empty() && !self.data.is_empty() {
                    let data = std::mem::take(&mut self.data);
                    if data == b"[DONE]" {
                        if !self.finished {
                            return Err(incomplete());
                        }
                        self.done = true;
                        return Ok(None);
                    }
                    let event: Value = serde_json::from_slice(&data).map_err(|_| invalid_json())?;
                    if !event.is_object() {
                        return Err(invalid_json());
                    }
                    if !event["error"].is_null() {
                        let mut failure = incomplete();
                        failure.actual_model = event["model"].as_str().map(str::to_owned);
                        if event["usage"].is_object() {
                            failure = failure.with_usage(event["usage"].clone());
                        }
                        return Err(failure);
                    }
                    self.finished |= event["choices"].as_array().is_some_and(|choices| {
                        choices
                            .iter()
                            .any(|c| c["finish_reason"].as_str().is_some_and(|s| !s.is_empty()))
                    });
                    if meaningful(&event) {
                        self.progress = true;
                        self.body.clock.mark();
                    }
                    return Ok(Some(event));
                }
                if let Some(data) = line.strip_prefix(b"data:") {
                    if self.data.len() + data.len() + 1 > MAX_EVENT {
                        return Err(incomplete());
                    }
                    if !self.data.is_empty() {
                        self.data.push(b'\n');
                    }
                    self.data
                        .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                }
            } else {
                self.buffer.drain(..self.offset);
                self.offset = 0;
                if self.buffer.len() > MAX_EVENT {
                    return Err(incomplete());
                }
                let chunk = self.body.chunk()?.ok_or_else(incomplete)?;
                self.buffer.extend_from_slice(&chunk);
            }
        }
    }
    pub fn has_progress(&self) -> bool {
        self.progress
    }
}

fn meaningful(event: &Value) -> bool {
    let usage = |key| event["usage"][key].as_u64().is_some();
    ["prompt_tokens", "completion_tokens", "total_tokens"]
        .into_iter()
        .any(usage)
        || event["choices"].as_array().is_some_and(|choices| {
            choices.iter().any(|c| {
                let nonempty = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
                let delta = &c["delta"];
                nonempty(&c["finish_reason"])
                    || nonempty(&delta["content"])
                    || nonempty(&delta["refusal"])
                    || delta["tool_calls"].as_array().is_some_and(|calls| {
                        calls.iter().any(|call| {
                            nonempty(&call["id"])
                                || nonempty(&call["function"]["name"])
                                || nonempty(&call["function"]["arguments"])
                        })
                    })
            })
        })
}

pub fn chat_json(value: Value) -> Result<Value, Failure> {
    if value["choices"]
        .as_array()
        .is_some_and(|choices| choices.first().is_some_and(|c| c["message"].is_object()))
    {
        Ok(value)
    } else {
        let mut f = incomplete();
        f.actual_model = value["model"].as_str().map(str::to_owned);
        if let Some(usage) = value.get("usage").filter(|u| u.is_object()) {
            f = f.with_usage(usage.clone());
        }
        Err(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    fn mock(body: impl FnOnce(std::net::TcpStream) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            // Consume a complete request with the fixture's two-byte JSON body.
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            while let Ok(n) = socket.read(&mut buf) {
                if n == 0 {
                    return;
                }
                bytes.extend_from_slice(&buf[..n]);
                if bytes.ends_with(b"\r\n\r\n{}") {
                    break;
                }
            }
            body(socket);
        });
        url
    }

    fn sse(mut send: impl FnMut(&mut std::net::TcpStream) + Send + 'static) -> String {
        mock(move |mut socket| {
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\n").unwrap();
            send(&mut socket);
        })
    }

    fn stream(url: &str) -> Stream {
        match post_sse(&Request::new(url, 300.0), &json!({}), 1).unwrap() {
            Response::Sse(s) => s,
            Response::Json(_) => panic!("expected SSE"),
        }
    }

    #[test]
    fn live_frames_extend_idle_but_not_a_total_deadline() {
        let url = sse(|socket| {
            for frame in [
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t\",\"function\":{\"name\":\"x\",\"arguments\":\"{}\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"total_tokens\":7}}\n\ndata: [DONE]\n\n",
            ] {
                thread::sleep(Duration::from_millis(450));
                if socket.write_all(frame.as_bytes()).is_err() { return; }
            }
        });
        let mut s = stream(&url);
        assert_eq!(
            s.next_event().unwrap().unwrap()["choices"][0]["delta"]["content"],
            "hi"
        );
        assert_eq!(
            s.next_event().unwrap().unwrap()["choices"][0]["delta"]["tool_calls"][0]["id"],
            "t"
        );
        assert_eq!(
            s.next_event().unwrap().unwrap()["choices"][0]["finish_reason"],
            "tool_calls"
        );
        assert_eq!(s.next_event().unwrap().unwrap()["usage"]["total_tokens"], 7);
        assert!(s.next_event().unwrap().is_none());
    }

    #[test]
    fn heartbeat_frames_cannot_extend_first_or_idle_deadlines() {
        for partial in [false, true] {
            let url = sse(move |socket| {
                if partial {
                    let _ = socket
                        .write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
                }
                for _ in 0..20 {
                    thread::sleep(Duration::from_millis(100));
                    if socket.write_all(b": heartbeat\n\n").is_err() {
                        return;
                    }
                }
            });
            let mut s = stream(&url);
            if partial {
                assert!(s.next_event().unwrap().is_some());
            }
            let e = s.next_event().unwrap_err();
            assert_eq!(
                e.safe.unwrap(),
                (
                    "timeout",
                    if partial {
                        "stream_idle 1s"
                    } else {
                        "first_response 1s"
                    }
                    .into()
                )
            );
        }
    }

    #[test]
    fn json_compatibility_and_sanitized_stream_failures() {
        let json_url = mock(|mut socket| {
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
            );
        });
        assert!(
            matches!(post_sse(&Request::new(&json_url, 300.0), &json!({}), 1).unwrap(), Response::Json(v) if v == json!({}))
        );
        for (frame, expected) in [
            ("data: PRIVATE-ERROR\n\n", "invalid_json"),
            ("data: [DONE]\n\n", "incomplete_response"),
            ("", "incomplete_response"),
        ] {
            let url = sse(move |socket| {
                let _ = socket.write_all(frame.as_bytes());
            });
            let e = stream(&url).next_event().unwrap_err();
            assert_eq!(e.safe.as_ref().unwrap().0, expected);
            assert!(!format!("{e:?}").contains("PRIVATE-ERROR"));
        }
    }

    #[test]
    fn migration_prefers_explicit_new_then_first_then_idle() {
        for (mut cfg, expected) in [
            (json!({}), 120),
            (json!({"codex_idle_seconds": 9}), 9),
            (json!({"codex_idle_seconds": 9,"codex_first_seconds": 8}), 8),
            (
                json!({"codex_first_seconds": 8,"inference_timeout_seconds": 10}),
                10,
            ),
        ] {
            resolve_config(&mut cfg);
            assert_eq!(cfg, json!({"inference_timeout_seconds": expected}));
            assert_eq!(seconds(&cfg), expected);
        }
    }
}

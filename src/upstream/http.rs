//! Blocking HTTP client plus the failure type every upstream call reports.
//!
//! `Failure` carries what the Python service read off an exception: a type
//! name, an HTTP-like status, the message, an operator-only detail, the
//! upstream JSON error message and any `Retry-After` hint. That is all the
//! proxy needs for failover, cooldowns, `error_class` and `error_detail`.

use serde_json::Value;
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Http,
    Timeout,
    Connection,
    /// Python `ValueError`: bad input or an invalid upstream payload.
    Value,
    /// Positive proof that the tool-capable worker never started this job.
    WorkerNotStarted,
    /// Native Codex completed without text or evidence of tool execution in this attempt.
    CodexEmptyCompletion,
    /// Execution cannot be ruled out. Never replay based on the HTTP status.
    WorkerOutcomeUnknown,
    Other,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub type_name: String,
    pub kind: Kind,
    pub status: Option<u16>,
    pub message: String,
    pub detail: Option<String>,
    pub upstream_message: Option<String>,
    pub retry_after: Option<String>,
    /// Safe ledger classification and detail, independent of replay policy.
    pub safe: Option<(&'static str, String)>,
    pub actual_model: Option<String>,
    /// Normalized counters already reported before a worker failed.
    pub usage: Option<Box<Value>>,
}

impl Failure {
    pub fn new(type_name: &str, kind: Kind, message: impl Into<String>) -> Self {
        Failure {
            type_name: type_name.to_string(),
            kind,
            status: None,
            message: message.into(),
            detail: None,
            upstream_message: None,
            retry_after: None,
            usage: None,
            safe: None,
            actual_model: None,
        }
    }

    pub fn runtime(message: impl Into<String>) -> Self {
        Self::new("RuntimeError", Kind::Other, message)
    }

    pub fn value(message: impl Into<String>) -> Self {
        Self::new("ValueError", Kind::Value, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new("TimeoutError", Kind::Timeout, message)
    }

    pub fn with_usage(mut self, usage: Value) -> Self {
        self.usage = Some(Box::new(usage));
        self
    }

    pub fn with_status(mut self, status: Option<u16>) -> Self {
        self.status = status;
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn is_value(&self) -> bool {
        self.kind == Kind::Value
    }

    pub fn with_safe(mut self, class: &'static str, detail: impl Into<String>) -> Self {
        self.safe = Some((class, detail.into()));
        self
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

fn agent(follow_redirects: bool) -> &'static ureq::Agent {
    static FOLLOW: OnceLock<ureq::Agent> = OnceLock::new();
    static NO_FOLLOW: OnceLock<ureq::Agent> = OnceLock::new();
    let cell = if follow_redirects {
        &FOLLOW
    } else {
        &NO_FOLLOW
    };
    cell.get_or_init(|| {
        ureq::AgentBuilder::new()
            .redirects(if follow_redirects { 5 } else { 0 })
            .user_agent("routewise/0.3.0")
            .build()
    })
}

fn reason(code: u16) -> &'static str {
    match code {
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Request Entity Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

fn status_failure(code: u16, resp: ureq::Response) -> Failure {
    let retry_after = resp.header("retry-after").map(str::to_string);
    let mut raw = String::new();
    let _ = resp.into_reader().take(2000).read_to_string(&mut raw);
    let upstream = if raw.trim_start().starts_with('{') {
        serde_json::from_str::<Value>(&raw).ok().and_then(|v| {
            let err = v.get("error")?.clone();
            match err {
                Value::Object(ref o) => {
                    o.get("message").and_then(Value::as_str).map(str::to_string)
                }
                Value::String(s) => Some(s),
                Value::Null => None,
                other => Some(other.to_string()),
            }
        })
    } else {
        None
    };
    Failure {
        type_name: "HTTPError".into(),
        kind: Kind::Http,
        status: Some(code),
        message: format!("HTTP Error {}: {}", code, reason(code)),
        detail: None,
        upstream_message: upstream.filter(|s| !s.is_empty()),
        retry_after,
        usage: None,
        safe: None,
        actual_model: None,
    }
}

fn transport_failure(err: &ureq::Transport) -> Failure {
    let text = err.to_string();
    let low = text.to_lowercase();
    if low.contains("timed out") || low.contains("timeout") {
        Failure::timeout(format!("timed out ({})", text))
    } else {
        Failure::new(
            "URLError",
            Kind::Connection,
            format!("<urlopen error {}>", text),
        )
    }
}

fn map_err(err: ureq::Error) -> Failure {
    match err {
        ureq::Error::Status(code, resp) => status_failure(code, resp),
        ureq::Error::Transport(t) => transport_failure(&t),
    }
}

fn io_failure(err: std::io::Error) -> Failure {
    if err.kind() == std::io::ErrorKind::TimedOut || err.kind() == std::io::ErrorKind::WouldBlock {
        Failure::timeout("The read operation timed out")
    } else {
        Failure::new("OSError", Kind::Connection, err.to_string())
    }
}

pub struct Request<'a> {
    pub url: &'a str,
    pub headers: Vec<(&'a str, String)>,
    pub timeout: f64,
    pub follow_redirects: bool,
}

impl<'a> Request<'a> {
    pub fn new(url: &'a str, timeout: f64) -> Self {
        Request {
            url,
            headers: Vec::new(),
            timeout,
            follow_redirects: true,
        }
    }

    pub fn bearer(mut self, key: &str) -> Self {
        self.headers
            .push(("Authorization", format!("Bearer {}", key)));
        self
    }

    pub fn header(mut self, name: &'a str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    pub fn no_redirects(mut self) -> Self {
        self.follow_redirects = false;
        self
    }

    fn build(&self, method: &str) -> ureq::Request {
        let mut req = agent(self.follow_redirects)
            .request(method, self.url)
            .timeout(Duration::from_secs_f64(self.timeout));
        for (name, value) in &self.headers {
            req = req.set(name, value);
        }
        req
    }

    fn check(resp: ureq::Response) -> Result<ureq::Response, Failure> {
        let code = resp.status();
        if (200..300).contains(&code) {
            Ok(resp)
        } else {
            Err(status_failure(code, resp))
        }
    }

    pub fn get_json(&self) -> Result<Value, Failure> {
        let resp = self.build("GET").call().map_err(map_err)?;
        read_json(Self::check(resp)?)
    }

    pub fn post_json(&self, body: &Value) -> Result<Value, Failure> {
        let resp = self
            .build("POST")
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
            .map_err(map_err)?;
        read_json(Self::check(resp)?)
    }

    /// POST and hand back the status plus a line reader over the live body (SSE).
    pub fn post_stream(&self, body: &Value) -> Result<(u16, Box<dyn BufRead + Send>), Failure> {
        let resp = self
            .build("POST")
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
            .map_err(map_err)?;
        let resp = Self::check(resp)?;
        let status = resp.status();
        Ok((status, Box::new(BufReader::new(resp.into_reader()))))
    }
}

fn read_json(resp: ureq::Response) -> Result<Value, Failure> {
    let mut text = String::new();
    resp.into_reader()
        .take(64 * 1024 * 1024)
        .read_to_string(&mut text)
        .map_err(io_failure)?;
    serde_json::from_str(&text)
        .map_err(|e| Failure::new("JSONDecodeError", Kind::Value, e.to_string()))
}

/// Map a streaming read error onto a Failure.
pub fn stream_failure(err: std::io::Error) -> Failure {
    io_failure(err)
}

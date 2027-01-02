//! HTTP glue: one axum fallback handler hands every request to blocking code
//! (the Python handler was a synchronous thread per request). Blocking code
//! answers through a `Sink`: either one full response, or SSE headers followed
//! by streamed chunks.

use crate::access::{credentials::{self, Api}, dashboard_users::LoginThrottle};
use crate::{api::management, application::proxy, info, util};
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc::{channel, Receiver, Sender};

pub const MAX_REQUEST: usize = 16 * 1024 * 1024;

/// Process-wide router state (the Python `Handler` class attributes plus management globals).
pub struct App {
    pub(crate) factory: crate::application::factory::Pilot,
    pub progress: crate::api::client_progress::Registry,
    pub dag: crate::application::orchestration_dag::Engine,
    pub runtime: crate::application::orchestration_runtime::Runtime,
    pub cfg: RwLock<Value>,
    pub local_token: String,
    pub config_path: PathBuf,
    pub port: u16,
    /// Session id -> last routing decision (Python `Handler.states`).
    pub states: Mutex<Map<String, Value>>,
    /// `management.LOCK`: serializes routing decisions and config writes.
    pub lock: Mutex<()>,
    /// Dashboard cookie -> (email, expiry).
    pub sessions: Mutex<HashMap<String, (String, f64)>>,
    /// Serialize login against password resets and account removal.
    pub account_lock: Mutex<()>,
    pub client_tokens_write: Mutex<()>,
    pub throttle: LoginThrottle,
    pub verified_keys: Mutex<HashMap<String, f64>>,
}

impl App {
    pub fn cfg(&self) -> Value {
        self.cfg.read().map(|c| c.clone()).unwrap_or(Value::Null)
    }

    pub fn key(&self) -> String {
        credentials::key(Api::OpenRouter)
    }
}

/// One parsed request, owned so it can move to a blocking thread.
pub struct Req {
    pub method: String,
    /// Path plus query string, exactly as `BaseHTTPRequestHandler.path`.
    pub path: String,
    pub headers: HeaderMap,
    pub peer: String,
    pub body: Bytes,
}

impl Req {
    pub fn header(&self, name: &str) -> &str {
        crate::api::clients::hget(&self.headers, name)
    }

    /// Path without the query string.
    pub fn route(&self) -> &str {
        self.path.split('?').next().unwrap_or("")
    }

    /// `parse_qs` of the query string (first value per key is what callers use).
    pub fn query(&self) -> HashMap<String, Vec<String>> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        let Some((_, q)) = self.path.split_once('?') else {
            return out;
        };
        for pair in q.split(['&', ';']) {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if v.is_empty() {
                continue; // parse_qs drops blank values by default
            }
            let dec = |s: &str| {
                percent_encoding::percent_decode_str(&s.replace('+', " "))
                    .decode_utf8_lossy()
                    .into_owned()
            };
            out.entry(dec(k)).or_default().push(dec(v));
        }
        out
    }

    pub fn q1(&self, key: &str) -> Option<String> {
        self.query().get(key).and_then(|v| v.first().cloned())
    }
}

pub enum Msg {
    Full {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Open {
        status: u16,
    },
    Data(Vec<u8>),
}

struct SinkInner {
    orchestration: Arc<std::sync::OnceLock<String>>,
    tx: Sender<Msg>,
    sse_open: AtomicBool,
    responded: AtomicBool,
}

/// Response channel from blocking code back to the async handler.
#[derive(Clone)]
pub struct Sink(Arc<SinkInner>);

#[derive(Debug)]
pub struct Closed;

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod stream_tests {
    use super::*;

    #[test]
    fn slow_client_applies_backpressure_until_disconnect() {
        let (sink, rx) = Sink::new();
        let (done, pending) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            let mut sent = 0;
            while sent < 256 && sink.write(vec![0]).is_ok() {
                sent += 1;
            }
            let _ = done.send(sent);
        });
        let premature = pending.recv_timeout(std::time::Duration::from_millis(120));
        drop(rx);
        producer.join().unwrap();
        assert!(
            premature.is_err(),
            "producer exhausted input instead of waiting for client"
        );
        assert!(pending.recv().unwrap() < 256);
    }
}

impl Sink {
    pub fn scope(&self,id:&str){let _=self.0.orchestration.set(id.to_owned());}
    pub async fn closed(&self){self.0.tx.closed().await}
    pub fn disconnected(&self)->bool{self.0.tx.is_closed()}

    pub(crate) fn new() -> (Sink, Receiver<Msg>) {
        // Bound queued chunks so slow SSE clients backpressure the producer.
        let (tx, rx) = channel(16);
        (
            Sink(Arc::new(SinkInner {
                orchestration: Default::default(),
                tx,
                sse_open: AtomicBool::new(false),
                responded: AtomicBool::new(false),
            })),
            rx,
        )
    }

    pub fn sse_open(&self) -> bool {
        self.0.sse_open.load(Ordering::SeqCst)
    }

    pub fn responded(&self) -> bool {
        self.0.responded.load(Ordering::SeqCst)
    }

    pub fn send(&self, status: u16, headers: Vec<(String, String)>, body: Vec<u8>) {
        if self.0.responded.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.0.tx.blocking_send(Msg::Full {
            status,
            headers,
            body,
        });
    }

    pub fn send_json(&self, status: u16, obj: &Value) {
        let body = serde_json::to_vec(obj).unwrap_or_default();
        self.send(
            status,
            vec![
                ("Cache-Control".into(), "no-store".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body,
        );
    }

    pub fn error(&self, status: u16, message: &str) {
        self.send_json(status, &json!({"error": {"message": message}}));
    }

    /// Send SSE headers once; later writers reuse the open stream.
    pub fn open_sse(&self, status: u16) {
        if self.0.sse_open.swap(true, Ordering::SeqCst) {
            return;
        }
        self.0.responded.store(true, Ordering::SeqCst);
        let _ = self.0.tx.blocking_send(Msg::Open { status });
    }

    pub fn write(&self, data: Vec<u8>) -> Result<(), Closed> {
        self.0.tx.blocking_send(Msg::Data(data)).map_err(|_| Closed)
    }

    pub fn sse_error(&self, message: &str) {
        let payload = json!({"error": {"message": message}});
        let _ = self.write(format!("data: {}\n\ndata: [DONE]\n\n", payload).into_bytes());
    }
}

fn response(status: u16, headers: Vec<(String, String)>, body: Body) -> Response<Body> {
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (k, v) in headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            resp.headers_mut().append(name, value);
        }
    }
    resp
}

async fn handle(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request<Body>,
) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let method = parts.method.to_string();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    let bytes = if (method == "POST" && super::factory::tail(parts.uri.path()).is_some())
        || (method == "PUT" && super::factory::policy_tail(parts.uri.path()).is_some())
        || (matches!(method.as_str(), "POST" | "PUT") && super::factory::registry_tail(parts.uri.path()).is_some()) {
        let max = super::factory::MAX_BODY;
        axum::body::to_bytes(body, max)
            .await
            .unwrap_or_else(|_| Bytes::from(vec![0; max + 1]))
    } else if method == "PUT" && crate::api::orchestration_control::route_tail(parts.uri.path()).is_some() {
        let max = crate::api::orchestration_control::MAX_BODY;
        axum::body::to_bytes(body, max)
            .await
            .unwrap_or_else(|_| Bytes::from(vec![0; max + 1]))
    } else if method == "POST" {
        axum::body::to_bytes(body, MAX_REQUEST + 1)
            .await
            .unwrap_or_default()
    } else {
        Bytes::new()
    };
    let r = Req {
        method: method.clone(),
        path: path.clone(),
        headers: parts.headers,
        peer: peer.ip().to_string(),
        body: bytes,
    };
    let (sink, mut rx) = Sink::new();
    let scope = sink.0.orchestration.clone();
    let task = tokio::task::spawn_blocking(move || dispatch(&app, &r, &sink));
    let first = rx.recv().await;
    let mut resp = match first {
        Some(Msg::Full {
            status,
            headers,
            body,
        }) => response(status, headers, Body::from(body)),
        Some(Msg::Open { status }) => {
            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                loop {
                    match rx.recv().await {
                        Some(Msg::Data(d)) => {
                            return Some((Ok::<Bytes, Infallible>(Bytes::from(d)), rx))
                        }
                        Some(_) => continue,
                        None => return None,
                    }
                }
            });
            response(
                status,
                vec![
                    ("Content-Type".into(), "text/event-stream".into()),
                    ("Cache-Control".into(), "no-cache".into()),
                ],
                Body::from_stream(stream),
            )
        }
        Some(Msg::Data(_)) | None => {
            let _ = task.await;
            response(
                502,
                vec![("Content-Type".into(), "application/json".into())],
                Body::from(r#"{"error":{"message":"Backend unavailable; see provider status"}}"#),
            )
        }
    };
    if let Some(id)=scope.get() {
        let value = HeaderValue::from_str(id).expect("generated Orchestration ID");
        resp.headers_mut().insert("x-routewise-orchestration", value.clone());
        resp.headers_mut().insert("x-routewise-swarm", value);
    }
    info!(
        "routewise.proxy",
        "{} - \"{} {} HTTP/1.1\" {} -",
        peer.ip(),
        method,
        if path.starts_with(crate::api::orchestration_control::API_PREFIX) || path.starts_with(crate::api::orchestration_control::LEGACY_API_PREFIX) {
            crate::api::orchestration_control::API_PREFIX
        } else {
            path.split('?').next().unwrap_or("")
        },
        resp.status().as_u16()
    );
    resp
}

fn dispatch(app: &App, req: &Req, sink: &Sink) {
    if let Some(tail) = super::factory::policy_tail(req.route()) {
        return super::factory::handle_policy(app, req, sink, tail, false);
    }
    if let Some(tail) = super::factory::registry_tail(req.route()) {
        return super::factory::handle_policy(app, req, sink, tail, true);
    }
    if req.route() == super::factory::PROJECTS {
        return super::factory::handle(app, req, sink, None);
    }
    if let Some(tail) = super::factory::tail(req.route()) {
        return super::factory::handle(app, req, sink, Some(tail));
    }
    if req.route() == "/api/clients" {
        return crate::access::client_tokens::handle(app, req, sink);
    }
    if let Some(tail) = crate::api::orchestration_control::route_tail(req.route()) {
        return crate::api::orchestration_control::handle(app, req, sink, tail);
    }
    match req.method.as_str() {
        "GET" => do_get(app, req, sink),
        "POST" => do_post(app, req, sink),
        other => sink.send(
            501,
            vec![("Content-Type".into(), "text/html;charset=utf-8".into())],
            format!(
                "Error response\nError code: 501\nMessage: Unsupported method ('{}').\n",
                other
            )
            .into_bytes(),
        ),
    }
    if !sink.responded() {
        sink.error(502, "Backend unavailable; see provider status");
    }
}

// ------------------------------------------------------------------ dashboard

const REACT_DASHBOARD_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self' https://github.com";

fn mime_for(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        _ => return None,
    })
}

fn send_dashboard_file(sink: &Sink, path: &std::path::Path, mime: &str, cache: &str, csp: &str) {
    match std::fs::read(path) {
        Ok(data) => sink.send(
            200,
            vec![
                ("Cache-Control".into(), cache.into()),
                ("Referrer-Policy".into(), "no-referrer".into()),
                ("Content-Type".into(), mime.into()),
                ("Content-Security-Policy".into(), csp.into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
            ],
            data,
        ),
        Err(_) => sink.error(404, "not found"),
    }
}

fn serve_dashboard_index(sink: &Sink) {
    let index = crate::persistence::paths::dashboard_index();
    if index.is_file() {
        return send_dashboard_file(
            sink,
            &index,
            "text/html; charset=utf-8",
            "no-store",
            REACT_DASHBOARD_CSP,
        );
    }
    sink.error(404, "dashboard not installed");
}

fn serve_dashboard_asset(sink: &Sink, rel: &str) {
    let not_found = || sink.error(404, "not found");
    if !crate::persistence::paths::dashboard_index().is_file() {
        return not_found();
    }
    let decoded = percent_encoding::percent_decode_str(rel)
        .decode_utf8_lossy()
        .into_owned();
    if decoded.is_empty() || decoded.starts_with('/') || decoded.split('/').any(|p| p == "..") {
        return not_found();
    }
    let Ok(base) = crate::persistence::paths::dashboard_dir().canonicalize() else {
        return not_found();
    };
    let Ok(candidate) = base.join(&decoded).canonicalize() else {
        return not_found();
    };
    let Ok(relative) = candidate.strip_prefix(&base) else {
        return not_found();
    };
    if !candidate.is_file() {
        return not_found();
    }
    let ext = candidate
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let Some(mime) = mime_for(&ext) else {
        return not_found();
    };
    let hashed = relative.components().any(|c| c.as_os_str() == "assets");
    let cache = if hashed {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    };
    send_dashboard_file(sink, &candidate, mime, cache, REACT_DASHBOARD_CSP);
}

// ------------------------------------------------------------------ GET / POST

// Only ship the public client runtime built into this binary, never host files.
fn client_installer() -> String {
    let mut script = String::from(r#"#!/bin/sh
set -eu
umask 077
if ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 22 ? 0 : 1)' 2>/dev/null; then
    printf '%s\n' 'Routewise requires Node.js 22+. Install or select it in this terminal and retry.' >&2
    exit 1
fi
dir=$(mktemp -d "${TMPDIR:-/tmp}/routewise.XXXXXXXX")
trap 'rm -rf -- "$dir"' EXIT
mkdir "$dir/clients" "$dir/acp"
"#);
    macro_rules! bundle {
        ($path:literal) => {
            script.push_str(concat!(
                "cat >\"$dir/", $path, "\" <<'ROUTEWISE_MODULE_END'\n",
                include_str!(concat!("../../integrations/", $path)),
                "\nROUTEWISE_MODULE_END\n"
            ));
        };
    }
    bundle!("clients/setup.mjs");
    bundle!("clients/connection.mjs");
    bundle!("clients/jsonc.mjs");
    bundle!("clients/local-files.mjs");
    bundle!("clients/launch-acp.mjs");
    bundle!("acp/routewise-acp.mjs");
    script.push_str("node \"$dir/clients/setup.mjs\" \"$@\"\n");
    script
}

fn do_get(app: &App, req: &Req, sink: &Sink) {
    if !management::local_request(app, req) {
        return sink.error(403, "loopback host required");
    }
    if matches!(req.route(), "/v1/worker/live" | "/v1/worker/image") {
        return crate::api::client_progress::get(app, req, sink);
    }
    if req.path.starts_with("/api/") && management::get(app, req, sink) {
        return;
    }
    if req.path == "/install-client.sh" {
        return sink.send(
            200,
            vec![
                ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                ("Cache-Control".into(), "no-store".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
            ],
            client_installer().into_bytes(),
        );
    }
    if req.path == "/dashboard" {
        return serve_dashboard_index(sink);
    }
    if let Some(rel) = req.path.strip_prefix("/dashboard/") {
        return serve_dashboard_asset(sink, rel);
    }
    proxy::get(app, req, sink);
}

fn do_post(app: &App, req: &Req, sink: &Sink) {
    if let Err(f) = handle_post(app, req, sink) {
        if f.type_name=="AdmissionDenied" && !sink.sse_open(){return sink.error(429,"Inference admission denied");}
        if f.is_value() {
            let message = if req.path.starts_with("/api/") {
                f.message.clone()
            } else {
                "Invalid request or backend response".into()
            };
            return sink.error(400, &message);
        }
        crate::warn!("routewise.proxy", "request failed: {}", f.type_name);
        if sink.sse_open() {
            return sink.sse_error("Backend unavailable; see provider status");
        }
        sink.error(502, "Backend unavailable; see provider status");
    }
}

fn handle_post(app: &App, req: &Req, sink: &Sink) -> Result<(), crate::upstream::http::Failure> {
    if !management::local_request(app, req) {
        sink.error(403, "same-origin loopback required");
        return Ok(());
    }
    let scoped_client = if req.path == "/v1/chat/completions" {
        crate::access::client_tokens::authenticate(req)
    } else {
        None
    };
    let authenticated = if req.route().starts_with("/v1/") {
        scoped_client.is_some()
    } else if management::session_only(req.route()) {
        management::session_user(app, req).is_some_and(|u| management::ready_account(&u))
    } else {
        management::authorized(app, req)
    };
    if !management::UNAUTHENTICATED_POSTS.contains(&req.path.as_str()) && !authenticated {
        let message = if management::session_only(req.route()) {
            "Sign in to continue"
        } else {
            "Invalid client key"
        };
        sink.error(401, message);
        return Ok(());
    }
    let length = req.header("Content-Length");
    let size: i64 = if length.is_empty() {
        0
    } else {
        match length.trim().parse() {
            Ok(n) => n,
            Err(_) => {
                sink.error(400, "invalid content length");
                return Ok(());
            }
        }
    };
    if size < 1 || size as usize > MAX_REQUEST {
        sink.error(413, "invalid request size");
        return Ok(());
    }
    let raw = &req.body[..req.body.len().min(size as usize)];
    let Ok(body) = serde_json::from_slice::<Value>(raw) else {
        sink.error(400, "malformed JSON");
        return Ok(());
    };
    if !body.is_object() {
        sink.error(400, "JSON object required");
        return Ok(());
    }
    if req.path.starts_with("/api/") && management::post(app, req, &body, sink)? {
        return Ok(());
    }
    if req.path == "/v1/chat/completions" {
        if req.header("X-Routewise-Bridge") == "acp" && app.cfg()["acp"]["enabled"] != true {
            sink.error(403, "ACP disabled");
            return Ok(());
        }
        let mut body = body;
        if let Err(reason) = crate::routing::vision::normalize(&mut body) {
            sink.error(400, reason);
            return Ok(());
        }
        let Some(client) = scoped_client.as_ref() else {
            sink.error(401, "Invalid client key");
            return Ok(());
        };
        return crate::api::client_progress::run(app, req, sink, || proxy::chat(app, req, body, sink, client));
    }
    sink.error(404, "not found");
    Ok(())
}

pub async fn serve(app: Arc<App>) -> std::io::Result<()> {
    let port = app.port;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    app.dag.attach(&app);
    let router = axum::Router::new().fallback(handle).with_state(app);
    tokio::spawn(crate::persistence::storage::monitor());
    info!("routewise.proxy", "listening on 127.0.0.1:{}", port);
    axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = async { match term.as_mut() { Some(t) => { t.recv().await; }, None => std::future::pending::<()>().await } } => {},
            }
        })
        .await
}

/// Build the process state the way `proxy.main` did.
pub fn build_app(port: u16) -> Result<App, String> {
    let config_path = crate::persistence::paths::routes_file();
    let cfg = crate::routing::router::read_config(None).map_err(|e| e.to_string())?;
    crate::routing::validate::validate(&cfg)?;
    let key = credentials::key(Api::OpenRouter);
    let token = std::fs::read_to_string(crate::persistence::paths::token_file())
        .map_err(|e| {
            format!(
                "cannot read proxy token {}: {}",
                crate::persistence::paths::token_file().display(),
                e
            )
        })?
        .trim()
        .to_string();
    if token.is_empty() {
        return Err("Empty local proxy token".into());
    }
    crate::access::dashboard_users::ensure_seeded().map_err(|e| format!("{:?}", e))?;
    info!("routewise.proxy", "key available={}", !key.is_empty());
    let _ = util::now();
    Ok(App {
        factory: crate::application::factory::Pilot::load(),
        progress: Default::default(),
        dag: Default::default(),
        runtime: crate::application::orchestration_runtime::Runtime::new(&cfg)?,
        cfg: RwLock::new(cfg),
        local_token: token,
        config_path,
        port,
        states: Mutex::new(Map::new()),
        lock: Mutex::new(()),
        sessions: Mutex::new(HashMap::new()),
        account_lock: Mutex::new(()),
        client_tokens_write: Mutex::new(()),
        throttle: LoginThrottle::default(),
        verified_keys: Mutex::new(HashMap::new()),
    })
}

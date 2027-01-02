//! Local authenticated management API; never returns credential material.

use crate::application::evolution::{live, metrics, store};
use crate::upstream::http::{Failure, Request};
use crate::api::server::{App, Req, Sink};
use crate::access::credentials::{self, Api};
use crate::{
    access::{dashboard_users as users, device_login},
    upstream::apikey,
    routing::{catalog, matrix, validate},
    upstream::{custom, go, proc, providers},
    persistence::{live_events, paths},
    {util},
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

pub const SESSION_SECONDS: i64 = 12 * 3600;
pub const PUBLIC_READS: [&str; 3] = ["/api/stats", "/api/activity/summary", "/api/limits"];
pub const UNAUTHENTICATED_POSTS: [&str; 2] = ["/api/session", "/api/logout"];
const EDITABLE: [&str; 22] = [
    crate::upstream::inference::FIELD,
    "routes",
    "model_selection",
    "decision_model",
    "premium_enabled",
    "minimum_openrouter_balance_usd",
    "simple_economy",
    "simple_reset_affinity",
    "quick_action",
    "budget_enabled",
    "min_confidence",
    "allow_delegation",
    "decision_backends",
    "allowed_hosts",
    "fallback_free_only",
    "routing_mode",
    "pool",
    "claude_worker",
    "anthropic_direct",
    "matrix_refresh",
    "evolution",
    "custom_providers",
];

/// Parse a Host header like `urlsplit('scheme://' + host)`: (lowercased hostname, port).
/// `Err` when the port is not a valid number (Python raises ValueError).
fn split_host(host: &str) -> Result<(Option<String>, Option<u16>), ()> {
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        let Some((inner, after)) = rest.split_once(']') else {
            return Err(());
        };
        let port = after.strip_prefix(':');
        if !after.is_empty() && port.is_none() {
            return Ok((Some(inner.to_lowercase()), None));
        }
        (inner.to_string(), port)
    } else {
        match host.rsplit_once(':') {
            Some((n, p)) => (n.to_string(), Some(p)),
            None => (host.to_string(), None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(p) => {
            let n: u32 = p.parse().map_err(|_| ())?;
            if n > 65535 {
                return Err(());
            }
            Some(n as u16)
        }
    };
    let name = name.to_lowercase();
    Ok(((!name.is_empty()).then_some(name), port))
}

/// True only for 127.0.0.1/localhost/::1 on the router's own port.
pub fn strict_loopback(app: &App, req: &Req) -> bool {
    let host = req.header("Host");
    let Ok((name, port)) = split_host(host) else {
        return false;
    };
    if !matches!(
        name.as_deref(),
        Some("127.0.0.1") | Some("localhost") | Some("::1")
    ) || port != Some(app.port)
    {
        return false;
    }
    let origin = req.header("Origin");
    origin.is_empty() || origin == format!("http://{}", host)
}

/// Exact-match an allow-listed DNS name served over HTTPS:443 (Tailscale Serve).
pub fn allowed_host_request(app: &App, req: &Req) -> bool {
    let host = req.header("Host");
    let Ok((Some(name), port)) = split_host(host) else {
        return false;
    };
    let cfg = app.cfg();
    let allowed = util::get(&cfg, "allowed_hosts")
        .as_array()
        .map(|a| a.iter().any(|h| h.as_str() == Some(name.as_str())))
        .unwrap_or(false);
    if !allowed || !matches!(port, None | Some(443)) {
        return false;
    }
    let origin = req.header("Origin");
    origin.is_empty() || origin == format!("https://{}", host)
}

pub fn local_request(app: &App, req: &Req) -> bool {
    let all = req.headers.get_all("origin");
    let mut origins = all.iter();
    if origins.next().is_some_and(|v| v.to_str().map_or(true, str::is_empty))
        || origins.next().is_some()
    {
        return false;
    }
    strict_loopback(app, req) || allowed_host_request(app, req)
}

pub fn session_only(path: &str) -> bool {
matches!(path, "/api/integrations/opencode-go/key" | "/api/acp" | "/api/config" | "/api/activity" | "/api/activity/flow" | "/api/worker/live" | "/api/evolution" | "/api/evolution/live")
}

pub fn ready_account(email: &str) -> bool {
    users::public_view(email).is_some_and(|u| u["must_change_password"].as_bool() == Some(false))
}

pub fn legacy_config(mut cfg: Value) -> Value {
    crate::upstream::inference::resolve_config(&mut cfg);
    if let Some(o) = cfg.as_object_mut() {
        o.remove("orchestration");
        o.remove("swarm"); // Never expose pre-migration private configuration.
    }
    cfg
}

pub(super) fn session_cookie(req: &Req) -> Option<String> {
    req.header("Cookie").split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k.trim() == "rw_session").then(|| v.trim().trim_matches('"').to_string())
    })
}

/// E-mail of the signed-in dashboard account, or None.
pub fn session_user(app: &App, req: &Req) -> Option<String> {
    let value = session_cookie(req).filter(|v| !v.is_empty())?;
    let mut sessions = app.sessions.lock().ok()?;
    match sessions.get(&value) {
        Some((email, exp)) if *exp > util::now() => Some(email.clone()),
        _ => {
            sessions.remove(&value);
            None
        }
    }
}

pub fn authorized(app: &App, req: &Req) -> bool {
    session_user(app, req).is_some_and(|email| {
        matches!(req.route(), "/api/me" | "/api/account/password") || ready_account(&email)
    })
}

fn drop_sessions(app: &App, email: &str, keep: Option<&str>) {
    if let Ok(mut s) = app.sessions.lock() {
        s.retain(|v, (e, _)| e != email || Some(v.as_str()) == keep);
    }
}

fn run(args: &[&str]) -> Option<proc::Output> {
    let exe = util::which(args[0])?;
    proc::quick(&exe, &args[1..], 15.0)
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("regex")
}

/// Per-provider sign-in state. CLI text, account identifiers and tokens never leave here.
pub fn status(app: &App) -> Value {
    let key = credentials::snapshot(Api::OpenRouter).key;
    let verified_at = if key.is_empty() {
        0.0
    } else {
        app.verified_keys
            .lock()
            .ok()
            .and_then(|v| v.get(&util::sha256_hex(key.as_bytes())).copied())
            .unwrap_or(0.0)
    };
    let verified = util::now() - verified_at < 300.0;
    let codex = providers::codex_signed_in();
    let go_labels: Vec<String> = go::go_credentials().into_iter().map(|(l, _)| l).collect();
    let claude = providers::claude_signed_in();
    let or_state = if verified {
        "key_verified"
    } else if !key.is_empty() {
        "configured"
    } else {
        "missing"
    };
    json!({
        "openrouter": {"label": "OpenRouter", "access_mode": "api", "state": or_state,
                       "signed_in": !key.is_empty(), "verified": verified,
                       "verified_at": if verified_at != 0.0 { util::f64v(verified_at) } else { Value::Null },
                       "note": "API key for Jev decisions, budget and free models. Presence is not connectivity; use Verify"},
        "openai-codex": {"label": "ChatGPT / Codex", "access_mode": "subscription",
                         "state": if codex { "signed_in" } else { "signed_out" }, "signed_in": codex,
                         "device_login": device_login::available("openai-codex"),
                         "note": "Codex CLI sign-in on the router host. Starting a new sign-in replaces the current one"},
        "opencode-go": {"label": "OpenCode Go", "access_mode": "subscription",
                        "state": if go_labels.is_empty() { "signed_out" } else { "signed_in" },
                        "signed_in": !go_labels.is_empty(), "credentials": go_labels,
                        "device_login": device_login::available("opencode-go"),
                        "note": "Model requests use an eligible Go key first, then Console on an authorization error"},
        "openai-api": api_entry(Api::OpenAi, "OpenAI API key. Serves the Codex seat when the Codex CLI is missing or signed out; billed per token"),
        "anthropic-api": api_entry(Api::Anthropic, "Anthropic API key. Serves the Claude seat when the Claude Code CLI is missing or signed out; billed per token"),
        "claude-code": {"label": "Claude Code", "access_mode": "subscription",
                        "state": match claude { Some(true) => "signed_in", Some(false) => "signed_out", None => "cli_missing" },
                        "signed_in": claude == Some(true), "device_login": false,
                        "note": "Used by the Claude Code worker; sign in on the host with the Claude CLI"},
    })
}

/// Dashboard card for a key-based provider; the key itself never leaves `credentials`.
fn api_entry(api: Api, note: &str) -> Value {
    let credentials::Snapshot { key, source, .. } = credentials::snapshot(api);
    json!({"label": api.label(), "access_mode": "api",
           "state": if key.is_empty() { "missing" } else { "configured" },
           "signed_in": !key.is_empty(), "source": source.label(), "note": note})
}

pub fn machine_label() -> Option<String> {
    util::read_json(&paths::dashboard_host())
        .and_then(|v| util::get_str(&v, "machine").map(str::to_string))
}

pub fn system_info(app: &App) -> Value {
    let root = paths::repo_root();
    let revision = run(&[
        "git",
        "-C",
        &root.to_string_lossy(),
        "rev-parse",
        "--short",
        "HEAD",
    ])
    .filter(|r| r.success())
    .map(|r| r.stdout.trim().to_string());
    json!({
        "machine": machine_label().unwrap_or_default(),
        "hostname": util::hostname(),
        "revision": revision,
        "config_path": app.config_path.to_string_lossy(),
        "token_fingerprint": if app.local_token.is_empty() { Value::Null } else {
            json!(util::sha256_hex(app.local_token.as_bytes())[..12].to_string()) },
        "matrix": matrix::matrix_status(&app.cfg()),
        "session_hours": SESSION_SECONDS / 3600,
        "implementation": "rust",
    })
}

fn evolution_report(req: &Req) -> Result<Value, Failure> {
    let int_param = |name: &str, default: i64| {
        req.q1(name)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .map(|v| v.max(1))
            .unwrap_or(default)
    };
    let days = int_param("days", 7);
    let min_sample = int_param("min_sample", metrics::DEFAULT_MIN_SAMPLE);
    let end = util::now_i();
    let start = end - days * 86400;
    let prior_start = start - days * 86400;
    let db = store::connect().map_err(db_failure)?;
    let rows = store::fetch_first_pass_rows(&db, prior_start).map_err(db_failure)?;
    Ok(
        json!({"rows": metrics::compute_aggregate(&rows, start, end, prior_start, start, min_sample)}),
    )
}

pub fn db_failure(e: rusqlite::Error) -> Failure {
    Failure::new("OperationalError", crate::upstream::http::Kind::Other, e.to_string())
}

fn device_provider(path: &str) -> Option<&str> {
    path.strip_prefix("/api/integrations/")?
        .strip_suffix("/device-login")
}

/// Management GETs. Returns true when the request was answered here.
pub fn get(app: &App, req: &Req, sink: &Sink) -> bool {
    if !local_request(app, req) {
        sink.error(403, "loopback host required");
        return true;
    }
    let path = req.route();
    // Public dashboard reads stay anonymous. An explicit credential must be valid;
    // client status gets aggregate usage and redacted limits, never a forced refresh.
    if path == "/api/usage" && crate::access::client_tokens::authenticate(req).is_some() {
        return false;
    }
    if PUBLIC_READS.contains(&path) && !(path == "/api/limits" && req.q1("refresh").is_some()) {
        if req.headers.contains_key("authorization") && crate::access::client_tokens::authenticate(req).is_none() {
            sink.error(401, "Invalid client key");
            return true;
        }
        return false;
    }
    let allowed = if session_only(path) {
        session_user(app, req).is_some_and(|u| ready_account(&u))
    } else {
        authorized(app, req)
    };
    if !allowed {
        sink.error(401, "Sign in to continue");
        return true;
    }
    let answered = (|| -> Result<bool, Failure> {
        match path {
            "/api/acp" => sink.send_json(200, &crate::upstream::acp::status(&app.cfg())),
            "/api/activity/flow" => {
                if session_user(app, req).as_deref() != Some(users::administrator_email().as_str()) {
                    sink.error(403, "Administrator required");
                } else if req.q1("history").as_deref() == Some("1") {
                    let session = req.q1("session_ref");
                    let offset = req.q1("offset").as_deref().unwrap_or("0").parse::<u32>();
                    match offset {
                        Err(_) => sink.error(400, "Invalid history offset"),
                        Ok(n) => match crate::persistence::flow_history::history(session.as_deref(), n) {
                            Ok(rows) => sink.send_json(200, &rows),
                            Err(_) => sink.error(503, "Routing history unavailable"),
                        },
                    }
                } else if req.q1("watch").as_deref() == Some("1") {
                    sink.open_sse(200);
                    let mut revision = u64::MAX;
                    while !sink.disconnected() {
                        let Some(next) = crate::persistence::flow::wait_for_change(revision) else { break };
                        if session_user(app, req).as_deref() != Some(users::administrator_email().as_str()) {
                            break;
                        }
                        let frame = if next == revision { ": keepalive\n\n" } else { "data: changed\n\n" };
                        if sink.write(frame.as_bytes().to_vec()).is_err() { break; }
                        revision = next;
                    }
                } else { sink.send_json(200, &crate::persistence::flow::snapshot()); }
            }
            "/api/config" => sink.send_json(200, &legacy_config(app.cfg())),
            "/api/me" => match session_user(app, req) {
                Some(user) => {
                    sink.send_json(200, &users::public_view(&user).unwrap_or_else(|| json!({})))
                }
                None => sink.error(401, "Sign in to continue"),
            },
            "/api/users" => sink.send_json(200, &json!({"users": users::list_users()})),
            "/api/system" => sink.send_json(200, &system_info(app)),
            "/api/integrations/status" => {
                let mut data = status(app);
                for api in Api::ALL {
                    let state = credentials::snapshot(api);
                    let entry = &mut data[api.provider()];
                    entry["key_present"] = json!(!state.key.is_empty());
                    entry["usage_only"] = json!(state.usage_only);
                    entry["key_revision"] = json!(state.revision);
                }
                data["opencode-go"]["manage_key"] = json!(session_user(app, req).is_some_and(|user| user == users::administrator_email() && ready_account(&user)));
                if data["opencode-go"]["manage_key"] == true {
                    let (key, revision) = go::key_snapshot();
                    data["opencode-go"]["key_revision"] = json!(revision);
                    data["opencode-go"]["key_present"] = json!(key.is_some());
                    data["opencode-go"]["usage_only"] = json!(key.map_or(true, |(_, usage)| usage));
                }
                sink.send_json(200, &data);
            }
            "/api/custom-providers" => sink.send_json(
                200,
                &json!({"providers": custom::public_view(&app.cfg()),
                        "max_providers": custom::MAX_PROVIDERS, "max_models": custom::MAX_MODELS,
                        "default_share": custom::DEFAULT_SHARE}),
            ),
            "/api/evolution" => sink.send_json(200, &evolution_report(req)?),
            "/api/evolution/live" => {
                let hours = req
                    .q1("hours")
                    .and_then(|h| h.trim().parse().ok())
                    .unwrap_or(168);
                sink.send_json(200, &live::summary(hours).map_err(db_failure)?);
            }
        "/api/worker/live" => {
            let (_path_part, query_part) = req.path.split_once('?').unwrap_or((req.path.as_str(), ""));
            let mut sid = "";
            let mut after: usize = 0;
            for kv in query_part.split('&') {
                if let Some((k, v)) = kv.split_once('=') {
                    match k {
                        "session" => sid = v,
                        "after" => after = v.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
            if sid.is_empty() {
                return Err(Failure::value("missing session"));
            }
            // Workers journal under the same session hash used by proxy::chat.
            let key = util::take_chars(sid, 200);
            let hash = util::sha256_hex(key.as_bytes());
            sink.send_json(200, &live_events::read(&hash[..12], after));
        },

            p => match device_provider(p) {
                Some(provider) => sink.send_json(200, &device_login::status(provider)),
                None => return Ok(false),
            },
        }
        Ok(true)
    })();
    match answered {
        Ok(b) => b,
        Err(e) => {
            crate::warn!("routewise.management", "request failed: {} / {}", e.type_name, e.message);
            sink.error(502, "Backend unavailable; see provider status");
            true
        }
    }
}

fn hostname_of_https(host: &str) -> String {
    split_host(host)
        .ok()
        .and_then(|(n, _)| n)
        .unwrap_or_default()
}

/// Management POSTs. `Ok(true)` when answered; `Err(ValueError)` becomes a 400.
pub fn post(app: &App, req: &Req, body: &Value, sink: &Sink) -> Result<bool, Failure> {
    let path = req.path.as_str();
    match path {
        "/api/session" => {
            let _accounts = app.account_lock.lock().map_err(|_| Failure::runtime("accounts unavailable"))?;
            let email = users::normalize_email(util::get(body, "email"));
            if app.throttle.blocked(&email) {
                sink.error(429, "Too many failed attempts. Try again in a few minutes");
                return Ok(true);
            }
            let Some(user) = users::authenticate(&json!(email), util::get(body, "password")) else {
                app.throttle.fail(&email);
                sink.error(401, "E-mail or password is incorrect");
                return Ok(true);
            };
            app.throttle.succeed(&email);
            let token = util::token_urlsafe(32);
            if let Ok(mut s) = app.sessions.lock() {
                let now = util::now();
                s.retain(|_, (_, exp)| *exp >= now);
                s.insert(token.clone(), (user.clone(), now + SESSION_SECONDS as f64));
            }
            let payload = serde_json::to_vec(&users::public_view(&user).unwrap_or(Value::Null))
                .unwrap_or_default();
            let secure = if strict_loopback(app, req) {
                ""
            } else {
                "; Secure"
            };
            sink.send(
                200,
                vec![
                    (
                        "Set-Cookie".into(),
                        format!(
                            "rw_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
                            token, SESSION_SECONDS, secure
                        ),
                    ),
                    ("Content-Type".into(), "application/json".into()),
                    ("Cache-Control".into(), "no-store".into()),
                ],
                payload,
            );
        }
        "/api/logout" => {
            let _config = app.lock.lock().map_err(|_| Failure::runtime("configuration unavailable"))?;
            if let Some(v) = session_cookie(req) {
                if let Ok(mut s) = app.sessions.lock() {
                    s.remove(&v);
                }
            }
            let secure = if strict_loopback(app, req) { "" } else { "; Secure" };
            sink.send(200, vec![
                ("Set-Cookie".into(), format!("rw_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure}")),
                ("Content-Type".into(), "application/json".into()),
                ("Cache-Control".into(), "no-store".into()),
            ], br#"{"status":"signed_out"}"#.to_vec());
        }
        "/api/feedback" => {
            let verdict = match util::get(body, "verdict") {
                Value::String(s) => s.trim().to_lowercase(),
                _ => String::new(),
            };
            if live::feedback_label(&verdict).is_none() {
                sink.error(400, "verdict must be 'good' or 'bad'");
                return Ok(true);
            }
            let field = |k: &str| match util::get(body, k) {
                Value::String(s) => util::take_chars(s, 200),
                v if !util::truthy(v) => String::new(),
                v => util::take_chars(&v.to_string(), 200),
            };
            match live::record_feedback(&verdict, &field("session"), &field("turn_id"))
                .map_err(db_failure)?
            {
                None => sink.error(404, "no delivered answer to attach feedback to"),
                Some(result) => sink.send_json(
                    200,
                    &util::merged(
                        &json!({"status": "recorded"}),
                        result
                            .as_object()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(k, v)| (Box::leak(k.into_boxed_str()) as &str, v))
                            .collect(),
                    ),
                ),
            }
        }
        "/api/account/password" => {
            let _accounts = app.account_lock.lock().map_err(|_| Failure::runtime("accounts unavailable"))?;
            let Some(user) = session_user(app, req) else {
                sink.error(401, "Sign in to change your password");
                return Ok(true);
            };
            match users::change_password(
                &user,
                util::get(body, "current_password"),
                util::get(body, "new_password"),
            ) {
                Ok(()) => {}
                Err(users::UserError::Permission(m)) => {
                    sink.error(403, &m);
                    return Ok(true);
                }
                Err(e) => return Err(e.into()),
            }
            drop_sessions(app, &user, session_cookie(req).as_deref());
            sink.send_json(
                200,
                &json!({"status": "password_changed", "user": users::public_view(&user)}),
            );
        }
        "/api/users" => {
            let _accounts = app.account_lock.lock().map_err(|_| Failure::runtime("accounts unavailable"))?;
            let _config = app.lock.lock().map_err(|_| Failure::runtime("configuration unavailable"))?;
            let Some(acting) = session_user(app, req) else {
                sink.error(403, "Accounts can only be managed from a signed-in session");
                return Ok(true);
            };
            if acting != users::administrator_email() || !ready_account(&acting) {
                sink.error(403, "Only the instance administrator can manage accounts");
                return Ok(true);
            }
            let user = match util::get_str(body, "action") {
                Some("add") => {
                    users::add_user(util::get(body, "email"), util::get(body, "password"))?
                }
                Some("reset_password") => {
                    let u = users::reset_password(
                        util::get(body, "email"),
                        util::get(body, "password"),
                    )?;
                    if let Some(email) = u.as_ref().and_then(|u| util::get_str(u, "email")) {
                        drop_sessions(app, email, None);
                    }
                    u
                }
                Some("remove") => {
                    let email = users::normalize_email(util::get(body, "email"));
                    if crate::api::orchestration_control::owns_records(&app.cfg(), &email) {
                        sink.error(409, "Delete the account's Orchestration records before removing it");
                        return Ok(true);
                    }
                    users::remove_user(util::get(body, "email"), &acting)?;
                    drop_sessions(app, &email, None);
                    None
                }
                _ => {
                    return Err(Failure::value(
                        "action must be add, reset_password or remove",
                    ))
                }
            };
            sink.send_json(
                200,
                &json!({"status": "ok", "user": user, "users": users::list_users()}),
            );
        }
        "/api/system" => {
            if body
                .as_object()
                .map(|o| o.keys().any(|k| k != "machine"))
                .unwrap_or(false)
            {
                return Err(Failure::value("only the machine label can be changed here"));
            }
            let machine = match util::get(body, "machine") {
                Value::String(s) => s.trim().to_string(),
                Value::Null => String::new(),
                v => v.to_string().trim().to_string(),
            };
            static M: OnceLock<Regex> = OnceLock::new();
            if !M
                .get_or_init(|| re(r"^[A-Za-z0-9][A-Za-z0-9 ._-]{0,63}$"))
                .is_match(&machine)
            {
                return Err(Failure::value(
                    "Machine label: letters, numbers, space, dot, dash or underscore, up to 64",
                ));
            }
            util::atomic_json(&paths::dashboard_host(), &json!({"machine": machine}))
                .map_err(|e| Failure::new("OSError", crate::upstream::http::Kind::Other, e.to_string()))?;
            sink.send_json(200, &system_info(app));
        }
        "/api/matrix/refresh" => {
            let started = matrix::force_refresh(&app.key());
            let mut out = json!({"started": started});
            if let (Some(o), Some(s)) = (
                out.as_object_mut(),
                matrix::matrix_status(&app.cfg()).as_object(),
            ) {
                o.extend(s.clone());
            }
            sink.send_json(200, &out);
        }
        "/api/acp" => {
            crate::upstream::acp::validate(body)?;
            let _guard = app.lock.lock();
            let mut cfg = app.cfg();
            cfg["acp"] = body.clone();
            write_config(app, &cfg)?;
            sink.send_json(200, &crate::upstream::acp::status(&cfg));
        }
        "/api/config" => {
            let Some(obj) = body.as_object() else {
                return Err(Failure::value("unknown editable field"));
            };
            if obj.keys().any(|k| k != "context_compaction" && !EDITABLE.contains(&k.as_str())) {
                return Err(Failure::value("unknown editable field"));
            }
            if obj.contains_key("allowed_hosts") && !strict_loopback(app, req) {
                let current = hostname_of_https(req.header("Host"));
                if session_user(app, req).is_none() {
                    sink.error(
                        403,
                        "allowed_hosts can only be changed by a signed-in account or from loopback",
                    );
                    return Ok(true);
                }
                if let Some(list) = obj["allowed_hosts"].as_array() {
                    if !list.iter().any(|h| h.as_str() == Some(current.as_str())) {
                        sink.error(
                            400,
                            &format!(
                                "Keep {} in the list; removing it would lock this session out",
                                current
                            ),
                        );
                        return Ok(true);
                    }
                }
            }
            let _g = app.lock.lock();
            let mut cfg = app.cfg();
            for (key, value) in obj {
                if key == "context_compaction" {
                    let patch = value.as_object().filter(|patch| {
                        patch.keys().all(|k| matches!(k.as_str(), "enabled" | "threshold" | "summarizer"))
                    }).ok_or_else(|| Failure::value("Auto Compress accepts only enabled, threshold and summarizer"))?;
                    validate::context_compaction(value).map_err(Failure::value)?;
                    let mut saved = cfg.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
                    if let Some(choice) = patch.get("summarizer").filter(|v| !v.is_null()) {
                        if saved.get("summarizer") != Some(choice) {
                            let eligible = crate::application::proxy::fixed_subscription_candidates(&cfg, &app.key());
                            if !eligible.iter().any(|row| {
                                choice.as_object().is_some_and(|v| v.len() == 2)
                                    && matches!(choice["provider"].as_str(), Some("openai-codex" | "opencode-go" | "opencode-console"))
                                    && choice["provider"] == row["provider"] && choice["model"] == row["model"]
                            }) {
                                return Err(Failure::value("Choose an available Codex or OpenCode subscription model"));
                            }
                        }
                    }
                    saved.extend(patch.clone());
                    if saved.get("summarizer").is_some_and(Value::is_null) {
                        saved.remove("summarizer");
                    }
                    cfg[key.as_str()] = Value::Object(saved);
                } else if key == "routes" && value.is_object() {
                    let old = util::get(&cfg, "routes").clone();
                    let mut routes = Map::new();
                    for (name, route) in value.as_object().into_iter().flatten() {
                        let merged = if route.is_object() {
                            let mut base = util::get(&old, name)
                                .as_object()
                                .cloned()
                                .unwrap_or_default();
                            base.extend(route.as_object().cloned().unwrap_or_default());
                            Value::Object(base)
                        } else {
                            route.clone()
                        };
                        routes.insert(name.clone(), merged);
                    }
                    cfg["routes"] = Value::Object(routes);
                } else {
                    cfg[key.as_str()] = value.clone();
                }
            }
            validate::validate(&cfg).map_err(Failure::value)?;
            crate::upstream::inference::resolve_config(&mut cfg);
            util::atomic_json(&app.config_path, &cfg)
                .map_err(|e| Failure::new("OSError", crate::upstream::http::Kind::Other, e.to_string()))?;
            if let Ok(mut c) = app.cfg.write() {
                *c = cfg.clone();
            }
            clear_cache(app);
            sink.send_json(200, &json!({"status": "updated", "config": legacy_config(cfg)}));
        }
        "/api/integrations/opencode-go/key" => {
            let admin = users::administrator_email();
            if session_user(app, req).as_deref() != Some(admin.as_str()) || !ready_account(&admin) {
                sink.error(403, "Administrator required");
                return Ok(true);
            }
            let remove = body["remove"] == true;
            let usage_only = if remove { true } else {
                body["usage_only"].as_bool().ok_or_else(|| Failure::value("Choose a Go key usage mode"))?
            };
            let expected = body["key_revision"].as_str();
            if expected != Some(go::key_snapshot().1.as_str()) {
                sink.error(409, "Go key changed. Reload before editing.");
                return Ok(true);
            }
            let replacement = if !remove && body.get("api_key").is_some() {
                let key = body["api_key"].as_str().unwrap_or("").trim();
                if !(8..=4096).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
                    sink.error(400, "Invalid Go API key format");
                    return Ok(true);
                }
                go::verify_key(key)?;
                Some(key.to_owned())
            } else { None };
            let _guard = app.lock.lock().map_err(|_| Failure::runtime("Settings unavailable"))?;
            // Verification runs outside the lock; compare again against the key we will use.
            let (current, revision) = go::key_snapshot();
            if expected != Some(revision.as_str()) {
                sink.error(409, "Go key changed. Reload before editing.");
                return Ok(true);
            }
            let key = if remove { None } else {
                Some(replacement.or_else(|| current.map(|(k, _)| k))
                    .ok_or_else(|| Failure::value("Enter a Go API key"))?)
            };
            go::store_key(key.as_deref(), usage_only).map_err(io_failure)?;
            clear_cache(app);
            sink.send_json(200, &json!({"status": if key.is_some() { "saved" } else { "removed" }}));
        }
        "/api/custom-providers" => custom_providers_post(app, body, sink)?,
        "/api/integrations/openrouter" | "/api/integrations/openai-api" | "/api/integrations/anthropic-api"
        | "/api/integrations/openrouter/verify" | "/api/integrations/openai-api/verify"
        | "/api/integrations/anthropic-api/verify" => {
            let api = key_api(path.trim_end_matches("/verify"))
                .ok_or_else(|| Failure::value("unknown provider"))?;
            let state = credentials::snapshot(api);
            if body.get("key_revision").is_some_and(|v| v.as_str() != Some(&state.revision)) {
                sink.error(409, "Key changed. Reload before editing.");
                return Ok(true);
            }
            let verify = path.ends_with("/verify");
            let remove = !verify && body["remove"] == true;
            let usage_only = !remove && match body.get("usage_only") {
                Some(v) if !verify => v.as_bool().ok_or_else(|| Failure::value("usage_only must be boolean"))?,
                _ => state.usage_only,
            };
            let key = if remove {
                ""
            } else if verify || (body.get("api_key").is_none() && body.get("usage_only").is_some()) {
                if state.key.is_empty() { return Err(Failure::value("No key configured")); }
                &state.key
            } else {
                util::get_str(body, "api_key").map(str::trim).filter(|k| api.format_ok(k))
                    .ok_or_else(|| Failure::value(format!("invalid {} key format", api.label())))?
            };
            let mut result = json!({"verified": !remove, "usage_only": usage_only});
            if !remove {
                if api == Api::OpenRouter {
                    verify_key(app, key)?;
                } else if usage_only {
                    result["usage_summary"] = json!(apikey::usage_summary(api, key)?);
                } else {
                    apikey::verify(api, key)?;
                }
            }
            if !verify {
                let _guard = app.lock.lock().map_err(|_| Failure::runtime("Settings unavailable"))?;
                if credentials::snapshot(api).revision != state.revision {
                    sink.error(409, "Key changed. Reload before editing.");
                    return Ok(true);
                }
                credentials::save(api, key, usage_only).map_err(io_failure)?;
                clear_cache(app);
                result["status"] = json!(if remove { "removed" } else { "saved" });
            }
            sink.send_json(200, &result);
        }

        "/api/integrations/openai-codex/connect"
        | "/api/integrations/claude-subscription/connect" => {
            let args: Vec<&str> = if path.contains("openai-codex") {
                vec!["codex", "login"]
            } else {
                vec!["claude", "auth", "login"]
            };
            let Some(exe) = util::which(args[0]) else {
                return Err(Failure::value("Required native CLI is not installed"));
            };
            if args[0] == "claude" && !providers::claude_has_auth_command() {
                return Err(Failure::value("Native Claude CLI is incompatible or too old for auth login; update Claude Code first"));
            }
            // The Python service opened Terminal.app through osascript (macOS only).
            let command = std::iter::once(exe.as_str())
                .chain(args[1..].iter().copied())
                .map(shell_quote)
                .collect::<Vec<_>>()
                .join(" ");
            let script = format!(
                "tell application \"Terminal\" to do script {}",
                util::py_dumps(&json!(command), true, false)
            );
            let ok = util::which("osascript")
                .and_then(|o| proc::quick(&o, &["-e", &script], 10.0))
                .map(|o| o.success())
                .unwrap_or(false);
            if !ok {
                return Err(Failure::runtime("could not open a login terminal"));
            }
            sink.send_json(200, &json!({"status": "login_terminal_opened", "note": "Complete native login, then refresh status."}));
        }
        p => match device_provider(p) {
            Some(provider) => {
                let result = if util::get(body, "cancel") == &Value::Bool(true) {
                    device_login::cancel(provider)
                } else {
                    device_login::start(provider).map_err(Failure::value)?
                };
                sink.send_json(200, &result);
            }
            None => return Ok(false),
        },
    }
    Ok(true)
}

/// Upstream/transport failures of a custom endpoint carry no secrets; show them as 400s.
fn visible(f: Failure) -> Failure {
    if f.is_value() {
        f
    } else {
        Failure::value(f.message)
    }
}

/// Only the model fields the configuration accepts (the dashboard may send extras).
fn clean_models(input: &Value) -> Vec<Value> {
    util::get(input, "models")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = util::get_str(m, "id")?.trim();
            if id.is_empty() {
                return None;
            }
            let mut out = Map::new();
            out.insert("id".into(), json!(id));
            let slugs: Vec<Value> = util::get(m, "benchmark_slugs")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| json!(s)))
                .collect();
            if !slugs.is_empty() {
                out.insert("benchmark_slugs".into(), Value::Array(slugs));
            }
            for field in ["input_usd_per_m", "output_usd_per_m"] {
                if let Some(v) = m.get(field).filter(|v| v.is_number()) {
                    out.insert(field.into(), v.clone());
                }
            }
            Some(Value::Object(out))
        })
        .collect()
}

fn write_config(app: &App, cfg: &Value) -> Result<(), Failure> {
    validate::validate(cfg).map_err(Failure::value)?;
    util::atomic_json(&app.config_path, cfg).map_err(io_failure)?;
    if let Ok(mut c) = app.cfg.write() {
        *c = cfg.clone();
    }
    clear_cache(app);
    Ok(())
}

/// `POST /api/custom-providers`: `discover` (list an endpoint's models), `save`, `delete`.
/// Saving or deleting rebuilds the capability matrix in the background.
fn custom_providers_post(app: &App, body: &Value, sink: &Sink) -> Result<(), Failure> {
    let typed_key = || {
        util::get_str(body, "api_key")
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
    };
    match util::get_str(body, "action") {
        Some("discover") => {
            let key = match (typed_key(), util::get_str(body, "id")) {
                (Some(k), _) => k,
                (None, Some(id)) if custom::is_custom_id(id) => credentials::custom_key(id),
                _ => String::new(),
            };
            let models = custom::list_models(util::str_or(body, "base_url", ""), &key).map_err(visible)?;
            let openrouter_ids: Vec<String> = catalog::cached("https://openrouter.ai/api/v1/models", &app.key())
                .map(|p| {
                    util::get(&p, "data")
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|m| util::get_str(m, "id").map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let rows: Vec<Value> = models
                .iter()
                .map(|m| json!({"id": m, "suggested_slugs": custom::suggest_slugs(m, &openrouter_ids)}))
                .collect();
            sink.send_json(200, &json!({"models": rows, "benchmarks_available": !openrouter_ids.is_empty()}));
        }
        Some("save") => {
            let input = util::get(body, "provider");
            if !input.is_object() {
                return Err(Failure::value("provider must be an object"));
            }
            let label = util::str_or(input, "label", "").trim().to_string();
            let cfg = app.cfg();
            let id = match util::get_str(input, "id").filter(|s| !s.is_empty()) {
                Some(id) if custom::known(&cfg, id) => id.to_string(),
                Some(_) => return Err(Failure::value("unknown custom provider")),
                None => {
                    let id = custom::slugify(&label)
                        .ok_or_else(|| Failure::value("Name needs at least one letter or digit"))?;
                    if custom::find(&cfg, &id).is_some() {
                        return Err(Failure::value(format!("{} already exists; pick another name", id)));
                    }
                    if custom::entries(&cfg).len() >= custom::MAX_PROVIDERS {
                        return Err(Failure::value(format!("At most {} custom APIs", custom::MAX_PROVIDERS)));
                    }
                    id
                }
            };
            let base_url = custom::clean_base_url(util::str_or(input, "base_url", "")).ok_or_else(|| {
                Failure::value("Base URL must be an http(s) URL such as https://api.example.com/v1")
            })?;
            let enabled = input.get("enabled").map(util::truthy).unwrap_or(true);
            let billing = match util::get_str(input, "billing") {
                Some("subscription") => "subscription",
                _ => "per_token",
            };
            // api_key: absent keeps the stored key, "" forgets it, a value replaces it.
            let key_change: Option<Option<String>> = match body.get("api_key") {
                None | Some(Value::Null) => None,
                Some(Value::String(_)) => Some(typed_key()),
                Some(_) => return Err(Failure::value("api_key must be a string")),
            };
            let share = match body.get("target_share") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_f64()
                        .filter(|s| (0.0..=0.9).contains(s))
                        .ok_or_else(|| Failure::value("Pool share must be between 0% and 90%"))?,
                ),
            };
            let entry = json!({"id": id, "label": label, "base_url": base_url, "billing": billing,
                               "enabled": enabled, "models": clean_models(input)});
            custom::validate(&json!([entry])).map_err(Failure::value)?;
            // Prove the URL, the key and one model before anything is stored (outside the
            // config lock): the model list may be public, a completion is not.
            if enabled {
                let key = match &key_change {
                    Some(k) => k.clone().unwrap_or_default(),
                    None => credentials::custom_key(&id),
                };
                custom::list_models(&base_url, &key).map_err(visible)?;
                let first = util::get(&entry, "models")
                    .get(0)
                    .and_then(|m| util::get_str(m, "id"))
                    .unwrap_or("")
                    .to_string();
                custom::probe(&base_url, &key, &first).map_err(visible)?;
            }
            let next = {
                let _g = app.lock.lock();
                let next = custom::upsert(&app.cfg(), entry, share);
                write_config(app, &next)?;
                if let Some(k) = &key_change {
                    credentials::save_custom(&id, k.as_deref()).map_err(io_failure)?;
                }
                next
            };
            let started = matrix::force_refresh(&app.key());
            sink.send_json(
                200,
                &json!({"status": "saved", "id": id, "providers": custom::public_view(&next),
                        "matrix_refresh_started": started}),
            );
        }
        Some("delete") => {
            let id = util::str_or(body, "id", "").to_string();
            let next = {
                let _g = app.lock.lock();
                let cfg = app.cfg();
                if !custom::known(&cfg, &id) {
                    return Err(Failure::value("unknown custom provider"));
                }
                let next = custom::remove(&cfg, &id).map_err(Failure::value)?;
                write_config(app, &next)?;
                credentials::save_custom(&id, None).map_err(io_failure)?;
                next
            };
            let started = matrix::force_refresh(&app.key());
            sink.send_json(
                200,
                &json!({"status": "deleted", "id": id, "providers": custom::public_view(&next),
                        "matrix_refresh_started": started}),
            );
        }
        _ => return Err(Failure::value("action must be discover, save or delete")),
    }
    Ok(())
}

fn key_api(path: &str) -> Option<Api> {
    Api::from_provider(path.strip_prefix("/api/integrations/")?)
}

fn io_failure(e: std::io::Error) -> Failure {
    Failure::new("OSError", crate::upstream::http::Kind::Other, e.to_string())
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

pub fn clear_cache(app: &App) {
    if let Ok(mut s) = app.states.lock() {
        s.clear();
    }
    catalog::clear_cache();
}

pub fn verify_key(app: &App, key: &str) -> Result<(), Failure> {
    if key.is_empty() {
        return Err(Failure::value("No OpenRouter key configured"));
    }
    let url = format!("{}/key", credentials::base_url(Api::OpenRouter));
    let payload = Request::new(&url, 10.0)
        .bearer(key)
        .no_redirects()
        .get_json().map_err(|_| Failure::value("OpenRouter key verification failed"))?;
    if !util::get(&payload, "data").is_object() {
        return Err(Failure::value("Invalid provider verification response"));
    }
    if let Ok(mut v) = app.verified_keys.lock() {
        v.insert(util::sha256_hex(key.as_bytes()), util::now());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parsing() {
        assert_eq!(
            split_host("127.0.0.1:8766"),
            Ok((Some("127.0.0.1".into()), Some(8766)))
        );
        assert_eq!(
            split_host("[::1]:8766"),
            Ok((Some("::1".into()), Some(8766)))
        );
        assert_eq!(
            split_host("Agent.ts.net"),
            Ok((Some("agent.ts.net".into()), None))
        );
        assert!(split_host("localhost:abc").is_err());
    }
}

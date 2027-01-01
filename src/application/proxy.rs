//! Loopback-only OpenAI Chat Completions provider for any OpenAI-compatible client
//! (Hermes, OpenCode, curl, SDKs).
//!
//! Jev selects an upstream for `auto`; explicit catalog IDs take a separate path.

use crate::application::evolution::live;
use crate::upstream::http::{Failure, Kind, Request};
use crate::api::server::{App, Req, Sink};
use crate::{
    access::{auth_health, credentials},
    routing::{catalog, matrix, pool, router, vision},
    upstream::{claude_usage, claude_worker, codex, custom, go, providers},
    api::{clients, management},
    application::{compaction, handoff},
    {info, util, warn},
    persistence::{ledger, live_events, paths},
};
use axum::http::HeaderMap;
use regex::Regex;
use serde_json::{json, Map, Value};
use crate::upstream::inference as upstream;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

#[cfg(test)]
mod progress_tests;
mod admission;
mod orchestration_catalog;
pub(crate) mod orchestration_direct;

#[cfg(test)]
#[path = "../../tests/rust/sse_backpressure_capture.rs"]
mod sse_backpressure_capture;

const LOG: &str = "routewise.proxy";
/// Statuses that mean "this credential is exhausted/broken right now".
const QUOTA_STATUS_CODES: [u16; 4] = [401, 402, 403, 429];
pub const CLAUDE_POOL_PROVIDER: &str = "anthropic";
const HEARTBEAT_SECONDS: u64 = 15;
const LIVE_POLL_MS: u64 = 400;
const POOL_INSTRUCTIONS: &str = "Choose one model from this pre-ranked shortlist for this exact task. Balance (1) solving it reliably and (2) preserving flat-rate subscription quota: when quality is comparable prefer the cheaper model and the subscription with the lower recent share. The first option is the router's recommendation; choose another only for a clear task-specific reason. Do not invent benchmarks.";

/// Per-request context (the Python handler's sid / turn id / client / eval ctx).
pub struct Turn {
    pub flow: crate::persistence::flow::Flow,
    pub sid: String,
    pub turn_id: String,
    pub client: Value,
    pub eval_ctx: Option<live::Ctx>,
}

// ------------------------------------------------------------------ errors and telemetry

const WORKER_UNKNOWN: &str = "worker_outcome_unknown";
const WORKER_WARNING: &str = "The worker may have already performed the action. Its outcome is unknown. Check the affected resource before retrying.";

/// Coarse reliability bucket for a failed upstream call (never message text).
pub fn error_class(f: &Failure) -> &'static str {
    if matches!(f.safe, Some(("timeout", _))) { return "timeout"; }
    if f.kind == Kind::WorkerOutcomeUnknown {
        return WORKER_UNKNOWN;
    }
    let name = f.type_name.to_lowercase();
    let code = f.status;
    if matches!(code, Some(402) | Some(429)) || name.contains("ratelimit") || name.contains("quota")
    {
        return "quota";
    }
    if matches!(code, Some(401) | Some(403)) || name.contains("auth") || name.contains("permission")
    {
        return "auth";
    }
    if f.kind == Kind::Timeout || name.contains("timeout") {
        return "timeout";
    }
    if let Some(c) = code {
        return if c >= 500 {
            "upstream_5xx"
        } else {
            "upstream_http"
        };
    }
    if f.kind == Kind::Connection || name.contains("connection") {
        return "connection";
    }
    "internal"
}

fn secret_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(sk-[A-Za-z0-9_-]{8,}|Bearer\s+\S+|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9._-]+|[A-Za-z0-9_\-]{40,})")
            .expect("regex")
    })
}

/// One-line, secret-scrubbed, bounded text for the local ledger/dashboard.
pub fn scrub(text: &str, limit: usize) -> String {
    util::take_chars(
        &secret_re().replace_all(&util::squash_ws(text), "[redacted]"),
        limit,
    )
}

/// Human-readable failure detail for the Activity view (never prompt text).
pub fn error_detail(f: &Failure, failover_to: Option<&str>) -> String {
    if let Some(("timeout", detail)) = &f.safe { return detail.clone(); }
    if f.kind == Kind::WorkerOutcomeUnknown {
        let status = f.status.map(|s| format!(" (status {s})")).unwrap_or_default();
        return format!("Worker interrupted{status}; automatic failover blocked. {WORKER_WARNING}");
    }
    if let Some((_, detail)) = &f.safe { return detail.clone(); }
    let mut text = f.type_name.clone();
    if let Some(c) = f.status {
        text += &format!(" (HTTP {})", c);
    }
    let mut message = f
        .detail
        .clone()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| f.message.clone());
    if let Some(up) = &f.upstream_message {
        message = format!("{}; upstream: {}", message, up);
    }
    if !message.is_empty() && message != "None" {
        text += &format!(": {}", message);
    }
    if let Some(t) = failover_to {
        text += &format!(" -> failed over to {}", t);
    }
    scrub(&text, 1000)
}

/// Failure messages are operator diagnostics, shown to signed-in users only.
fn redact_details(app: &App, req: &Req, mut data: Value, key: &str) -> Value {
    let visible = management::session_user(app, req).is_some_and(|u| management::ready_account(&u));
    if let Some(o) = data.as_object_mut() {
        o.insert("details_visible".into(), json!(visible));
        if !visible {
            // Keep public overview aggregates, never the underlying event log.
            o.insert(key.into(), json!([]));
        }
    }
    data
}

fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_millis() as i64
}

fn live_observe(sid: &str, messages: &[Value], cfg: &Value) -> Option<live::Ctx> {
    if !live::enabled(cfg) {
        return None;
    }
    let last_user = messages
        .iter()
        .rev()
        .find(|m| util::get_str(m, "role") == Some("user"))
        .map(user_text)
        .unwrap_or_default();
    let last_is_user = messages
        .last()
        .map(|m| util::get_str(m, "role") == Some("user"))
        .unwrap_or(false);
    let signal = last_is_user && !last_user.trim().is_empty() && is_failure_signal(&last_user);
    match live::observe_request(sid, messages, signal) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            warn!(LOG, "live evaluation unavailable: {}", e);
            None
        }
    }
}

fn live_delivered(turn: &Turn, provider: &str, model: &str, workload: &str, latency: i64) {
    if let Some(ctx) = &turn.eval_ctx {
        if let Err(e) =
            live::turn_delivered(&turn.sid, ctx, provider, model, workload, Some(latency))
        {
            warn!(LOG, "live evaluation unavailable: {}", e);
        }
    }
}

fn cost_basis(usage: Option<&Value>) -> &'static str {
    match usage {
        Some(u) if u.is_object() && !util::get(u, "cost").is_null() => "reported",
        _ => "unreported",
    }
}

/// Telemetry must never prevent a model reply.
fn record(ev: ledger::Event<'_>) {
    if let Err(e) = ledger::record(&ev) {
        warn!(LOG, "usage ledger unavailable: {}", e);
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    util::str_or(v, key, "")
}

fn workload(decision: &Value) -> &str {
    util::str_or(decision, "workload", "general")
}

/// Record one inference event for `decision`.
#[allow(clippy::too_many_arguments)]
fn record_inference(
    scope: Option<&crate::application::orchestration_runtime::Scope>,
    turn: &Turn,
    decision: &Value,
    provider: &str,
    model: &str,
    status: &str,
    usage: Option<&Value>,
    basis: &str,
    error: Option<(&str, String)>,
    latency: i64,
) -> Option<i64> {
    let (class, detail) = error.unwrap_or(("", String::new()));
    let basis = if matches!(provider, "openai-api" | "anthropic-api") { "api" } else { basis };
    ledger::record_linked(&ledger::Event {
        session: &turn.sid,
        kind: "inference",
        provider,
        model,
        workload: workload(decision),
        status,
        reason: s(decision, "reason"),
        model_reason: s(decision, "model_reason"),
        route: s(decision, "route"),
        usage,
        cost_basis: basis,
        turn_id: &turn.turn_id,
        client: Some(&turn.client),
        error_class: class,
        latency_ms: Some(latency),
        error_detail: &detail,
    },scope).map_err(|_|warn!(LOG,"Inference ledger unavailable")).ok()
}

// ------------------------------------------------------------------ request helpers

pub fn user_text(message: &Value) -> String {
    match util::get(message, "content") {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Messages where the user reports that the current model/answer failed.
pub const FAILURE_SIGNALS: &[&str] = &[
    "yapamıyorsun",
    "yapamadın",
    "yapamıyor",
    "olmadı",
    "olmuyor",
    "çalışmadı",
    "çalışmıyor",
    "işlemedi",
    "işlemiyor",
    "hata verdi",
    "hata veriyor",
    "bozuk",
    "bozuldu",
    "yapılmadı",
    "hatalı",
    "you can't",
    "you cannot",
    "cant",
    "cannot",
    "didn't work",
    "didnt work",
    "doesn't work",
    "doesnt work",
    "not working",
    "stopped working",
    "no longer working",
    "still not working",
    "this doesn't work",
    "it doesn't work",
    "it didn't work",
    "does not work",
    "failed",
    "failure",
    "broken",
    "broke",
    "not functioning",
    "doesn't function",
    "does not function",
    "it's broken",
    "its broken",
];

pub fn is_failure_signal(text: &str) -> bool {
    let lowered = text.to_lowercase();
    FAILURE_SIGNALS.iter().any(|s| lowered.contains(s))
}

pub fn session_key(body: &Value, headers: &HeaderMap) -> String {
    let explicit = match clients::hget(headers, "X-Routewise-Session") {
        "" => clients::hget(headers, "X-Jev-Session"),
        v => v,
    };
    if !explicit.is_empty() {
        return util::take_chars(explicit, 200);
    }
    let first = messages(body)
        .iter()
        .find(|m| util::get_str(m, "role") == Some("user"))
        .map(user_text)
        .unwrap_or_default();
    util::sha256_hex(first.as_bytes())
}

fn messages(body: &Value) -> &[Value] {
    util::get(body, "messages")
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Whether the request carries a per-request fast/priority speed selector: OpenAI/Codex/Hermes
/// `service_tier: "priority" | "fast"` or Anthropic `speed: "fast"`. Routewise expresses fast as
/// the `auto-fast` model id, so these selectors are consumed at routing time and never forwarded.
fn fast_speed_requested(body: &Value) -> bool {
    let word = |key: &str| s(body, key).trim().to_ascii_lowercase();
    matches!(word("service_tier").as_str(), "priority" | "fast") || word("speed") == "fast"
}

// Requirements come from all normalized messages, never from caller routing flags.
struct Images {
    count: usize,
    inline: bool,
}

impl Images {
    fn new(body: &Value) -> Self {
        let count = vision::count(body);
        let inline = messages(body).iter()
            .filter_map(|m| m["content"].as_array()).flatten()
            .filter(|p| s(p, "type") == "image_url")
            .filter(|p| s(&p["image_url"], "url").starts_with("data:image/"))
            .count() == count;
        Self { count, inline }
    }

    fn required(&self) -> bool { self.count > 0 }

    fn prompt(&self, text: String) -> String {
        if self.required() { format!("[vision images={}]", self.count) } else { text }
    }

    fn transport_ok(&self, provider: &str, cfg: &Value) -> bool {
        self.inline || !uses_worker(provider, cfg)
    }

    fn allows(&self, entry: &Value, rows: &[Value], cfg: &Value) -> bool {
        if !self.required() { return true; }
        let provider = s(entry, "provider");
        let model = s(entry, "model");
        self.transport_ok(provider, cfg) && !model.is_empty() && rows.iter().any(|row| {
            s(row, "provider") == pool_provider(provider) && s(row, "model") == model
                && row["available"] != false && pool::supports_vision(row)
        })
    }

    fn mark(&self, decision: &mut Value) {
        if self.required() {
            let reason = format!("{}; vision images={}", s(decision, "model_reason"), self.count);
            decision["model_reason"] = json!(reason);
        }
    }

    fn detail(&self, failure: &Failure, target: Option<&str>) -> String {
        if self.required() { error_class(failure).to_string() } else { error_detail(failure, target) }
    }
}

fn no_vision() -> Failure {
    Failure::runtime("No eligible vision model for this request")
}

fn tools_required(body: &Value) -> bool {
    util::truthy(util::get(body, "tools"))
}

fn uses_worker(provider: &str, cfg: &Value) -> bool {
    provider == claude_worker::PROVIDER
        || (provider == CLAUDE_POOL_PROVIDER && !anthropic_direct(cfg) && claude_worker_ready(cfg))
}

// Filter only this request's snapshot. Disabling the worker in config instead
// could turn the same Claude seat into a metered API-key fallback.
fn client_routes(cfg: &mut Value) -> bool {
    let subs = &cfg["routes"]["subscription"];
    let mut seats = subs.as_array().cloned().unwrap_or_else(|| vec![subs.clone()]);
    seats.retain(|seat| !uses_worker(s(seat, "provider"), cfg));
    if seats.is_empty() {
        // The pool can have seats independent of the legacy list. The initial
        // classification still needs a nonempty list; never execute that seed.
        return pool_mode(cfg) && pool::settings(cfg).providers().iter().any(|p| !uses_worker(p, cfg));
    }
    cfg["routes"]["subscription"] = Value::Array(seats);
    true
}

fn key_error(name: &str) -> Failure {
    Failure::new("KeyError", Kind::Other, format!("'{}'", name))
}

fn req_str<'a>(v: &'a Value, key: &str) -> Result<&'a str, Failure> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| key_error(key))
}

/// Discover eligible models, then ask Jev to choose a validated ID.
fn select_upstream(
    prompt: &str,
    decision: &Value,
    cfg: &Value,
    key: &str,
    tools: bool,
    images: &Images,
    sink: router::UsageSink<'_>,
    flow: Option<&crate::persistence::flow::Flow>,
) -> Result<(String, String), Failure> {
    let route_name = req_str(decision, "route")?;
    let provider = req_str(decision, "provider")?;
    let route: Value = if route_name == "subscription" {
        let configured = cfg
            .get("routes")
            .and_then(|r| r.get(route_name))
            .ok_or_else(|| key_error(route_name))?;
        let candidate = match configured.as_array() {
            Some(list) => list
                .iter()
                .find(|c| util::get_str(c, "provider") == Some(provider))
                .or_else(|| list.first())
                .ok_or_else(|| {
                    Failure::new("IndexError", Kind::Other, "list index out of range")
                })?,
            None => configured,
        };
        candidate.clone()
    } else {
        // No configured budget route: the OpenRouter catalog selects the model.
        router::fallback_route(cfg, route_name)
    };
    let fallback = req_str(&route, "model")?;
    let wl = workload(decision);
    let mut choices: router::Choices = Vec::new();
    match provider {
        "openai-codex" => {
            let models = catalog::codex_models(fallback);
            let (scores, metric) = if key.is_empty() {
                Default::default()
            } else {
                catalog::benchmark_scores(key, wl)
            };
            let by_key = catalog::index_scores_by_key(&scores);
            let rows = if images.required() { matrix_rows(cfg)? } else { Vec::new() };
            for (name, info) in models {
                if !images.allows(&json!({"provider":provider, "model":name}), &rows, cfg) {
                    continue;
                }
                let desc = match util::get(&info, "description") {
                    v if util::truthy(v) => v
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                    _ => "OAuth model".into(),
                };
                let score = match catalog::score_for_model(&by_key, &format!("openai/{}", name)) {
                    Some(v) => format!("{}={}", metric, util::fmt_g(v)),
                    None => "no comparable published score".into(),
                };
                choices.push((name, format!("{}; {}", util::take_chars(&desc, 140), score)));
            }
        }
        "openrouter" => {
            let configured = util::get(util::get(cfg, "model_selection"), route_name);
            let mut policy = if configured.is_object() {
                configured.clone()
            } else {
                json!({})
            };
            // Premium spending lifts the price caps so quality decides; the
            // Budget route toggle makes the shortlist cheapest-first above the floor.
            if util::truthy(util::get(cfg, "premium_enabled")) {
                if let Some(p) = policy.as_object_mut() {
                    p.insert("max_input_usd_per_million".into(), json!(1000.0));
                    p.insert("max_output_usd_per_million".into(), json!(1000.0));
                }
            }
            let prefer_cheap = util::truthy(util::get(cfg, "budget_enabled"));
            let (models, scores) =
                catalog::openrouter_models(key, wl, &policy, fallback, tools, prefer_cheap)?;
            if models.is_empty() {
                return Err(Failure::runtime(
                    "No eligible OpenRouter models under cost/context/tool limits",
                ));
            }
            let metric = catalog::benchmark(wl).1;
            let by_key = catalog::index_scores_by_key(&scores);
            for model in &models {
                if images.required() && !pool::supports_vision(model) { continue; }
                let (input, output) = catalog::price(model);
                let score = match catalog::catalog_score(&by_key, model) {
                    Some(v) => format!("{}={}", metric, util::fmt_g(v)),
                    None => "no comparable published score".into(),
                };
                let ctx = match util::get(model, "context_length") {
                    Value::Null => "None".to_string(),
                    v => v.to_string(),
                };
                choices.push((
                    s(model, "id").to_string(),
                    format!(
                        "{}; ${}/${} per million input/output tokens; context {} tokens",
                        score,
                        util::fmt_g(input),
                        util::fmt_g(output),
                        ctx
                    ),
                ));
            }
        }
        // Other subscription credentials expose exactly the one model their plan grants.
        _ => return Ok((fallback.to_string(), "fixed_subscription_model".into())),
    }
    if images.required() && choices.is_empty() { return Err(no_vision()); }
    Ok(router::select_candidate(
        prompt,
        &choices,
        cfg,
        key,
        fallback,
        sink,
        router::SELECT_INSTRUCTIONS,
        flow,
    ))
}

// ------------------------------------------------------------------ subscription pool

pub fn pool_mode(cfg: &Value) -> bool {
    util::get_str(cfg, "routing_mode") == Some("subscription_pool")
}

pub(crate) use orchestration_direct::fixed_subscription_candidates;

/// Name the credential as `hermes auth list` / auth_health know it.
pub fn pool_credential(cfg: &Value, provider: &str) -> String {
    let pool_subs = util::get(util::get(cfg, "pool"), "subscriptions");
    let route_subs = util::get(util::get(cfg, "routes"), "subscription");
    let route_list: Vec<&Value> = match route_subs.as_array() {
        Some(a) => a.iter().collect(),
        None => vec![route_subs],
    };
    pool_subs
        .as_array()
        .into_iter()
        .flatten()
        .chain(route_list)
        .find(|e| util::get_str(e, "provider") == Some(provider))
        .map(|e| {
            util::get_str(e, "credential")
                .unwrap_or(provider)
                .to_string()
        })
        .unwrap_or_else(|| provider.to_string())
}

pub fn claude_worker_ready(cfg: &Value) -> bool {
    let wcfg = claude_worker::config(cfg);
    util::truthy(util::get(&wcfg, "enabled")) && claude_worker::binary_path(&wcfg).is_some()
}

pub fn anthropic_direct(cfg: &Value) -> bool {
    util::get(cfg, "anthropic_direct") == &Value::Bool(true)
}

/// May an `anthropic` pool row be chosen for this prompt?
pub fn claude_pool_ok(cfg: &Value, decision: &Value, tools: bool) -> bool {
    if anthropic_direct(cfg) {
        return true;
    }
    if !claude_worker_ready(cfg) {
        // No Claude Code worker: the Anthropic API key can still serve the Claude seat.
        return credentials::has(credentials::Api::Anthropic);
    }
    if !tools || util::truthy(util::get(&claude_worker::config(cfg), "pool_with_tools")) {
        return true;
    }
    let probe = util::merged(
        decision,
        vec![
            ("route", json!("subscription")),
            ("provider", json!(CLAUDE_POOL_PROVIDER)),
        ],
    );
    claude_worker::wants(cfg, &probe)
}

/// Map an `anthropic` candidate onto the Claude Code worker transport.
pub fn via_worker(entry: Value, cfg: &Value) -> Value {
    if anthropic_direct(cfg) || !claude_worker_ready(cfg) {
        return entry;
    }
    if util::get_str(&entry, "provider") == Some(CLAUDE_POOL_PROVIDER) {
        return util::merged(&entry, vec![("provider", json!(claude_worker::PROVIDER))]);
    }
    entry
}

/// Ledger provider -> pool subscription it consumes.
pub fn pool_provider(provider: &str) -> &str {
    match provider {
        p if p == claude_worker::PROVIDER => CLAUDE_POOL_PROVIDER,
        // API keys stand in for a missing CLI: their usage counts toward the same seat.
        "anthropic-api" => CLAUDE_POOL_PROVIDER,
        "openai-api" => "openai-codex",
        other => other,
    }
}

pub fn matrix_path(cfg: &Value) -> PathBuf {
    match util::get_str(util::get(cfg, "pool"), "matrix") {
        Some(p) if !p.is_empty() && std::path::Path::new(p).is_absolute() => PathBuf::from(p),
        _ => paths::matrix_json(),
    }
}

type MatrixCache = Option<(PathBuf, SystemTime, Vec<Value>)>;

fn matrix_rows(cfg: &Value) -> Result<Vec<Value>, Failure> {
    static CACHE: Mutex<MatrixCache> = Mutex::new(None);
    let path = matrix_path(cfg);
    let mtime = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .map_err(|e| Failure::new("FileNotFoundError", Kind::Other, e.to_string()))?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, t, rows)) = cache.as_ref() {
        if *p == path && *t == mtime {
            return Ok(rows.clone());
        }
    }
    let rows = pool::load_matrix(&path)?;
    *cache = Some((path, mtime, rows.clone()));
    Ok(rows)
}

fn admission_row<'a>(rows: &'a [Value], provider: &str, model: &str) -> &'a Value {
    let mut matches = rows.iter().filter(|row| {
        row["provider"].as_str() == Some(provider) && row["model"].as_str() == Some(model)
    });
    // Do not borrow pricing from a seat alias, a sibling model or an ambiguous row.
    matches
        .next()
        .filter(|row| matches.next().is_none() && row.get("available").is_none_or(|v| v == true))
        .unwrap_or(&Value::Null)
}

fn windows_of(v: Option<Value>) -> Option<Value> {
    v.filter(util::truthy)
}

/// Real account limit windows for each pool subscription that can report them.
pub fn real_limits(ttl: f64, providers: &[String]) -> Map<String, Value> {
    static CACHE: Mutex<Option<(f64, Vec<String>, Map<String, Value>)>> = Mutex::new(None);
    let providers: Vec<String> = if providers.is_empty() {
        vec!["openai-codex".into()]
    } else {
        providers.to_vec()
    };
    let now = util::now();
    if let Some((ts, key, data)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *key == providers && now - ts < ttl {
            return data.clone();
        }
    }
    let mut data = Map::new();
    for provider in &providers {
        let wins = match provider.as_str() {
            "anthropic" => windows_of(claude_worker::last_limits()).or_else(|| {
                let usage = claude_usage::fetch_oauth_usage()?;
                let mut wins: Vec<Value> = util::get(&usage, "windows")
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|w| util::str_or(w, "scope", "account") == "account")
                    .cloned()
                    .collect();
                let extra = util::get(&usage, "extra_usage");
                if !util::get(extra, "used_percent").is_null() {
                    wins.push(json!({"label": "Extra usage", "used_percent": extra["used_percent"], "reset_at": null}));
                }
                (!wins.is_empty()).then(|| Value::Array(wins))
            }),
            "opencode-console" | "opencode-go" => {
                windows_of(go::fetch_usage_windows().map(|u| util::get(&u, "windows").clone()))
            }
            "claude-code" => windows_of(claude_worker::last_limits()),
            "openai-codex" => windows_of(codex::fetch_rate_limits()),
            // Hermes's in-process fetch_account_usage has no Rust counterpart.
            _ => None,
        };
        if let Some(w) = wins {
            data.insert(provider.clone(), w);
        }
    }
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((now, providers, data.clone()));
    data
}

fn pool_available(p: &str, cfg: &Value, health: &auth_health::Health, claude_ok: bool, api_fallback: Option<&str>) -> bool {
    let uses_worker = p == CLAUDE_POOL_PROVIDER && !anthropic_direct(cfg) && claude_worker_ready(cfg);
    if !uses_worker {
        if let Some(api) = api_fallback {
            return auth_health::is_available(api, health);
        }
    }
    let own = auth_health::is_available(&pool_credential(cfg, p), health);
    if p == CLAUDE_POOL_PROVIDER && !anthropic_direct(cfg) {
        return claude_ok
            && auth_health::is_available(&pool_credential(cfg, claude_worker::PROVIDER), health)
            && own;
    }
    own
}

type PoolPick = (pool::Candidate, String, Vec<Value>, String);

/// Above this request size a model switch costs a full uncached re-read of
/// the conversation, so only a confident new task (or a failure) re-selects.
const STICKY_CONTEXT_TOKENS: f64 = 32_000.0;

/// What the previous pool pick means for this prompt.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Affinity {
    /// No usable prior pick: choose freely.
    None,
    /// Same task: keep the prior pick while it is still eligible.
    Keep,
    /// The user reported a failure: prefer a different model.
    Avoid,
}

/// Task-aware stickiness: model choice follows the task, not each message.
fn pool_affinity(reason: &str, failure_signal: bool, context: f64) -> Affinity {
    if failure_signal {
        return Affinity::Avoid;
    }
    let undecided = reason == "low_confidence"
        || reason == "no_model_decision"
        || reason == "missing_openrouter_key"
        || reason.starts_with("decision_error")
        || reason.starts_with("decision_backend_unavailable");
    if reason == "same_task" || (undecided && context >= STICKY_CONTEXT_TOKENS) {
        Affinity::Keep
    } else {
        Affinity::None
    }
}

/// The prior pick as `provider::model`, as stored by `pool_select`.
fn prior_pool_pick(prior: Option<&Value>) -> Option<String> {
    let pick = prior?.get("decision")?.get("pool_pick")?;
    Some(format!("{}::{}", pick.get("provider")?.as_str()?, pick.get("model")?.as_str()?))
}

/// `Ok(prior)` when the same task's pick is still eligible (it is in `ranked`,
/// which already applied tools, vision, context, limits and cooldowns): no
/// shortlist call, provider cache stays warm. Otherwise the candidates Jev may
/// choose from, without the previous model after a reported failure.
fn apply_affinity(
    ranked: &[pool::Candidate],
    (affinity, prior): (Affinity, Option<&str>),
) -> Result<pool::Candidate, Vec<pool::Candidate>> {
    let Some(prior) = prior else { return Err(ranked.to_vec()) };
    match affinity {
        Affinity::Keep => ranked.iter().find(|c| c.ident() == prior).cloned().ok_or_else(|| ranked.to_vec()),
        Affinity::Avoid if ranked.iter().any(|c| c.ident() != prior) => {
            Err(ranked.iter().filter(|c| c.ident() != prior).cloned().collect())
        }
        _ => Err(ranked.to_vec()),
    }
}

/// Profile the default quick-action policy uses when `quick_action.profile` is empty.
const QUICK_PROFILE: &str = "auto-quick";

/// Profile ID that serves quick actions: `quick_action.profile`, else `auto-quick`.
/// `quick_action.enabled: false` turns the shortcut off.
fn quick_profile(cfg: &Value) -> Option<&str> {
    let settings = util::get(cfg, "quick_action");
    if settings.get("enabled") == Some(&Value::Bool(false)) {
        return None;
    }
    Some(
        settings
            .get("profile")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .unwrap_or(QUICK_PROFILE),
    )
}

/// The quick-action pick for a classified quick request: the fastest eligible
/// member of the selected profile's active pool. Absent when the request is not
/// quick, quick actions are off, the profile is disabled or empty, the task
/// continues the previous pick, or nothing in the pool qualified (then ordinary
/// pool routing applies).
fn quick_choice(
    decision: &Value,
    cfg: &Value,
    ranked: &[pool::Candidate],
    rows: &[Value],
    affinity: (Affinity, Option<&str>),
) -> Option<pool::Candidate> {
    if affinity.0 == Affinity::Keep || util::str_or(decision, "task_kind", "standard") != "quick" {
        return None;
    }
    let profile = orchestration_catalog::enabled_profile(cfg, quick_profile(cfg)?)?;
    let pool_id = profile["active_pool"].as_str()?;
    let ids: Vec<String> = profile["pools"][pool_id]["models"]
        .as_array()?
        .iter()
        .filter_map(|m| m.as_str().map(str::to_string))
        .collect();
    // After a reported failure, move to another model instead of retrying it.
    let open: Vec<pool::Candidate> = match affinity {
        (Affinity::Avoid, Some(prior)) => ranked.iter().filter(|c| c.ident() != prior).cloned().collect(),
        _ => ranked.to_vec(),
    };
    pool::quick_pick(&open, rows, &pool::pool_members(&ids))
}

/// Rank the whole pool, let Jev choose from a diverse shortlist.
#[allow(clippy::too_many_arguments)]
fn pool_select(
    prompt: &str,
    decision: &Value,
    cfg: &Value,
    key: &str,
    sink: router::UsageSink<'_>,
    flow: Option<&crate::persistence::flow::Flow>,
    tools: bool,
    client_only: bool,
    images: &Images,
    affinity: (Affinity, Option<&str>),
) -> Result<Option<PoolPick>, Failure> {
    let rows = matrix_rows(cfg)?;
    let now = util::now();
    let st = pool::settings(cfg);
    let usage: Vec<(f64, String, String, f64, f64)> = ledger::usage_rows(now - 86400.0)
        .map(|rows| {
            rows.into_iter()
                .map(|(ts, p, m, i, o)| (ts, pool_provider(&p).to_string(), m, i, o))
                .collect()
        })
        .unwrap_or_default();
    let providers = st.providers();
    let shares = pool::usage_shares(&usage, &rows, now, st.n("share_prior_tokens"), &providers);
    let health = auth_health::load();
    let claude_ok = claude_pool_ok(cfg, decision, tools);
    let available = |p: &str| -> bool {
        (!client_only || !uses_worker(p, cfg)) && images.transport_ok(p, cfg)
            && pool_available(p, cfg, &health, claude_ok, providers::effective(p))
    };
    let wl = workload(decision);
    let limits = real_limits(120.0, &providers);
    let ranked = pool::rank(
        wl,
        util::str_or(decision, "difficulty", "moderate"),
        &rows,
        images.required(),
        cfg,
        &shares,
        &limits,
        &available,
        now,
    );
    if ranked.is_empty() {
        return Ok(None);
    }
    let routine = !images.required() && wl == "general" && decision["difficulty"] != "hard"
        && affinity.0 != Affinity::Avoid && routine_reply(prompt, cfg);
    let affinity = if affinity.0 == Affinity::Keep && cfg["simple_reset_affinity"] != false && routine {
        (Affinity::None, None)
    } else { affinity };
    let (chosen, reason) = if let Some(pick) = quick_choice(decision, cfg, &ranked, &rows, affinity) {
        // One deterministic pick, no second model-selection round trip: the whole
        // point of a quick action is finishing it fast.
        (pick, "quick_action".to_string())
    } else {
        match apply_affinity(&ranked, affinity) {
            Ok(kept) => (kept, "same_task_sticky".to_string()),
            Err(open) => {
                let selected = shortlist_pick(prompt, &open, cfg, key, sink, flow, wl, &shares, routine);
                if cfg["simple_economy"] != false && selected.1 == "model_low_confidence"
                    && decision["difficulty"] == "simple" && wl == "general" && !images.required()
                    && affinity.0 != Affinity::Avoid {
                    economical(&open, flow).map(|c| (c, "simple_low_confidence".into())).unwrap_or(selected)
                } else { selected }
            }
        }
    };
    pool::remember(&chosen.provider, &chosen.model);
    let chosen_id = chosen.ident();
    let mut failover = vec![via_worker(chosen.as_dict(), cfg)];
    failover.extend(
        ranked
            .iter()
            .filter(|c| c.ident() != chosen_id)
            .take(15)
            .map(|c| via_worker(c.as_dict(), cfg)),
    );
    let empty = Default::default();
    let day = pool::share_at(&shares, pool::DAY).unwrap_or(&empty);
    let summary = st
        .target_share
        .iter()
        .map(|(p, _)| {
            format!(
                "{}={}",
                p.split('-').next().unwrap_or(p),
                util::fmt_pct0(day.get(p).copied().unwrap_or(0.0))
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    Ok(Some((chosen, reason, failover, summary)))
}

// Match complete, standalone requests only. Short commands can still be hard.
fn routine_reply(prompt: &str, cfg: &Value) -> bool {
    if cfg["simple_economy"] == false || prompt.len() > 160 { return false; }
    let text = prompt.trim().trim_end_matches(['.', '!', '?']).replace('İ', "i").to_lowercase();
    matches!(text.as_str(), "hi" | "hello" | "selam" | "merhaba" | "ping" | "test"
        | "test yaz" | "sadece test yaz" | "bana test yaz" | "sadece bana test yaz"
        | "test mesajı yaz" | "test mesajını yaz" | "bana test mesajı yaz"
        | "sadece test mesajını yaz" | "sadece bana test mesajı yaz"
        | "bana test mesajını yaz" | "sadece bana test mesajını yaz"
        | "reply only test" | "just say test" | "reply with test")
}

fn economical(ranked: &[pool::Candidate], flow: Option<&crate::persistence::flow::Flow>) -> Option<pool::Candidate> {
    // Keep the pool's ranking for equal costs and avoid large quality drops.
    let floor = ranked.first()?.quality - 0.2;
    let pick = ranked.iter().filter(|c| c.quality >= floor && c.quota_cost >= 0.0)
        .min_by(|a, b| a.quota_cost.total_cmp(&b.quota_cost))?;
    if let Some(flow) = flow { flow.economy(pick, floor, ranked.len()); }
    Some(pick.clone())
}

/// Let Jev pick from the diverse shortlist of `ranked` (non-empty).
fn shortlist_pick(
    prompt: &str,
    ranked: &[pool::Candidate],
    cfg: &Value,
    key: &str,
    sink: router::UsageSink<'_>,
    flow: Option<&crate::persistence::flow::Flow>,
    wl: &str,
    shares: &pool::Shares,
    routine: bool,
) -> (pool::Candidate, String) {
    if routine {
        if let Some(pick) = economical(ranked, flow) {
            return (pick, "simple_economy".into());
        }
    }
    let short = pool::shortlist(ranked, cfg);
    if let Some(flow) = flow { flow.ranking(&short); }
    let choices: router::Choices = short
        .iter()
        .map(|c| (c.ident(), pool::describe(c, wl, shares)))
        .collect();
    let first = short[0].ident();
    let (mut picked, mut reason) = router::select_candidate(
        prompt,
        &choices,
        cfg,
        key,
        &first,
        &mut *sink,
        POOL_INSTRUCTIONS,
        flow,
    );
    if reason.starts_with("model_decision_error") || reason == "no_model_decision" {
        // OpenRouter Jev unavailable: same choice via the chat backends.
        let chat: router::ChatFn<'_> = &decision_chat_fn;
        (picked, reason) = router::select_candidate_via_chat(
            prompt,
            &choices,
            cfg,
            Some(chat),
            &first,
            sink,
            POOL_INSTRUCTIONS,
        flow,
        );
    }
    let chosen = short
        .iter()
        .find(|c| c.ident() == picked)
        .unwrap_or(&short[0])
        .clone();
    (chosen, reason)
}

fn decision_chat_fn(
    provider: &str,
    model: &str,
    messages: Value,
) -> Result<(String, Value), Failure> {
    let provider = providers::effective(provider).unwrap_or(provider);
    let result = subscription_completion(provider, model, &json!({"messages": messages}), None)?;
    let content = result
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok((content, json!({"_routewise_provider": provider, "_routewise_model": model,
        "usage": util::get(&result, "usage")})))
}

// ------------------------------------------------------------------ route decision

/// Decide the upstream for this request; updates `states[sid]`.
#[allow(clippy::too_many_arguments)]
pub fn choose_route(
    body: &Value,
    client_only: bool,
    fixed: bool,
    states: &mut Map<String, Value>,
    cfg: &Value,
    key: &str,
    sid: &str,
    turn_id: &str,
    client: &Value,
    flow: &crate::persistence::flow::Flow,
) -> Result<Value, Failure> {
    let images = Images::new(body);
    let users: Vec<String> = messages(body)
        .iter()
        .filter(|m| util::get_str(m, "role") == Some("user"))
        .map(user_text)
        .collect();
    let latest = images.prompt(users.last().cloned().unwrap_or_default());
    // Never reuse text affinity for images, or a prior image decision for text.
    let prior = states.get(sid).filter(|p| {
        !images.required() && p["vision"] != true
            && (p["client_only"] == true) == client_only
            && !(client_only && uses_worker(s(&p["decision"], "provider"), cfg))
    }).cloned();
    let mut prior_failure_count = prior
        .as_ref()
        .and_then(|p| util::num(util::get(p, "failure_count")))
        .map(|n| n as i64)
        .unwrap_or(0);
    let failure_signal = !latest.trim().is_empty() && is_failure_signal(&latest);
    if let Some(p) = prior.as_ref().filter(|p| !fixed && p["decision"]["fixed_subscription"] != true) {
        if (users.is_empty() || Some(latest.as_str()) == util::get_str(p, "last_user"))
            && !failure_signal
        {
            return Ok(util::get(p, "decision").clone());
        }
    }
    // A tool-only continuation belongs to the last decision.
    if latest.trim().is_empty() {
        if fixed {
            return Ok(json!({"route":"subscription","reason":"no_text","fixed_subscription":true}));
        }
        let (route, _) = router::pick_subscription(cfg, None)?;
        let decision = json!({"route": "subscription", "provider": route["provider"], "model": route["model"],
                              "reason": "no_text", "failure_count": 0});
        states.insert(
            sid.into(),
            json!({"decision": decision, "last_user": latest, "client_only": client_only, "task": "", "failure_count": 0}),
        );
        return Ok(decision);
    }
    let mut state = Map::new();
    if let Some(p) = &prior {
        state.insert(
            sid.into(),
            json!({"route": p["decision"]["route"], "task": p["task"]}),
        );
    }
    let mut captured: Vec<Value> = Vec::new();
    let mut cap = |u: Value| {
        flow.decision(
            util::get_str(&u, "_routewise_provider").unwrap_or("openrouter"),
            util::get_str(&u, "_routewise_model").unwrap_or_else(|| s(cfg, "decision_model")),
        );
        captured.push(u);
    };
    let tools = tools_required(body);
    let credits: &dyn Fn(&str) -> Result<f64, Failure> = &router::openrouter_balance;
    let chat: router::ChatFn<'_> = &decision_chat_fn;
    let selection = if !fixed {
        router::SubscriptionSelection::Legacy
    } else if orchestration_direct::active_auto_pool(cfg) {
        router::SubscriptionSelection::FixedPool
    } else {
        router::SubscriptionSelection::Fixed
    };
    let mut decision = router::resolve(
        &latest,
        sid,
        cfg,
        &mut state,
        key,
        Some(credits),
        &mut cap,
        Some(chat),
        Some(flow),
        selection,
    )?;
    if failure_signal {
        prior_failure_count += 1;
        decision["reason"] = json!("failure_signal");
        decision["model_reason"] = json!("failure_redecision");
    }
    let prior_decision = prior
        .as_ref()
        .map(|p| p["decision"].clone())
        .unwrap_or(Value::Null);
    if pool_mode(cfg) {
        // New tasks are re-decided across the whole pool; the same task keeps
        // its model while it stays eligible.
        let prior_pick = prior_pool_pick(prior.as_ref());
        let affinity = pool_affinity(
            util::get_str(&decision, "reason").unwrap_or(""),
            failure_signal,
            request_context(body),
        );
        let selected = match pool_select(
            &latest,
            &decision,
            cfg,
            key,
            &mut cap,
            Some(flow),
            tools,
            client_only,
            &images,
            (affinity, prior_pick.as_deref()),
        ) {
            Ok(s) => s,
            Err(e) => {
                warn!(
                    LOG,
                    "pool selection failed ({}); using legacy routing", e.type_name
                );
                None
            }
        };
        if let Some((chosen, model_reason, failover, summary)) = selected {
            let provider =
                via_worker(json!({"provider": chosen.provider}), cfg)["provider"].clone();
            let o = decision
                .as_object_mut()
                .ok_or_else(|| Failure::runtime("invalid decision"))?;
            o.insert("route".into(), json!("subscription"));
            o.insert("provider".into(), provider);
            o.insert("model".into(), json!(chosen.model));
            o.insert(
                "pool_pick".into(),
                json!({"provider": chosen.provider, "model": chosen.model}),
            );
            o.insert("model_reason".into(), json!(model_reason));
            o.insert("alternatives".into(), Value::Array(failover));
            o.insert("pool_shares".into(), json!(summary));
            o.insert(
                "pool_score".into(),
                util::f64v(util::round_to(chosen.score, 3)),
            );
        } else {
            // Every subscription excluded: last resort is OpenRouter.
            let budget = router::fallback_route(cfg, "budget");
            decision["route"] = json!("budget");
            decision["provider"] = budget
                .get("provider")
                .cloned()
                .ok_or_else(|| key_error("provider"))?;
            decision["model"] = budget
                .get("model")
                .cloned()
                .ok_or_else(|| key_error("model"))?;
            decision["reason"] = json!("all_subscriptions_unavailable");
            if cfg["fallback_free_only"] != true {
                let (m, r) = select_upstream(&latest, &decision, cfg, key, tools, &images, &mut cap, Some(flow))?;
                decision["model"] = json!(m);
                decision["model_reason"] = json!(r);
            }
        }
    } else if fixed && (decision["route"] == "subscription"
        || (decision["route"] == "budget" && cfg["fallback_free_only"] == true)) {
        // Exact seats and verified-free models have their own selectors.
    } else if images.required() && !fixed {
        // Legacy: validate the selected catalog model or fixed seat, then try
        // compatible configured subscriptions before falling back to budget.
        let rows = matrix_rows(cfg).unwrap_or_default();
        let free_budget = cfg["fallback_free_only"] == true && decision["route"] == "budget";
        if !free_budget {
            let selected = select_upstream(&latest, &decision, cfg, key, tools, &images, &mut cap, Some(flow));
            if let Ok((model, reason)) = &selected {
                decision["model"] = json!(model);
                decision["model_reason"] = json!(reason);
            }
            if selected.is_err() || (decision["provider"] != "openrouter"
                && !images.allows(&decision, &rows, cfg)) {
                let subs = &cfg["routes"]["subscription"];
                let mut eligible = subs.as_array().cloned().unwrap_or_else(|| vec![subs.clone()]);
                eligible.retain(|c| images.allows(c, &rows, cfg));
                let filtered = json!({"routes":{"subscription":eligible}});
                if let Ok((seat, true)) = router::pick_subscription(&filtered, None) {
                    decision["route"] = json!("subscription");
                    decision["provider"] = seat["provider"].clone();
                    decision["model"] = seat["model"].clone();
                    decision["model_reason"] = json!("vision_subscription");
                } else if cfg["fallback_free_only"] == true {
                    decision["route"] = json!("budget");
                } else {
                    return Err(no_vision());
                }
            }
        }
    } else if prior.is_some()
        && util::get_str(&decision, "reason") == Some("same_task")
        && util::get(&decision, "provider") == util::get(&prior_decision, "provider")
    {
        if failure_signal {
            let (m, r) = select_upstream(&latest, &decision, cfg, key, tools, &images, &mut cap, Some(flow))?;
            decision["model"] = json!(m);
            decision["model_reason"] = json!(r);
        } else {
            decision["model"] = prior_decision["model"].clone();
            decision["model_reason"] = json!("same_task");
        }
    } else {
        match select_upstream(&latest, &decision, cfg, key, tools, &images, &mut cap, Some(flow)) {
            Ok((m, r)) => {
                decision["model"] = json!(m);
                decision["model_reason"] = json!(r);
            }
            Err(e) => {
                if util::get_str(&decision, "provider") != Some("openrouter") {
                    return Err(e);
                }
                warn!(
                    LOG,
                    "OpenRouter catalog unavailable ({}); using subscription", e.type_name
                );
                decision["route"] = json!("subscription");
                decision["model_reason"] = json!("catalog_unavailable");
                if !fixed {
                    let (route, _) = router::pick_subscription(cfg, None)?;
                    decision["provider"] = route["provider"].clone();
                    decision["model"] = route["model"].clone();
                    let (m, _) = select_upstream(&latest, &decision, cfg, key, tools, &images, &mut cap, Some(flow))?;
                    decision["model"] = json!(m);
                }
            }
        }
    }
    if util::get(cfg, "fallback_free_only") == &Value::Bool(true)
        && util::get_str(&decision, "route") == Some("budget")
    {
        decision = free_fallback(body, &decision, cfg, key, &mut cap, Some(flow))?;
    }
    decision["failure_count"] = json!(if failure_signal {
        prior_failure_count
    } else {
        0
    });
    if fixed && decision["route"] == "subscription" {
        decision["fixed_subscription"] = json!(true);
        decision["model_reason"] = json!("fixed_priority");
    } else if images.required() {
        let rows = matrix_rows(cfg).unwrap_or_default();
        if !client_only {
            let delegated = delegate_to_claude_worker(decision.clone(), cfg);
            if images.allows(&delegated, &rows, cfg) {
                decision = delegated;
            }
        }
        if let Some(chain) = decision["alternatives"].as_array_mut() {
            chain.retain(|c| images.allows(c, &rows, cfg));
        }
        images.mark(&mut decision);
    } else if !client_only {
        decision = delegate_to_claude_worker(decision, cfg);
    }
    // One ledger entry per real decision API response, including model selection.
    for captured in &captured {
        let provider = util::get_str(captured, "_routewise_provider").unwrap_or("openrouter");
        let model = util::get_str(captured, "_routewise_model").unwrap_or_else(|| s(cfg, "decision_model"));
        let usage = if captured.get("_routewise_provider").is_some() { util::get(captured, "usage") } else { captured };
        record(ledger::Event {
            session: sid,
            kind: "decision",
            provider,
            model,
            workload: "routing",
            status: "complete",
            reason: s(&decision, "reason"),
            model_reason: s(&decision, "model_reason"),
            route: s(&decision, "route"),
            usage: Some(usage),
            cost_basis: cost_basis(Some(usage)),
            turn_id,
            client: Some(client),
            ..Default::default()
        });
    }
    let task = state
        .get(sid)
        .map(|v| v["task"].clone())
        .unwrap_or(json!(""));
    states.insert(
        sid.into(),
        json!({"decision": decision, "last_user": latest, "vision": images.required(), "client_only": client_only, "task": task,
               "failure_count": decision.get("failure_count").cloned().unwrap_or(json!(0))}),
    );
    Ok(decision)
}

fn request_context(body: &Value) -> f64 {
    // Conservative bound, including tools and the requested output budget.
    let max_tokens = util::num(util::get(body, "max_tokens"))
        .filter(|n| *n != 0.0)
        .unwrap_or(4096.0);
    vision::context(body) + max_tokens.trunc()
}

/// Jev chooses only live, zero-priced candidates; no paid escape hatch.
pub fn free_fallback(
    body: &Value,
    decision: &Value,
    cfg: &Value,
    key: &str,
    sink: router::UsageSink<'_>,
    flow: Option<&crate::persistence::flow::Flow>,
) -> Result<Value, Failure> {
    let prompt = messages(body)
        .iter()
        .rev()
        .find(|m| util::get_str(m, "role") == Some("user"))
        .map(user_text)
        .unwrap_or_default();
    let images = Images::new(body);
    let prompt = images.prompt(prompt);
    let context = request_context(body);
    let mut candidates = catalog::free_models(key, tools_required(body), context)?;
    if images.required() { candidates.retain(pool::supports_vision); }
    if candidates.is_empty() {
        return Err(Failure::runtime(
            "No verified free model matches this request; paid fallback blocked",
        ));
    }
    let (scores, metric) = catalog::benchmark_scores(key, workload(decision));
    let by_key = catalog::index_scores_by_key(&scores);
    let sort_key = |m: &Value| {
        (
            catalog::catalog_score(&by_key, m).unwrap_or(-1.0),
            util::num(util::get(m, "created")).unwrap_or(0.0),
        )
    };
    candidates.sort_by(|a, b| {
        sort_key(b)
            .partial_cmp(&sort_key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let choices: router::Choices = candidates
        .iter()
        .map(|m| {
            let desc = json!({"name": m.get("name"), "context": m.get("context_length"), "benchmark": metric,
                              "score": catalog::catalog_score(&by_key, m),
                              "description": util::take_chars(s(m, "description"), 600), "price": "verified zero"});
            (s(m, "id").to_string(), util::py_dumps(&desc, true, false))
        })
        .collect();
    let first = s(&candidates[0], "id").to_string();
    let (mut picked, reason) = router::select_candidate(
        &prompt,
        &choices,
        cfg,
        key,
        &first,
        sink,
        router::SELECT_INSTRUCTIONS,
        flow,
    );
    if !choices.iter().any(|(id, _)| *id == picked) {
        picked = first;
    }
    let remaining: Vec<Value> = candidates
        .iter()
        .map(|m| s(m, "id"))
        .filter(|id| *id != picked)
        .map(|id| json!(id))
        .collect();
    Ok(util::merged(
        decision,
        vec![
            ("route", json!("budget")),
            ("provider", json!("openrouter")),
            ("model", json!(picked)),
            ("free_only", json!(true)),
            ("free_remaining", Value::Array(remaining)),
            ("reason", json!("free_fallback")),
            ("model_reason", json!(reason)),
        ],
    ))
}

/// Hand a prompt to the Claude Code worker when policy asks for it.
pub fn delegate_to_claude_worker(decision: Value, cfg: &Value) -> Value {
    delegate_with_health(decision, cfg, &auth_health::load())
}

/// Like [`delegate_to_claude_worker`], against a given credential health snapshot.
/// A worker that just hit its limit (429) stays benched until its reset: forcing
/// every turn back into it would fail again and pay a context handoff each time.
fn delegate_with_health(decision: Value, cfg: &Value, health: &auth_health::Health) -> Value {
    // A quick action is finished by one fast model: never hand it to the worker.
    if util::get_str(&decision, "task_kind") == Some("quick") {
        return decision;
    }
    if !claude_worker::wants(cfg, &decision) {
        return decision;
    }
    if !auth_health::is_available(&pool_credential(cfg, claude_worker::PROVIDER), health) {
        return decision;
    }
    let mut chain: Vec<Value> = util::get(&decision, "alternatives")
        .as_array()
        .cloned()
        .unwrap_or_default();
    if chain.is_empty() {
        let subs = util::get(util::get(cfg, "routes"), "subscription");
        chain = subs
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![subs.clone()]);
    }
    if util::get_str(&decision, "route") == Some("subscription")
        && !chain.iter().any(|c| {
            c.get("provider") == decision.get("provider") && c.get("model") == decision.get("model")
        })
    {
        chain.insert(
            0,
            json!({"provider": decision["provider"], "model": decision["model"]}),
        );
    }
    let wcfg = claude_worker::config(cfg);
    let model = match util::get(&wcfg, "model") {
        v if util::truthy(v) => v.clone(),
        _ if s(&decision, "provider") == CLAUDE_POOL_PROVIDER
            && s(&decision, "model").starts_with("claude-") => decision["model"].clone(),
        _ => json!("claude-code"),
    };
    util::merged(
        &decision,
        vec![
            ("route", json!("subscription")),
            ("provider", json!(claude_worker::PROVIDER)),
            ("model", model),
            ("reason", json!(s(&decision, "reason"))),
            ("model_reason", json!("claude_worker_delegate")),
            ("alternatives", Value::Array(chain)),
        ],
    )
}

pub fn subscription_completion(
    provider: &str,
    model: &str,
    body: &Value,
    sid: Option<&str>,
) -> Result<Value, Failure> {
    let body = util::merged(body, vec![("stream", json!(false))]);
    // Both callers resolve effective transport before dispatch. Never change it
    // inside an admitted attempt. Go may retry authentication on that same transport.
    if matches!(provider,"opencode-go"|"opencode-console"){return go::complete_exact(&body,model);}
    match providers::get(provider) {
        Some(p) => p.complete(&body, model, sid.unwrap_or("unknown")),
        None => Err(Failure::value(format!("Unsupported subscription provider: {}", provider))),
    }
}

pub fn subscription_payload(result: Value) -> Result<Value, Failure> {
    let choice = result
        .pointer("/choices/0")
        .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'choices'")
            .with_usage(result["usage"].clone()))?;
    if !util::get(choice, "message").is_object() {
        return Err(Failure::value("Invalid subscription completion").with_usage(result["usage"].clone()));
    }
    let usage = match util::get(&result, "usage") {
        v if util::truthy(v) => v.clone(),
        _ => json!({}),
    };
    Ok(util::merged(
        &result,
        vec![("model", json!("auto")), ("usage", usage)],
    ))
}

pub fn stream_chunks(payload: &Value) -> Vec<Value> {
    let base = json!({"id": payload["id"], "object": "chat.completion.chunk", "created": payload["created"],
        "model": payload["model"].as_str().unwrap_or("auto")});
    let chunk = |delta: Value, finish: Value| {
        util::merged(
            &base,
            vec![(
                "choices",
                json!([{"index": 0, "delta": delta, "finish_reason": finish}]),
            )],
        )
    };
    let msg = &payload["choices"][0]["message"];
    let mut out = vec![chunk(json!({"role": "assistant"}), Value::Null)];
    if util::truthy(util::get(msg, "content")) {
        out.push(chunk(json!({"content": msg["content"]}), Value::Null));
    }
    for (i, tc) in util::get(msg, "tool_calls")
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut call = Map::new();
        call.insert("index".into(), json!(i));
        if let Some(o) = tc.as_object() {
            for (k, v) in o {
                call.insert(k.clone(), v.clone());
            }
        }
        out.push(chunk(
            json!({"tool_calls": [Value::Object(call)]}),
            Value::Null,
        ));
    }
    out.push(chunk(
        json!({}),
        payload["choices"][0]["finish_reason"].clone(),
    ));
    out
}

fn sse_line(v: &Value) -> Vec<u8> {
    format!("data: {}\n\n", v).into_bytes()
}

/// Keep a streaming client alive and relay only tool lifecycle metadata from the
/// live journal as `reasoning_content` deltas.
/// Nothing is executed or re-executed: this only forwards events the worker already emitted.
fn with_heartbeat<T>(body: &Value, sink: &Sink, sid: &str, f: impl FnOnce() -> T) -> T {
    if !util::truthy(util::get(body, "stream")) {
        return f();
    }
    sink.open_sse(200);
    let id = format!("chatcmpl-rw-{}", util::uuid_hex());
    let created = util::now_i();
    let chunk = |delta: Value| {
        sse_line(&json!({"id": id, "object": "chat.completion.chunk", "created": created, "model": "auto",
                         "choices": [{"index": 0, "delta": delta, "finish_reason": null}]}))
    };
    let beat = chunk(json!({"role": "assistant", "content": ""}));
    let relay = std::env::var("ROUTEWISE_LIVE_STREAM").map(|v| v != "0").unwrap_or(true);
    let turn = live_events::StreamTurn::new(sid, format!("stream-{}", util::uuid_hex()));
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let beat_sink = sink.clone();
        let turn_r = turn.clone();
        scope.spawn(move || {
            let mut seen = 0u64;
            let mut last_write = Instant::now();
            let drain = |seen: &mut u64, last_write: &mut Instant| -> bool {
                if !relay {
                    return true;
                }
                for text in turn_r.progress(seen) {
                    if beat_sink.write(chunk(json!({"reasoning_content": text}))).is_err() {
                        return false;
                    }
                    *last_write = Instant::now();
                }
                true
            };
            loop {
                match stop_rx.recv_timeout(Duration::from_millis(LIVE_POLL_MS)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !drain(&mut seen, &mut last_write) {
                            return;
                        }
                        if last_write.elapsed() >= Duration::from_secs(HEARTBEAT_SECONDS) {
                            if beat_sink.write(beat.clone()).is_err() {
                                return;
                            }
                            last_write = Instant::now();
                        }
                    }
                    _ => {
                        drain(&mut seen, &mut last_write);
                        return;
                    }
                }
            }
        });
        let out = live_events::with_context(Some(turn), f);
        drop(stop_tx);
        out
    })
}

/// Shared inputs for executing one decided request.
struct Exec<'a> {
    operation:&'a std::cell::RefCell<crate::application::orchestration_scheduler::Operation>,
    app: Option<&'a App>,
    cfg: &'a Value,
    key: &'a str,
    body: &'a Value,
    turn: &'a Turn,
    sink: &'a Sink,
}

impl Exec<'_> {
    /// Execute a subscription-route completion, failing over across candidates and
    /// finally degrading to the budget route. `Ok(None)` when OpenRouter already replied.
    fn run_subscription(&self, mut decision: Value, client_only: bool) -> Result<Option<Value>, Failure> {
        let cfg = self.cfg;
        let fixed = decision["fixed_chain"] == true;
        let images = Images::new(self.body);
        let rows = if images.required() {
            matrix_rows(cfg)?
        } else {
            matrix_rows(cfg).unwrap_or_default()
        };
        let raw = match util::get(&decision, "alternatives") {
            v if util::truthy(v) => v.clone(),
            _ => util::get(util::get(cfg, "routes"), "subscription").clone(),
        };
        let mut candidates: Vec<Value> = raw.as_array().cloned().unwrap_or_else(|| vec![raw.clone()]);
        candidates.retain(|c| (!client_only || !uses_worker(s(c, "provider"), cfg))
            && images.allows(c, &rows, cfg));
        let mut tried: Vec<String> = Vec::new();
        // After a failover the next model gets a compressed handoff instead of a cold start.
        let mut handoff_body: Option<Value> = None;
        loop {
            let body: &Value = handoff_body.as_ref().unwrap_or(self.body);
            if s(&decision, "provider") == CLAUDE_POOL_PROVIDER
                && !anthropic_direct(cfg)
                && claude_worker_ready(cfg)
            {
                decision["provider"] = json!(claude_worker::PROVIDER);
            }
            // Vendor CLI missing or signed out: an API key for the same vendor serves the seat.
            let seat = s(&decision, "provider").to_string();
            if let Some(api) = (!fixed).then(|| providers::effective(&seat)).flatten() {
                decision["provider"] = json!(api);
                decision["model_reason"] = json!(format!("api_key_for_{}", seat));
            }
            if !images.allows(&decision, &rows, cfg) { return Err(no_vision()); }
            if !s(&decision, "model_reason").contains("vision images=") {
                images.mark(&mut decision);
            }
            let provider = s(&decision, "provider").to_string();
            if client_only && provider == claude_worker::PROVIDER {
                self.sink.error(400, claude_worker::CLIENT_ONLY);
                self.turn.flow.end("error");
                return Ok(None);
            }
            let model = s(&decision, "model").to_string();
            let reason = if provider != seat && s(&decision, "model_reason").starts_with("api_key_for_") {
                "subscription_api_adapter"
            } else { s(&decision, "model_reason") };
            self.turn.flow.select(&provider, &model, s(&decision, "route"), reason);
            // Over the context threshold: send a compacted history (summary + recent tail).
            let compacted = if images.required() {
                None
            } else {
                compaction::prepare_with(cfg, body, &self.turn.sid, &provider, &model, |f| {
                    with_heartbeat(body, self.sink, &self.turn.sid, f)
                })
            };
            let body: &Value = compacted.as_ref().unwrap_or(body);
            let adapter = match crate::upstream::acp::select(cfg, &provider, body) {
                Ok(path) => path,
                Err(_) => { self.sink.error(400, "ACP requires an installed adapter and a text-only request"); return Ok(None); }
            };
            let started = Instant::now();
            let covered=if custom::is_custom_id(&provider){custom::find(cfg,&provider).is_some_and(|c|custom::billing(&c)=="subscription")}else{!matches!(provider.as_str(),"openai-api"|"anthropic-api")};
            let row = if covered { &Value::Null } else { admission_row(&rows, &provider, &model) };
            let bound = admission::reserve(body, &provider, covered, row);
            let mut operation = self.operation.borrow_mut();
            let send = admission::begin(&mut operation, self.sink, &provider, bound)?;
            if fixed && self.app.is_some_and(|app| orchestration_direct::fixed_policy_changed(cfg, &app.cfg())) {
                self.sink.error(403, "Routing policy changed");
                self.turn.flow.end("error");
                return Ok(None);
            }
            let mut executed = None;
            let mut reported = String::new();
            let seconds = upstream::seconds(cfg);
            let mut go_usage = None;
            let mut go_streamed = false;
            let mut replayed = false;
            self.turn.flow.attempt(&model);
            let result = (|| -> Result<Value, Failure> {
                if provider == CLAUDE_POOL_PROVIDER && !anthropic_direct(cfg) {
                    return Err(Failure::new(
                        "ClaudeRouteDisabled",
                        Kind::Other,
                        "Anthropic direct is off and the Claude Code worker is unavailable; enable one of them on the dashboard Claude Code page",
                    ));
                }
                let completion = if let Some(path) = adapter {
                    let mut reply = with_heartbeat(body, self.sink, &self.turn.sid, || {
                        crate::upstream::acp::complete_inference(&path, body, &model, seconds)
                    })?;
                    reply.as_object_mut().unwrap().remove("_execution_model");
                    reply
                } else if provider == claude_worker::PROVIDER {
                    let mut reply = with_heartbeat(body, self.sink, &self.turn.sid, || {
                        claude_worker::complete(body, &model, &self.turn.sid, cfg, &mut replayed)
                    })?;
                    if let Some(obj) = reply.as_object_mut() {
                        let observed = obj.remove("_execution_model").and_then(|v| v.as_str().map(str::to_owned));
                        let configured = obj.remove("_configured_model").and_then(|v| v.as_str().map(str::to_owned));
                        reported = observed.clone().unwrap_or_default();
                        // Preserve the existing ledger fallback without calling it an observation.
                        executed = observed.or(configured);
                    }
                    reply
                } else if matches!(provider.as_str(), "openai-codex" | "openai-api" | "anthropic-api") {
                    with_heartbeat(body, self.sink, &self.turn.sid, || {
                        match provider.as_str() {
                            "openai-codex" => codex::complete_inference(body, &model, &self.turn.sid, false, seconds),
                            "openai-api" => crate::upstream::apikey::chat_inference(credentials::Api::OpenAi, body, &model, seconds),
                            _ => crate::upstream::apikey::anthropic_inference(body, &model, false, seconds),
                        }
                    })?
                } else if custom::is_custom_id(&provider) && fixed {
                    let reply = custom::complete(cfg, &provider, &model, body)?;
                    if reply["model"] != model {
                        return Err(Failure::runtime("Upstream model differs from fixed selection")
                            .with_usage(reply["usage"].clone()));
                    }
                    reply
                } else if custom::is_custom_id(&provider) {
                    with_heartbeat(body, self.sink, &self.turn.sid, || {
                        custom::complete(cfg, &provider, &model, body)
                    })?
                } else if matches!(provider.as_str(), "opencode-go" | "opencode-console") {
                    if body["stream"] != true {
                        go::complete_inference(body, &model, seconds)?
                    } else {
                        match go::stream_inference(body, &model, seconds, |mut frame| {
                            if let Some(value) = observed_model(s(&frame, "model")) { reported = value.to_owned(); }
                            self.turn.flow.observe(&frame);
                            if frame["usage"].is_object() { go_usage = Some(frame["usage"].clone()); }
                            if frame["choices"].is_array() {
                                self.sink.open_sse(200);
                                frame["model"] = json!("auto");
                                self.sink.write(sse_line(&frame)).map_err(|_| Failure::new("BrokenPipeError", Kind::Connection, "client disconnected"))?;
                            }
                            Ok(())
                        })? {
                            Some(payload) => payload,
                            None => {
                                go_streamed = true;
                                return Ok(json!({"usage":go_usage}));
                            }
                        }
                    }
                } else {
                    subscription_completion(&provider, &model, body, Some(&self.turn.sid))?
                };
                if provider != claude_worker::PROVIDER {
                    reported = s(&completion, "model").to_owned();
                }
                subscription_payload(completion)
            })();
            // A failed spawn produced no worker output. The SSE channel may
            // already be open for router heartbeats, not model content.
            let retry = !self.sink.disconnected() && result.as_ref().is_err_and(|e| {
                admission::safe(e) && (!self.sink.sse_open() || e.kind == Kind::WorkerNotStarted)
            }) && (!fixed || candidates.len() > 1 || decision["fixed_pool"] != true);
            if result.is_err() {
                self.turn.flow.result(&provider, &reported, if self.sink.disconnected() { "stopped" } else { "error" });
            }
            send.finish(result.as_ref().ok().and_then(|p|p.get("_provider_usage").or_else(||p.get("usage"))),result.as_ref().err(),retry)?;
            drop(operation);
            let exc = match result {
                Ok(mut payload) => {
                    let model = executed.unwrap_or(model);
                    let latency = elapsed_ms(started);
                    let local = provider == claude_worker::PROVIDER
                        && payload.as_object_mut().and_then(|p| p.remove("_local_no_inference")) == Some(json!(true));
                    if !replayed && !local { self.turn.flow.observe(&payload); }
                    self.turn.flow.result(&provider, &reported,
                        if replayed { "replayed" } else if local { "local" } else { "complete" });
                    let translated = if provider == "anthropic-api" {
                        payload.as_object_mut().and_then(|p| p.remove("_provider_usage"))
                    } else { None };
                    if !replayed {
                        record_inference(None,
                            self.turn, &decision, &provider, &model, "complete",
                            translated.as_ref().or_else(|| payload.get("usage")),
                            if local { "local" } else { "subscription" }, None, latency,
                        );
                    }
                    if go_streamed {
                        let _ = self.sink.write(b"data: [DONE]\n\n".to_vec());
                        return Ok(None);
                    }
                    if matches!(provider.as_str(), "claude-code" | "openai-codex") && !local {
                        // Restore the numeric Chat contract only after recording the nullable measurement.
                        let u = &payload["usage"];
                        let n = |key: &str| u[key].as_i64().unwrap_or(0);
                        let prompt = u["prompt_tokens"].as_i64().unwrap_or_else(|| {
                            n("input_tokens").saturating_add(n("cache_read_tokens")).saturating_add(n("cache_write_tokens"))
                        });
                        let output = n("completion_tokens");
                        payload["usage"] = json!({"prompt_tokens":prompt,"completion_tokens":output,
                            "total_tokens":u["total_tokens"].as_i64().unwrap_or_else(|| prompt.saturating_add(output))});
                    }
                    live_delivered(self.turn, &provider, &model, workload(&decision), latency);
                    return Ok(Some(payload));
                }
                // Fail closed even for unclassified job/response errors. A silent
                // worker can already have run tools; heartbeats only show delivery.
                Err(mut e) if provider == claude_worker::PROVIDER && e.kind != Kind::WorkerNotStarted => {
                    e.kind = Kind::WorkerOutcomeUnknown;
                    e
                }
                Err(e) => e,
            };
            tried.push(provider.clone());
            // Candidates are named by seat, not by the API stand-in that served them.
            tried.push(seat.clone());
            tried.push(pool_provider(&provider).to_string());
            if pool_provider(&provider) == CLAUDE_POOL_PROVIDER {
                tried.push(CLAUDE_POOL_PROVIDER.into());
                tried.push(claude_worker::PROVIDER.into());
            }
            if fixed {
                candidates.retain(|c| !(c["provider"] == decision["provider"] && c["model"] == model));
            }
            let free_only = util::get(cfg, "fallback_free_only") == &Value::Bool(true);
            let mut remaining: Vec<&Value> = candidates
                .iter()
                .filter(|c| fixed || !tried.iter().any(|t| t == s(c, "provider")))
                .filter(|c| !free_only || orchestration_direct::subscription_retry(cfg, s(c, "provider")))
                .collect();
            let budget = router::fallback_route(cfg, "budget");
            let target = match remaining.first() {
                Some(c) => format!("{}/{}", s(c, "provider"), s(c, "model")),
                None => format!(
                    "budget route ({})",
                    if free_only {
                        "free OpenRouter model".to_string()
                    } else if s(&budget, "model").is_empty() {
                        "router-selected OpenRouter model".to_string()
                    } else {
                        format!("{}/{}", s(&budget, "provider"), s(&budget, "model"))
                    }
                ),
            };
            if !replayed {
                record_inference(None,
                    self.turn, &decision, &provider, &model, "error",
                    exc.usage.as_deref(), "subscription",
                    Some((error_class(&exc), images.detail(&exc, Some(&target)))),
                    elapsed_ms(started),
                );
            }
            if exc
                .status
                .map(|c| QUOTA_STATUS_CODES.contains(&c))
                .unwrap_or(false)
            {
                let credential = if fixed { s(&decision, "credential").to_string() } else { pool_credential(cfg, &provider) };
                let health = auth_health::record_failure(
                    &credential,
                    pool::backoff_from_error(&exc, auth_health::AUTH_FAIL_BACKOFF),
                );
                if fixed {
                    remaining.retain(|c| auth_health::is_available(s(c, "credential"), &health));
                }
            }
            if exc.kind == Kind::WorkerOutcomeUnknown {
                // Keep the upstream status for cooldowns, but don't invite SDK
                // retries with a 429/5xx or a 409 on the client connection.
                let payload = json!({"error": {
                    "code": WORKER_UNKNOWN, "message": WORKER_WARNING, "retryable": false
                }});
                if self.sink.sse_open() {
                    let _ = self.sink.write(sse_line(&payload));
                    let _ = self.sink.write(b"data: [DONE]\n\n".to_vec());
                } else {
                    self.sink.send_json(422, &payload);
                }
                return Ok(None);
            }
            if !retry {return Err(exc);}
            let code = exc
                .status
                .map(|c| c.to_string())
                .unwrap_or_else(|| error_class(&exc).to_string());
            if let Some(next) = remaining.first() {
                warn!(
                    LOG,
                    "Subscription {} failed ({}: {}); trying next candidate",
                    provider,
                    exc.type_name,
                    code
                );
                decision = util::merged(
                    &decision,
                    vec![
                        ("provider", next["provider"].clone()),
                        ("model", next["model"].clone()),
                        ("reason", json!("quota_exhausted_failover")),
                        ("credential", next["credential"].clone()),
                        ("model_reason", json!(format!("failover_from_{}", provider))),
                    ],
                );
                let (np, nm) = (s(next, "provider").to_string(), s(next, "model").to_string());
                self.turn.flow.fallback(&np, &nm, s(&decision, "route"), s(&decision, "reason"));
                let np = if np == CLAUDE_POOL_PROVIDER && !anthropic_direct(cfg) { claude_worker::PROVIDER.to_string() } else { np };
                // Compression can strip image parts or expose them to a text-only summarizer.
                if images.required() { continue; }
                let prepared = if util::truthy(util::get(body, "stream")) {
                    with_heartbeat(body, self.sink, &self.turn.sid, || {
                        handoff::prepare(cfg, body, &self.turn.sid, &provider, &np, &nm)
                    })
                } else {
                    handoff::prepare(cfg, body, &self.turn.sid, &provider, &np, &nm)
                };
                if let Some(b) = prepared {
                    info!(LOG, "handoff: compressed context for {} -> {}", provider, np);
                    handoff_body = Some(b);
                }
                continue;
            }
            if fixed && decision["fixed_pool"] == true { return Err(exc); }
            if fixed { orchestration_direct::fixed_budget_eligible(cfg, self.key)?; }
            warn!(
                LOG,
                "All subscription credentials exhausted/failed ({}: {}); degrading to budget route",
                exc.type_name,
                code
            );
            let budget = router::fallback_route(cfg, "budget");
            decision = if free_only {
                free_fallback(body, &decision, cfg, self.key, &mut |_| {}, Some(&self.turn.flow))?
            } else {
                util::merged(
                    &decision,
                    vec![
                        ("route", json!("budget")),
                        (
                            "provider",
                            budget
                                .get("provider")
                                .cloned()
                                .ok_or_else(|| key_error("provider"))?,
                        ),
                        (
                            "model",
                            budget
                                .get("model")
                                .cloned()
                                .ok_or_else(|| key_error("model"))?,
                        ),
                        ("reason", json!("all_subscriptions_exhausted")),
                    ],
                )
            };
            if images.required() && !free_only {
                let (model, reason) = select_upstream(&images.prompt(String::new()), &decision,
                    cfg, self.key, tools_required(body), &images, &mut |_| {}, Some(&self.turn.flow))?;
                decision["model"] = json!(model);
                decision["model_reason"] = json!(reason);
            }
            let degraded = Exec { body, ..*self };
            self.turn.flow.fallback(s(&decision, "provider"), s(&decision, "model"),
                s(&decision, "route"), s(&decision, "reason"));
            degraded.openrouter(decision)?;
            return Ok(None);
        }
    }

    /// Relay to OpenRouter (streaming or not), retrying the next free model when allowed.
    fn openrouter(&self, mut decision: Value) -> Result<(), Failure> {
        let images = Images::new(self.body);
        loop {
            if !s(&decision, "model_reason").contains("vision images=") {
                images.mark(&mut decision);
            }
            let model = s(&decision, "model").to_string();
            self.turn.flow.select(s(&decision, "provider"), &model, s(&decision, "route"), s(&decision, "model_reason"));
            let mut started = false;
            let mut usage: Option<Value> = None;
            let t0 = Instant::now();
            let stream = util::truthy(util::get(self.body, "stream"));
            let mut reported = String::new();
            let mut dispatched = false;
            let attempt = self.openrouter_attempt(&decision, &model, stream, &mut started, &mut usage, &mut reported, &mut dispatched);
            let exc = match attempt {
                Err(e) if e.type_name == "AdmissionDenied" => return Err(e),
                Ok(Step::Done(payload)) => {
                    self.turn.flow.result(s(&decision, "provider"), &reported, "complete");
                    let latency = elapsed_ms(t0);
                    record_inference(None,
                        self.turn,
                        &decision,
                        s(&decision, "provider"),
                        &model,
                        "complete",
                        usage.as_ref(),
                        cost_basis(usage.as_ref()),
                        None,
                        latency,
                    );
                    live_delivered(
                        self.turn,
                        s(&decision, "provider"),
                        &model,
                        workload(&decision),
                        latency,
                    );
                    if let Some(p) = payload {
                        self.sink.send_json(200, &p);
                    }
                    return Ok(());
                }
                Ok(Step::Retry(next)) => {
                    self.turn.flow.fallback(s(&next, "provider"), s(&next, "model"), s(&next, "route"), s(&next, "reason"));
                    decision = next;
                    continue;
                }
                Err(e) => e,
            };
            let class = if started {
                "stream_interrupted"
            } else {
                error_class(&exc)
            };
            if dispatched {
                self.turn.flow.result(s(&decision, "provider"), &reported,
                    if self.sink.disconnected() { "stopped" } else { "error" });
            } else {
                self.turn.flow.end("error");
            }
            record_inference(None,
                self.turn,
                &decision,
                s(&decision, "provider"),
                &model,
                "error",
                usage.as_ref(),
                cost_basis(usage.as_ref()),
                Some((class, images.detail(&exc, None))),
                elapsed_ms(t0),
            );
            let code = if exc.kind == Kind::Http {
                exc.status.unwrap_or(502)
            } else {
                502
            };
            warn!(LOG, "OpenRouter failed ({})", exc.type_name);
            if started {
                let _ = self.sink.write(b"data: {\"error\":{\"message\":\"OpenRouter stream interrupted\"}}\n\ndata: [DONE]\n\n".to_vec());
                return Ok(());
            }
            let remaining = util::get(&decision, "free_remaining")
                .as_array()
                .cloned()
                .unwrap_or_default();
            if admission::safe(&exc) && !self.sink.disconnected() && util::truthy(util::get(&decision, "free_only")) && !remaining.is_empty() {
                decision = util::merged(
                    &decision,
                    vec![
                        ("model", remaining[0].clone()),
                        ("free_remaining", Value::Array(remaining[1..].to_vec())),
                        ("model_reason", json!("next_free_model")),
                    ],
                );
                self.turn.flow.fallback(s(&decision, "provider"), s(&decision, "model"), s(&decision, "route"), "next_free_model");
                continue;
            }
            if self.sink.sse_open() {
                self.sink.sse_error("OpenRouter request failed");
            } else {
                self.sink.send_json(
                    code,
                    &json!({"error": {"message": "OpenRouter request failed", "code": code}}),
                );
            }
            return Ok(());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn openrouter_attempt(
        &self,
        decision: &Value,
        model: &str,
        stream: bool,
        started: &mut bool,
        usage: &mut Option<Value>,
        reported: &mut String,
        dispatched: &mut bool,
    ) -> Result<Step, Failure> {
        let key = self.key;
        if key.is_empty() {
            return Err(Failure::runtime("OPENROUTER_API_KEY missing"));
        }
        let mut outbound = self.body.as_object().cloned().unwrap_or_default();
        outbound.insert("model".into(), json!(model));
        let images = Images::new(self.body);
        if images.required() {
            for field in ["models", "route", "plugins", "transforms", "provider"] {
                outbound.remove(field);
            }
        }
        if util::get(self.cfg, "fallback_free_only") == &Value::Bool(true)
            && s(decision, "route") == "budget"
        {
            if !util::truthy(util::get(decision, "free_only")) {
                return Ok(Step::Retry(free_fallback(
                    self.body,
                    decision,
                    self.cfg,
                    key,
                    &mut |_| {},
                    Some(&self.turn.flow),
                )?));
            }
            let context = if images.required() { request_context(self.body) } else { 0.0 };
            let allowed = catalog::free_models(key, tools_required(self.body), context)?;
            if !allowed.iter().any(|m| s(m, "id") == model && (!images.required() || pool::supports_vision(m))) {
                return Err(Failure::runtime(
                    "Free model price/availability changed; paid fallback blocked",
                ));
            }
            // Prevent caller-supplied alternate paid models and charged plugins.
            for field in ["models", "route", "plugins", "transforms", "provider"] {
                outbound.remove(field);
            }
            outbound.insert(
                "provider".into(),
                json!({"max_price": {"prompt": 0, "completion": 0, "request": 0}}),
            );
        }
        if stream {
            let mut opts = util::get(self.body, "stream_options")
                .as_object()
                .cloned()
                .unwrap_or_default();
            opts.insert("include_usage".into(), json!(true));
            outbound.insert("stream_options".into(), Value::Object(opts));
        }
        let outbound = Value::Object(outbound);
        let base = credentials::base_url(credentials::Api::OpenRouter);
        let endpoint = format!("{base}/chat/completions");
        let req = Request::new(&endpoint, 180.0).bearer(key).no_redirects();
        let covered = decision["free_only"] == true;
        // Alternate models and charged plugins are not priced by a single model row.
        let rows = if !covered && ["models", "route", "plugins"].iter().all(|k| outbound[*k].is_null()) {
            matrix_rows(self.cfg).unwrap_or_default()
        } else {
            Vec::new()
        };
        let row = admission_row(&rows, "openrouter", model);
        let bound = admission::reserve(&outbound, "openrouter", covered, row);
        let mut operation = self.operation.borrow_mut();
        let send = admission::begin(&mut operation, self.sink, "openrouter", bound)?;
        *dispatched = true;
        self.turn.flow.attempt(model);
        let result = openrouter_http(&self.turn.flow, &req, &outbound, upstream::seconds(self.cfg), stream, self.sink, started, usage, reported);
        let retry=!*started && result.as_ref().is_err_and(|e|admission::safe(e));
        send.finish(usage.as_ref(),result.as_ref().err(),retry)?;
        result
    }
}

fn observed_model(model: &str) -> Option<&str> {
    (model != "auto" && !model.is_empty() && model.len() <= 256
        && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:+@-/".contains(&b)))
        .then_some(model)
}

fn openrouter_http(
    flow: &crate::persistence::flow::Flow,
    request: &Request<'_>, outbound: &Value, seconds: u64, stream: bool,
    sink: &Sink, started: &mut bool, usage: &mut Option<Value>, reported: &mut String,
) -> Result<Step, Failure> {
    let response = if stream {
        upstream::post_sse(request, outbound, seconds)?
    } else {
        upstream::Response::Json(upstream::post_json(request, outbound, seconds)?)
    };
    let write = |bytes: Vec<u8>| sink.write(bytes).map_err(|_| {
        Failure::new("BrokenPipeError", Kind::Connection, "client disconnected")
    });
    match response {
        upstream::Response::Json(mut payload) => {
            *reported = observed_model(s(&payload, "model")).unwrap_or_default().to_owned();
            *usage = payload.get("usage").filter(|u| u.is_object()).cloned();
            payload = upstream::chat_json(payload)?;
            flow.observe(&payload);
            payload["model"] = json!("auto");
            if !stream { return Ok(Step::Done(Some(payload))); }
            flow.streaming();
            sink.open_sse(200);
            *started = true;
            for chunk in stream_chunks(&payload) { write(sse_line(&chunk))?; }
            if let Some(u) = usage {
                write(sse_line(&json!({"id":payload["id"],"object":"chat.completion.chunk",
                    "created":payload["created"],"model":"auto","choices":[],"usage":u})))?;
            }
        }
        upstream::Response::Sse(mut response) => {
            // Do not expose upstream metadata/comment frames as user output or allow
            // them to mark a successful inference. DONE must be validated by the parser.
            while let Some(mut event) = response.next_event()? {
                flow.observe(&event);
                let has_choices = event["choices"].is_array();
                if let Some(u) = event.get("usage").filter(|u| u.is_object()) { *usage = Some(u.clone()); }
                if response.has_progress() {
                    if let Some(model) = observed_model(s(&event, "model")) { *reported = model.to_owned(); }
                }
                if !has_choices { continue; }
                if !*started { flow.streaming(); sink.open_sse(response.status()); *started = true; }
                event["model"] = json!("auto");
                write(sse_line(&event))?;
            }
        }
    }
    write(b"data: [DONE]\n\n".to_vec())?;
    Ok(Step::Done(None))

}

enum Step {
    /// Answered; `Some(payload)` still has to be sent (non-streaming).
    Done(Option<Value>),
    /// Re-run with a new decision (free-only fallback).
    Retry(Value),
}

// ------------------------------------------------------------------ handlers

const ACTIVITY_FILTERS: [&str; 6] = ["machine", "harness", "provider", "model", "kind", "status"];

pub fn model_listing(cfg: &Value, key: &str) -> Value {
    orchestration_catalog::listing(cfg, key, None, None).expect("unfiltered discovery has no query to validate")
}

pub fn managed_model_listing(cfg: &Value, key: &str, client: &crate::access::client_tokens::Client) -> Value {
    orchestration_catalog::listing(cfg, key, None, Some(client)).expect("unfiltered discovery has no query to validate")
}

pub fn grantable_model_listing(cfg: &Value, key: &str) -> Value {
    // Only the signed-in key editor uses this view. Disabling direct requests
    // does not remove concrete targets from the Auto candidate set.
    let mut admin_view = cfg.clone();
    if admin_view["orchestration"]["catalog"]["enabled"] == false {
        admin_view["orchestration"]["catalog"]["enabled"] = json!(true);
    }
    model_listing(&admin_view, key)
}

/// Non-management GET routes (after the dashboard).
pub fn get(app: &App, req: &Req, sink: &Sink) {
    let route = req.route();
    let result = (|| -> Result<(), String> {
        if route == "/api/usage" {
            let Ok(hours) = req
                .q1("hours")
                .unwrap_or_else(|| "24".into())
                .trim()
                .parse::<i64>()
            else {
                sink.error(400, "hours must be an integer");
                return Ok(());
            };
            let by = if req.q1("by").as_deref() == Some("model") {
                "model"
            } else {
                "provider"
            };
            sink.send_json(
                200,
                &ledger::usage_report(hours, by, 8).map_err(|e| e.to_string())?,
            );
            return Ok(());
        }
        if route == "/api/activity/summary" {
            // No client, provider or event filters: only the aggregate count is public.
            let days = match req.q1("days").as_deref().unwrap_or("7").parse() {
                Ok(days) => days,
                Err(_) => { sink.error(400, "days must be an integer"); return Ok(()); }
            };
            let total = ledger::activity_total(days).map_err(|e| e.to_string())?;
            sink.send_json(200, &json!({"total": total}));
            return Ok(());
        }
        if route == "/api/activity" {
            let mut filters = Map::new();
            for k in ACTIVITY_FILTERS {
                if let Some(v) = req.q1(k) {
                    filters.insert(k.into(), json!(v));
                }
            }
            let int = |k: &str, d: i64| -> Result<Option<i64>, ()> {
                match req.q1(k) {
                    None => Ok(if d < 0 { None } else { Some(d) }),
                    Some(v) => v.trim().parse().map(Some).map_err(|_| ()),
                }
            };
            let (Ok(limit), Ok(before), Ok(days)) =
                (int("limit", 200), int("before_id", -1), int("days", 30))
            else {
                sink.error(400, "limit, before_id and days must be integers");
                return Ok(());
            };
            let data = ledger::activity(&filters, limit.unwrap_or(200), before, days.unwrap_or(30))
                .map_err(|e| e.to_string())?;
            sink.send_json(200, &redact_details(app, req, data, "events"));
            return Ok(());
        }
        let cfg = app.cfg();
        match route {
            "/api/stats" => {
                let mut stats = ledger::snapshot().map_err(|e| e.to_string())?;
                let machine = management::machine_label().unwrap_or_else(|| "—".into());
                stats["identity"] = json!({"machine": machine, "hostname": util::hostname(),
                                           "routing_mode": util::str_or(&cfg, "routing_mode", "legacy")});
                sink.send_json(200, &redact_details(app, req, stats, "recent"));
            }
            "/api/matrix" => {
                let data = std::fs::read_to_string(matrix_path(&cfg))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                let or_default = |k: &str, d: Value| match util::get(&data, k) {
                    v if util::truthy(v) => v.clone(),
                    _ => d,
                };
                let mut providers = pool::settings(&cfg).providers();
                providers.sort();
                let mut out = json!({
                    "generated_at": util::get(&data, "generated_at"),
                    "workloads": or_default("workloads", json!([])),
                    "benchmarks": or_default("benchmarks", json!({})),
                    "models": or_default("models", json!([])),
                    "pool_providers": providers,
                    "routing_mode": util::str_or(&cfg, "routing_mode", "legacy"),
                    "fallback_free_only": util::truthy(util::get(&cfg, "fallback_free_only")),
                });
                merge_into(&mut out, matrix::matrix_status(&cfg));
                sink.send_json(200, &out);
            }
            "/api/integrations/status" => sink.send_json(200, &management::status(app)),
            "/health" => {
                let mut out = json!({"status": "ok", "storage": crate::persistence::storage::health()});
                merge_into(&mut out, matrix::matrix_status(&cfg));
                sink.send_json(200, &out);
            }
            _ if route == "/v1/acp/policy" => {
                if crate::access::client_tokens::authenticate(req).is_none() {
                    sink.error(401, "Invalid client key");
                    return Ok(());
                }
                if cfg["acp"]["enabled"] != true {
                    sink.error(403, "ACP disabled");
                    return Ok(());
                }
                sink.send_json(200, &crate::upstream::acp::policy(&cfg));
            }
            _ if route == "/v1/models" => {
                let Some(scoped) = crate::access::client_tokens::authenticate(req) else {
                    sink.error(401, "Invalid client key");
                    return Ok(());
                };
                let key = app.key();
                // Profiles still use the matrix when direct IDs are hidden.
                if !key.is_empty() && std::env::var_os("ROUTEWISE_MATRIX").is_none()
                    && matrix_path(&cfg) == paths::matrix_json() {
                    matrix::maybe_refresh(&cfg, &key);
                }
                match orchestration_catalog::listing(&cfg, &key, Some(req), Some(&scoped)) {
                    Ok(data) => sink.send_json(200, &data),
                    Err(reason) => sink.error(400, reason),
                }
            }
            "/api/limits" => {
                let mut providers: Vec<String> = util::get(util::get(&cfg, "pool"), "target_share")
                    .as_object()
                    .map(|o| o.keys().cloned().collect())
                    .unwrap_or_default();
                if providers.is_empty() {
                    providers.push("openai-codex".into());
                }
                // Claude Code runs on the Claude plan: report it once, under the pool name.
                if claude_worker::enabled(&cfg)
                    && !providers.iter().any(|p| p == CLAUDE_POOL_PROVIDER || p == claude_worker::PROVIDER)
                {
                    providers.push(claude_worker::PROVIDER.into());
                }
                let ttl = if req.q1("refresh").is_some() { 0.0 } else { 120.0 };
                let mut data = real_limits(ttl, &providers);
                if data.contains_key(CLAUDE_POOL_PROVIDER) {
                    data.remove(claude_worker::PROVIDER);
                }
                if let Some(credits) = catalog::openrouter_limits(&credentials::snapshot(credentials::Api::OpenRouter).key, 60.0) {
                    data.insert("openrouter".into(), credits);
                }
                if !management::authorized(app, req) {
                    // Public Limits only needs displayable windows, not provider response metadata.
                    for windows in data.values_mut().filter_map(Value::as_array_mut) {
                        for window in windows {
                            *window = json!({"label": window["label"], "used_percent": window["used_percent"], "reset_at": window["reset_at"]});
                        }
                    }
                }
                sink.send_json(200, &Value::Object(data));
            }
            _ => sink.error(404, "not found"),
        }
        Ok(())
    })();
    if let Err(e) = result {
        warn!(LOG, "GET {} failed: {}", route, e);
        sink.error(500, "internal error");
    }
}

fn merge_into(target: &mut Value, extra: Value) {
    if let (Some(t), Value::Object(e)) = (target.as_object_mut(), extra) {
        t.extend(e);
    }
}

fn auto_root(
    scheduler: &crate::application::orchestration_scheduler::Scheduler,
    cfg: &Value,
) -> Result<crate::application::orchestration_scheduler::Agent, Failure> {
    let policy = &cfg["orchestration"]["scheduler"];
    let limit = policy["auto_max_tokens"].as_u64();
    // The dashboard serializes an empty provider list even without overrides.
    let defaults = policy.is_null() || policy == &json!({}) || policy == &json!({"providers": {}});
    if limit.is_some() || defaults {
        scheduler.new_standalone_auto(limit)
    } else {
        scheduler.new_orchestration()
    }.map_err(|_| admission::denied())
}

const ROLES: [&str; 6] = [
    "system",
    "developer",
    "user",
    "assistant",
    "tool",
    "function",
];

/// POST /v1/chat/completions.
pub fn chat(app: &App, req: &Req, mut body: Value, sink: &Sink, scoped: &crate::access::client_tokens::Client) -> Result<(), Failure> {
    let mut cfg = app.cfg();
    if let Err(e)=admission::cap(&mut body){sink.error(400,&e.message);return Ok(())}
    if !scoped.allows(s(&body, "model")) {
        sink.error(403, "Model is not allowed for this client");
        return Ok(());
    }
    let Ok(scope)=crate::application::orchestration_runtime::prepare(app,&cfg,&mut body,scoped) else{sink.error(403,"Agent scope denied");return Ok(())};
    let subscription=scope.as_ref().is_some_and(|r|r.subscription)||body["metadata"]["subscription_only"]==true;
    body.as_object_mut().unwrap().remove("metadata");
    let client = scoped.identity(&req.peer);
    let requested_raw = s(&body, "model").to_string();
    if requested_raw.is_empty() || messages(&body).is_empty() {
        sink.error(400, "model and nonempty messages required");
        return Ok(());
    }
    // A client that asks for fast speed on `auto` is served by the `auto-fast` profile: fast is a
    // routing decision here, not an upstream per-request flag. The selectors are consumed so no
    // upstream ever sees (or bills) them. Without an enabled, allowed `auto-fast` profile the
    // request keeps its ordinary `auto` routing.
    let mut requested = requested_raw.as_str();
    if fast_speed_requested(&body)
        && matches!(requested, "auto" | "auto-fast")
    {
        let mapped = requested == "auto"
            && orchestration_catalog::enabled_profile(&cfg, "auto-fast").is_some()
            && scoped.allows("auto-fast");
        if let Some(object) = body.as_object_mut() {
            object.remove("service_tier");
            object.remove("speed");
            if mapped {
                object.insert("model".into(), json!("auto-fast"));
            }
        }
        if mapped {
            requested = "auto-fast";
        }
    }
    let msgs = messages(&body);

    let session = session_key(&body, &req.headers);
    let session = format!("{}:{session}", scoped.id);
    let sid = util::sha256_hex(session.as_bytes())[..12].to_string();
    // Opaque per-turn correlation id for the evolution/linkage feature.
    let turn_id = util::uuid_hex();
    if msgs
        .iter()
        .any(|m| !m.is_object() || !ROLES.contains(&util::str_or(m, "role", "\u{0}")))
    {
        sink.error(400, "invalid message structure");
        return Ok(());
    }
    let client_only = match claude_worker::requires_client(&body) {
        Ok(required) => required,
        Err(message) => {
            sink.error(400, message);
            return Ok(());
        }
    };
    let explicit = match clients::hget(&req.headers, "X-Routewise-Session") {
        "" => clients::hget(&req.headers, "X-Jev-Session"),
        value => value,
    };
    let flow = crate::persistence::flow::Flow::chat(&client, requested, scope.as_ref(), &scoped.principal, explicit, msgs);
    flow.request(messages(&body).len(), body["tools"].as_array().map_or(0, Vec::len), body["stream"] == true);
    // Only unrestricted, ordinary Auto may use the full decision and retry chain.
    // Explicit model lists must constrain every executable target before ranking.
    if requested != "auto" || scope.is_some() || subscription || !scoped.unrestricted_models() {
        let turn = Turn { flow, sid, turn_id, client, eval_ctx: None };
        let result = orchestration_direct::chat(app, &cfg, &turn, &body, requested, client_only, sink,scope.as_ref(),subscription,None,Some((scoped, Some(req))),None);
        if result.is_err() { turn.flow.end(if sink.disconnected() { "stopped" } else { "error" }); }
        return result;
    }
    let fixed = orchestration_direct::fixed_auto(&cfg);
    if client_only && !fixed && !client_routes(&mut cfg) {
        sink.error(400, claude_worker::CLIENT_ONLY);
        flow.end("error");
        return Ok(());
    }
    let key = app.key();
    let eval_ctx = if vision::count(&body) == 0 { live_observe(&sid, msgs, &cfg) } else { None };
    let decision = {
        let _guard = app.lock.lock().unwrap_or_else(|e| e.into_inner());
        // Lazy matrix refresh: a stale matrix is rebuilt in the background.
        matrix::maybe_refresh(&cfg, &key);
        let mut states = app.states.lock().unwrap_or_else(|e| e.into_inner());
        choose_route(&body, client_only, fixed, &mut states, &cfg, &key, &sid, &turn_id, &client, &flow)
            .inspect_err(|_| flow.end("error"))?
    };
    if decision["fixed_subscription"] == true {
        let turn = Turn { flow, sid, turn_id, client, eval_ctx };
        let result = orchestration_direct::chat(app, &cfg, &turn, &body, "auto", client_only,
            sink, None, false, None, None, Some(&decision));
        if result.is_err() { turn.flow.end(if sink.disconnected() { "stopped" } else { "error" }); }
        return result;
    }
    flow.routed(s(&decision, "provider"), s(&decision, "model"), s(&decision, "route"), s(&decision, "reason"));
    if matches!(s(&decision, "reason"), "free_fallback" | "all_subscriptions_unavailable" | "all_subscriptions_cooling_down") {
        flow.fallback(s(&decision, "provider"), s(&decision, "model"), s(&decision, "route"), s(&decision, "reason"));
    }
    let fmt_opt = |k: &str, d: &str| match util::get(&decision, k) {
        Value::Null => d.to_string(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    info!(
        LOG,
        "session={} workload={} difficulty={} task_kind={} route={} provider={} model={} reason={} model_reason={} score={} shares24h=[{}]",
        sid,
        fmt_opt("workload", "general"),
        fmt_opt("difficulty", "-"),
        fmt_opt("task_kind", "-"),
        fmt_opt("route", ""),
        fmt_opt("provider", ""),
        fmt_opt("model", ""),
        fmt_opt("reason", ""),
        fmt_opt("model_reason", ""),
        fmt_opt("pool_score", "-"),
        fmt_opt("pool_shares", "")
    );
    let turn = Turn {
        flow,
        sid,
        turn_id,
        client,
        eval_ctx,
    };
    if !crate::access::client_tokens::authenticate(req).is_some_and(|current| {
        current.principal == scoped.principal && current.unrestricted_models()
    }) {
        sink.error(403, "Client access changed");
        turn.flow.end("error");
        return Ok(());
    }
    let result = execute_auto(app, &cfg, &key, &body, &turn, sink, decision, client_only);
    if result.is_err() { turn.flow.end(if sink.disconnected() { "stopped" } else { "error" }); }
    result
}

#[allow(clippy::too_many_arguments)]
fn execute_auto(app: &App, cfg: &Value, key: &str, body: &Value, turn: &Turn,
    sink: &Sink, decision: Value, client_only: bool) -> Result<(), Failure> {
    let root=auto_root(&app.runtime.scheduler, cfg)?;
    let operation=std::cell::RefCell::new(admission::open(&root)?);
    let exec = Exec {
        operation:&operation,
        app: Some(app),
        cfg,
        key,
        body,
        turn,
        sink,
    };
    if s(&decision, "provider") == "openrouter" {
        let compacted = if vision::count(body) == 0 {
            compaction::prepare_with(cfg, body, &turn.sid, "openrouter", s(&decision, "model"), |f| {
                with_heartbeat(body, sink, &turn.sid, f)
            })
        } else {
            None
        };
        if let Some(b) = compacted {
            let exec = Exec { body: &b, ..exec };
            return exec.openrouter(decision);
        }
        return exec.openrouter(decision);
    }
    let fixed = decision["fixed_chain"] == true;
    let Some(mut payload) = exec.run_subscription(decision, client_only)? else {
        return Ok(());
    };
    if fixed { payload["model"] = json!("auto"); }
    if !util::truthy(util::get(body, "stream")) {
        sink.send_json(200, &payload);
        return Ok(());
    }
    sink.open_sse(200);
    for chunk in stream_chunks(&payload) {
        if sink.write(sse_line(&chunk)).is_err() {
            turn.flow.end("stopped");
            return Ok(());
        }
    }
    if sink.write(b"data: [DONE]\n\n".to_vec()).is_err() { turn.flow.end("stopped"); }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn fast_speed_selectors_are_recognized() {
        assert!(fast_speed_requested(&json!({"service_tier": "priority"})));
        assert!(fast_speed_requested(&json!({"service_tier": " FAST "})));
        assert!(fast_speed_requested(&json!({"speed": "fast"})));
        assert!(!fast_speed_requested(&json!({"service_tier": "default"})));
        assert!(!fast_speed_requested(&json!({"service_tier": "auto"})));
        assert!(!fast_speed_requested(&json!({"speed": "standard"})));
        assert!(!fast_speed_requested(&json!({"model": "auto"})));
    }

    #[test]
    fn pool_model_follows_the_task_not_each_message() {
        // Same task keeps the model at any context size.
        assert_eq!(pool_affinity("same_task", false, 1_000.0), Affinity::Keep);
        // A confident new task re-decides, even with a long history.
        assert_eq!(pool_affinity("jev", false, 200_000.0), Affinity::None);
        // An undecided judgment only sticks once a switch is expensive.
        assert_eq!(pool_affinity("low_confidence", false, 4_000.0), Affinity::None);
        assert_eq!(pool_affinity("low_confidence", false, 40_000.0), Affinity::Keep);
        assert_eq!(pool_affinity("decision_error:runtime", false, 40_000.0), Affinity::Keep);
        // A reported failure moves away from the previous model.
        assert_eq!(pool_affinity("same_task", true, 40_000.0), Affinity::Avoid);
    }

    #[test]
    fn quick_actions_use_the_auto_quick_pool() {
        let c = |p: &str, m: &str, q: f64, cost: f64| pool::Candidate {
            provider: p.into(), model: m.into(), score: q, quality: q, quota_cost: cost, breakdown: vec![],
        };
        let ranked = vec![c("openai-codex", "gpt-a", 0.96, 0.96), c("opencode-go", "glm-5.3-flash", 0.26, 0.06)];
        let rows = vec![
            json!({"provider": "openai-codex", "model": "gpt-a"}),
            json!({"provider": "opencode-go", "model": "glm-5.3-flash"}),
        ];
        let cfg = json!({"orchestration": {"profiles": {"auto-quick": {
            "enabled": true, "strategy": "auto-fast", "active_pool": "pool-1",
            "pools": {"pool-1": {"name": "quick", "models": ["opencode-go/glm-5.3-flash"]}}
        }}}});
        let quick = json!({"task_kind": "quick"});
        let pick = quick_choice(&quick, &cfg, &ranked, &rows, (Affinity::None, None)).unwrap();
        assert_eq!(pick.model, "glm-5.3-flash");
        // A same-task continuation keeps its previous pick instead.
        assert!(quick_choice(&quick, &cfg, &ranked, &rows, (Affinity::Keep, Some("opencode-go::glm-5.3-flash"))).is_none());
        // After a reported failure the failed quick model is not retried.
        assert!(quick_choice(&quick, &cfg, &ranked, &rows, (Affinity::Avoid, Some("opencode-go::glm-5.3-flash"))).is_none());
        // Only a confidently classified quick request takes the shortcut.
        assert!(quick_choice(&json!({"task_kind": "standard"}), &cfg, &ranked, &rows, (Affinity::None, None)).is_none());
        assert!(quick_choice(&json!({}), &cfg, &ranked, &rows, (Affinity::None, None)).is_none());
        // A disabled or empty quick profile falls back to ordinary pool routing.
        let mut off = cfg.clone();
        off["orchestration"]["profiles"]["auto-quick"]["enabled"] = json!(false);
        assert!(quick_choice(&quick, &off, &ranked, &rows, (Affinity::None, None)).is_none());
        let mut missing = cfg.clone();
        missing["orchestration"]["profiles"]["auto-quick"]["pools"]["pool-1"]["models"] = json!(["opencode-go/x"]);
        assert!(quick_choice(&quick, &missing, &ranked, &rows, (Affinity::None, None)).is_none());
        // The operator can select another auto-* profile or turn the shortcut off.
        let mut other = cfg;
        other["quick_action"] = json!({"enabled": true, "profile": "auto-speed"});
        other["orchestration"]["profiles"]["auto-speed"] = json!({
            "enabled": true, "strategy": "auto-fast", "active_pool": "fast",
            "pools": {"fast": {"name": "speed", "models": ["openai-codex/gpt-a"]}}
        });
        assert_eq!(quick_choice(&quick, &other, &ranked, &rows, (Affinity::None, None)).unwrap().model, "gpt-a");
        let mut disabled = other.clone();
        disabled["quick_action"] = json!({"enabled": false, "profile": "auto-speed"});
        assert!(quick_choice(&quick, &disabled, &ranked, &rows, (Affinity::None, None)).is_none());
        // An empty or unknown profile selection falls back to the default auto-quick.
        let mut blank = other;
        blank["quick_action"] = json!({"profile": ""});
        assert_eq!(quick_choice(&quick, &blank, &ranked, &rows, (Affinity::None, None)).unwrap().model, "glm-5.3-flash");
    }

    #[test]
    fn simple_economy_prefers_lower_quota() {
        let candidate = |cost| pool::Candidate { provider: "openai-codex".into(), model: format!("m{cost}"), score: 1., quality: 0.9, quota_cost: cost, breakdown: vec![] };
        assert!(!routine_reply("test yaz ve çalıştır", &json!({})));
        assert!(!routine_reply("test", &json!({"simple_economy":false})));
        let ranked = [candidate(0.95), candidate(0.2)];
        let (chosen, _) = shortlist_pick("sadece bana test mesajını yaz", &ranked, &json!({}), "", &mut |_| {}, None, "general", &Default::default(), routine_reply("sadece bana test mesajını yaz", &json!({})));
        assert_eq!(chosen.quota_cost, 0.2);
        let (_, reason) = shortlist_pick("test", &ranked, &json!({}), "", &mut |_| {}, None, "coding", &Default::default(), false);
        assert_ne!(reason, "simple_economy");
    }

    #[test]
    fn affinity_keeps_only_an_eligible_prior_pick() {
        let c = |p: &str, m: &str| pool::Candidate {
            provider: p.into(), model: m.into(), score: 1.0, quality: 1.0, quota_cost: 0.0, breakdown: vec![],
        };
        let ranked = vec![c("openai-codex", "gpt-a"), c("anthropic", "claude-a")];
        let ids = |r: Result<pool::Candidate, Vec<pool::Candidate>>| match r {
            Ok(k) => vec![format!("kept {}", k.ident())],
            Err(v) => v.iter().map(|c| c.ident()).collect(),
        };
        assert_eq!(ids(apply_affinity(&ranked, (Affinity::Keep, Some("anthropic::claude-a")))),
                   vec!["kept anthropic::claude-a"]);
        // Prior no longer eligible (limit, cooldown, missing capability): open choice.
        assert_eq!(ids(apply_affinity(&ranked, (Affinity::Keep, Some("anthropic::gone")))).len(), 2);
        assert_eq!(ids(apply_affinity(&ranked, (Affinity::None, Some("anthropic::claude-a")))).len(), 2);
        assert_eq!(ids(apply_affinity(&ranked, (Affinity::Keep, None))).len(), 2);
        // Failure: everything but the previous model...
        assert_eq!(ids(apply_affinity(&ranked, (Affinity::Avoid, Some("anthropic::claude-a")))),
                   vec!["openai-codex::gpt-a"]);
        // ...unless it is the only eligible one.
        assert_eq!(ids(apply_affinity(&ranked[1..], (Affinity::Avoid, Some("anthropic::claude-a")))),
                   vec!["anthropic::claude-a"]);
    }

    #[test]
    fn prior_pool_pick_reads_stored_pick_only() {
        let prior = json!({"decision": {"provider": "claude-code", "model": "x",
                                         "pool_pick": {"provider": "anthropic", "model": "claude-a"}}});
        assert_eq!(prior_pool_pick(Some(&prior)).as_deref(), Some("anthropic::claude-a"));
        // Decisions from before this change (or legacy mode) carry no pick.
        assert_eq!(prior_pool_pick(Some(&json!({"decision": {"provider": "anthropic"}}))), None);
        assert_eq!(prior_pool_pick(None), None);
    }

    #[test]
    fn vision_history_is_metadata_only_even_on_errors() {
        let body = json!({"messages":[
            {"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.org/private"}}]},
            {"role":"user","content":"secret"}
        ]});
        let images = Images::new(&body);
        assert_eq!(images.prompt("secret".into()), "[vision images=1]");
        let mut decision = json!({"model_reason":"retry"});
        images.mark(&mut decision);
        assert_eq!(decision["model_reason"], "retry; vision images=1");
        let err = Failure::runtime("https://example.org/private data:image/png;base64,AAAA");
        assert_eq!(images.detail(&err, None), "internal");
        assert!(!images.transport_ok(claude_worker::PROVIDER, &json!({})));
    }

    #[tokio::test]
    async fn standalone_auto_long_history() {
        use crate::application::orchestration_scheduler::{Error, Scheduler, SchedulerConfig};
        let body = json!({"model":"auto","messages":[{"role":"user","content":"abc ".repeat(26000)}],"max_tokens":64});
        let mut bound = admission::reserve(&body, "openai-codex", true, &Value::Null);
        assert!(bound.tokens > 100_000);
        let p = "openai-codex";
        let scheduler = Scheduler::new(Default::default(), [p]).unwrap();
        let mut scoped = scheduler.new_orchestration().unwrap().open(1).unwrap();
        assert_eq!(scoped.acquire(p, bound).await.err(), Some(Error::BudgetLimit));
        let policy = json!({"agent":{"max_tokens":100000}});
        let explicit = Scheduler::new(SchedulerConfig::parse(&policy).unwrap(), [p]).unwrap();
        let cfg = json!({"orchestration":{"scheduler":policy}});
        let mut limited = auto_root(&explicit, &cfg).unwrap().open(1).unwrap();
        assert_eq!(limited.acquire(p, bound).await.err(), Some(Error::BudgetLimit));
        let root = auto_root(&scheduler, &json!({})).unwrap();
        let mut op = root.open(1).unwrap();
        op.acquire(p, bound).await.unwrap().begin().unwrap();
        bound.tokens = 1_000_001;
        let mut next = root.open(2).unwrap();
        assert_eq!(next.acquire(p, bound).await.err(), Some(Error::BudgetLimit));
    }

    #[test]
    fn admission_prices_only_the_exact_available_transport_model() {
        let mut rows = vec![
            json!({"provider":"openai-codex","model":"a","max_usd_per_m":1}),
            json!({"provider":"openrouter","model":"a","max_usd_per_m":2}),
            json!({"provider":"openrouter","model":"b","max_usd_per_m":4}),
            json!({"provider":"openrouter","model":"c","max_usd_per_m":1,"available":false}),
        ];
        let body = json!({"max_tokens":32});
        let bound = |rows: &[Value], provider, model, covered| {
            admission::reserve(&body, provider, covered, admission_row(rows, provider, model))
        };
        let a = bound(&rows, "openrouter", "a", false);
        assert_eq!(a.cost_microusd, 2 * a.tokens);
        assert_eq!(bound(&rows, "openrouter", "b", false).cost_microusd, 4 * a.tokens);
        assert_eq!(bound(&rows, "openrouter", "b", true).cost_microusd, 0);
        assert_eq!(bound(&rows, "openai-api", "a", false).cost_microusd, 1_000_000);
        assert_eq!(bound(&rows, "openrouter", "c", false).cost_microusd, 1_000_000);
        rows.push(rows[1].clone());
        assert_eq!(bound(&rows, "openrouter", "a", false).cost_microusd, 1_000_000);
    }

    #[test]
    fn vision_retries_require_exact_model_and_transport() {
        let cfg = json!({});
        let rows = vec![json!({"provider":"anthropic","model":"claude-a","vision":true})];
        let worker = json!({"provider":"claude-code","model":"claude-a"});
        let images = Images::new(&json!({"messages":[{"role":"user","content":[
            {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}
        ]}]}));
        assert!(images.required());
        assert!(images.allows(&worker, &rows, &cfg));
        assert!(!images.allows(&worker, &[], &cfg));
        assert!(!images.allows(&json!({"provider":"anthropic","model":"claude-b"}), &rows, &cfg));
        assert!(!images.allows(&json!({"provider":"opencode-go","model":"claude-a"}), &rows, &cfg));
    }

    #[test]
    fn attempt_usage_survives_failover_and_replay() {
        // Isolate CLI discovery, state and the real SQLite ledger from parallel tests.
        if std::env::var_os("RW_USAGE_CHILD").is_none() {
            let dir = std::env::temp_dir().join(util::uuid_hex());
            std::fs::create_dir(&dir).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", concat!(module_path!(), "::attempt_usage_survives_failover_and_replay").split_once("::").unwrap().1, "--nocapture"])
                .env_clear().env("RW_USAGE_CHILD", &dir).env("PATH", &dir)
                .env("HOME", &dir).env("HERMES_HOME", &dir).env("ROUTEWISE_VAR_DIR", &dir)
                .status().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::env::var_os("RW_USAGE_CHILD"), std::env::var_os("HOME"));
        let cli = |name: &str, script: &str| {
            let path = crate::persistence::paths::home().join(name);
            use std::io::Write;
            let mut file = std::fs::File::create_new(&path).unwrap();
            writeln!(file, "#!/bin/sh\n{script}").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        cli("codex", r#"
if [ "$1" = login ]; then printf 'Logged in\n'; exit; fi
while IFS= read -r line; do
    id=${line#*'"id":"'}; id=${id%%\"*}
    case "$line" in
        *initialized*) continue ;;
        *account/read*) result='{"account":{"type":"chatgpt"}}' ;;
        *thread/start*) result='{"thread":{"id":"thread"},"model":"gpt-test"}' ;;
        *turn/start*) result='{"turn":{"id":"turn"}}' ;;
        *) result='{}' ;;
    esac
    printf '{"id":"%s","result":%s}\n' "$id" "$result"
    case "$line" in *turn/start*) break ;; esac
done
if [ -f "$HOME/tool-case" ]; then
    printf '%s\n' '{"id":1,"method":"item/tool/call","params":{"tool":"fixture","callId":"not-stored","arguments":{"key":"not-stored"}}}'
    printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"turnId":"other","tokenUsage":{"total":{"inputTokens":99,"outputTokens":99}}}}'
    read -r mode < "$HOME/tool-case"
    case "$mode" in
        missing) exit 0 ;;
        delayed) /bin/sleep 0.05; usage='{"last":{"inputTokens":0,"outputTokens":0}}' ;;
        partial) usage='{"total":{"inputTokens":0},"last":{"outputTokens":0}}' ;;
    esac
    printf '{"method":"thread/tokenUsage/updated","params":{"turnId":"turn","tokenUsage":%s}}\n' "$usage"
    exit 0
fi
for i in 1 2; do
    printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"turnId":"turn","tokenUsage":{"last":{"inputTokens":4},"total":{"inputTokens":30,"cachedInputTokens":20,"outputTokens":0,"totalTokens":30}}}}'
done
printf '%s\n' '{"method":"turn/completed","params":{"turn":{"id":"turn","status":"failed"}}}'
"#);
        cli("claude", r#"
while IFS= read -r line; do :; done
printf '%s\n' '{"type":"assistant","message":{"usage":{"input_tokens":2}}}'
printf '%s\n' '{"type":"result","result":"ok","usage":{"input_tokens":5,"output_tokens":6,"cache_read_input_tokens":7,"cache_creation_input_tokens":8}}'
"#);
        let cfg = json!({"claude_worker":{"enabled":true},"handoff":{"enabled":false}});
        let body = json!({"messages":[{"role":"user","content":"hello"}]});
        let turn = Turn { flow: crate::persistence::flow::Flow::start(&Value::Null,"auto",None), sid: "test".into(), turn_id: "one".into(), client: Value::Null, eval_ctx: None };
        let (sink, _rx) = Sink::new();
        let rt=tokio::runtime::Runtime::new().unwrap();
        let _entered=rt.enter();
        let sched=crate::application::orchestration_scheduler::Scheduler::new(Default::default(),crate::application::orchestration_runtime::providers(&cfg)).unwrap();
        let fresh=||admission::open(&sched.new_orchestration().unwrap()).unwrap();
        let op=std::cell::RefCell::new(fresh());
        let exec = Exec { operation:&op,app:None,cfg: &cfg, key: "", body: &body, turn: &turn, sink: &sink };
        let worker = json!({"provider":"claude-code","model":"claude-test"});
        // Failed after reported usage: never silently replay on another worker.
        assert!(exec.run_subscription(json!({"provider":"openai-codex","model":"gpt-test",
            "alternatives":[worker]}), false).is_err());
        drop(op.replace(fresh()));
        let reply=exec.run_subscription(worker.clone(),false).unwrap().unwrap();
        assert_eq!(reply["choices"][0]["message"]["content"], "ok");
        assert_eq!(reply["usage"]["total_tokens"], 26);
        let snapshot = ledger::snapshot().unwrap();
        let events = snapshot["recent"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        let counters = |e: &Value| json!([e["input_tokens"], e["output_tokens"],
            e["cache_read_tokens"], e["cache_write_tokens"], e["total_tokens"]]);
        assert_eq!(events[1]["status"], "error");
        assert_eq!(events[1]["usage_scope"], "attempt_total");
        assert_eq!(events[1]["raw_input_tokens"], 30);
        assert_eq!(events[1]["last_step_input_tokens"], 4);
        assert_eq!(events[0]["last_step_input_tokens"], 2);
        assert_eq!(events[0]["raw_input_tokens"], 5);
        assert_eq!(events[0]["usage_state"], "reported");
        assert_eq!(events[0]["usage_scope"], "attempt_total");
        assert_eq!(counters(&events[1]), json!([10, 0, 20, null, 30]));
        assert_eq!(events[0]["status"], "complete");
        assert_eq!(counters(&events[0]), json!([5, 6, 7, 8, 26]));
        assert_eq!(counters(&snapshot["totals"]), json!([15, 6, 27, null, 56]));
        let report = ledger::usage_report(24, "provider", 10).unwrap();
        let rows = report["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for event in events {
            let row = rows.iter().find(|r| r["provider"] == event["provider"]).unwrap();
            assert_eq!(row["calls"], 1);
            assert_eq!(counters(row), counters(event));
        }
        let db = ledger::connect().unwrap();
        let sql = "SELECT COUNT(*), SUM(total_tokens) FROM events WHERE turn_id='one' AND kind='inference'";
        assert_eq!(ledger::query_rows(&db, sql, &[]).unwrap(), vec![vec![json!(2), json!(56)]]);
        assert_eq!(ledger::usage_rows(0.0).unwrap()[0].3, 20.0);
        drop(op.replace(fresh()));
        exec.run_subscription(worker, false).unwrap().unwrap();
        assert_eq!(ledger::snapshot().unwrap()["totals"]["calls"], 2);

        // The bridge must short-circuit the CLI. Keep the Chat API zeroes, not the measurement.
        let local_body = json!({"messages":[
            {"role":"system","content":"<available_skills>\n- ponytail-mode: lazy dev\n</available_skills>"},
            {"role":"user","content":"use /ponytail-mode please"}],
            "tools":[{"type":"function","function":{"name":"skill_view"}}]});
        let local_cfg = json!({"claude_worker":{"enabled":true,"install_skills":true,
            "skills_dir":crate::persistence::paths::home()},"handoff":{"enabled":false}});
        drop(op.replace(fresh()));
        let local = Exec { cfg:&local_cfg, body:&local_body, ..exec };
        let reply = local.run_subscription(json!({"provider":"claude-code","model":"claude-test"}), false).unwrap().unwrap();
        assert_eq!(reply["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(reply["usage"]["total_tokens"], 0);
        assert!(!reply.to_string().contains("_local_no_inference"));
        let row = &ledger::snapshot().unwrap()["recent"][0];
        assert_eq!(row["usage_state"], "local_no_inference");
        assert!(row["usage_scope"].is_null());
        assert_eq!(counters(row), json!([null,null,null,null,null]));
        println!("local: wire=0 ledger=local_no_inference counters=NULL");

        // Exercise the real wait_turn drain, including an unrelated turn and EOF.
        for (mode, expected) in [
            ("missing", json!(["missing",null,null,null,null,null])),
            ("delayed", json!(["reported","last_step",0,0,0,0])),
            ("partial", json!(["partial","attempt_total",0,null,null,0])),
        ] {
            std::fs::write(crate::persistence::paths::home().join("tool-case"), format!("{mode}\n")).unwrap();
            drop(op.replace(fresh()));
            let reply = exec.run_subscription(json!({"provider":"openai-codex","model":"gpt-test"}), false).unwrap().unwrap();
            assert_eq!(reply["choices"][0]["finish_reason"], "tool_calls");
            assert!(!reply.to_string().contains("_last_step"));
            let row = &ledger::snapshot().unwrap()["recent"][0];
            assert!(!row.to_string().contains("not-stored"));
            let actual = json!([row["usage_state"],row["usage_scope"],row["raw_input_tokens"],
                row["output_tokens"],row["last_step_input_tokens"],row["last_step_output_tokens"]]);
            println!("tool {mode}: {actual}");
            assert_eq!(actual, expected);
        }
        assert_eq!(ledger::snapshot().unwrap()["totals"]["calls"], 6);
        assert_eq!(ledger::usage_rows(0.0).unwrap().len(), 1);
        // Malformed completion: a single explicit zero must survive as partial, not 0/0.
        let err = subscription_payload(json!({"usage":{"completion_tokens":0,
            "prompt_tokens":"0","unused":"not-stored"}})).unwrap_err();
        record_inference(None,&turn, &json!({}), "openai-api", "fixture", "error",
            err.usage.as_deref(), "api", None, 0);
        let row = &ledger::snapshot().unwrap()["recent"][0];
        assert_eq!(row["usage_state"], "partial");
        assert_eq!(row["output_tokens"], 0);
        assert!(row["raw_input_tokens"].is_null() && row["total_tokens"].is_null());
        assert!(!row.to_string().contains("not-stored"));
        println!("error: state=partial raw_input=NULL output=0 total=NULL");
        println!("multiple steps: codex last=4 cumulative=30; claude last=2 cumulative_fresh=5; replay calls=2");
    }

    #[test]
    fn worker_cooldown_wins_over_an_unused_api_fallback() {
        let cfg = json!({"claude_worker": {"enabled": true,
            "binary": std::env::current_exe().unwrap().to_string_lossy()}});
        assert!(claude_worker_ready(&cfg));
        let mut health = auth_health::Health::new();
        health.insert("claude-code".into(), json!({"ok": false, "retry_after": util::now() + 900.0}));
        assert!(!pool_available("anthropic", &cfg, &health, true, Some("anthropic-api")));
    }

    #[test]
    fn heartbeat_relays_journal_as_reasoning_content() {
        let sid = format!("relay-{}", util::uuid_hex());
        let (sink, mut rx) = crate::api::server::Sink::new();
        let body = json!({"stream": true});
        let out = with_heartbeat(&body, &sink, &sid, || {
            live_events::claude(&sid, "stream", json!({"parts": [
                {"type": "thinking", "text_head": "PRIVATE_MARK"},
                {"type": "tool_call", "name": "Bash", "args_head": "ARG_MARK"}]}));
            // A concurrent turn on the same session must not leak into this stream.
            let other = sid.clone();
            std::thread::spawn(move || live_events::with_turn(Some("other-turn".into()), || {
                live_events::claude(&other, "stream", json!({"parts": [{"type": "tool_call", "name": "Read"}]}))
            })).join().unwrap();
            std::thread::sleep(Duration::from_millis(900));
            live_events::claude(&sid, "stream", json!({"parts": [{"type": "tool_call", "name": "Edit"}]}));
            live_events::claude(&sid, "stream", json!({"tool_results": [
                {"name":"Edit", "is_error":true, "tool_result_head":"RESULT_MARK"},
                {"name":"Bash", "is_error":false, "tool_result_head":"RESULT_MARK"}
            ]}));
            7
        });
        assert_eq!(out, 7);
        let mut text = String::new();
        while let Ok(msg) = rx.try_recv() {
            if let crate::api::server::Msg::Data(d) = msg {
                let line = String::from_utf8(d).unwrap();
                assert_eq!(line.matches("_MARK").count(), 0, "raw SSE");
                let v: Value = serde_json::from_str(line.trim_start_matches("data: ").trim()).unwrap();
                text.push_str(v["choices"][0]["delta"]["reasoning_content"].as_str().unwrap_or(""));
            }
        }
        let _ = std::fs::remove_file(live_events::file_for(&sid));
        assert!(text.contains("▸ Bash\n"), "got {text:?}");
        assert!(text.contains("  ↳ Edit · failed\n  ↳ Bash · finished\n"), "got {text:?}");
        assert!(text.contains("▸ Edit"), "final drain missing: {text:?}");
        assert!(!text.contains("▸ Read"), "other turn leaked: {text:?}");
    }

    use super::*;

    #[test]
    fn scrub_redacts_tokens() {
        let out = scrub(
            "failed: Bearer abc.def sk-or-v1-1234567890abcdef\n next",
            1000,
        );
        assert_eq!(out, "failed: [redacted] [redacted] next");
    }

    #[test]
    fn failure_signals() {
        assert!(is_failure_signal("Bu hâlâ olmadı"));
        assert!(is_failure_signal("it doesn't work"));
        assert!(!is_failure_signal("thanks, great"));
    }

    #[test]
    fn silent_worker_error_overrides_retryable_status_and_hides_target() {
        assert!(claude_worker::progress_digest("").is_empty());
        for code in [401, 429, 502, 504] {
            let failure = claude_worker::worker_error("private", code).with_detail("private");
            assert_eq!(error_class(&failure), "worker_outcome_unknown");
            let detail = error_detail(&failure, Some("next-model"));
            assert!(detail.contains("failover blocked") && detail.contains(&code.to_string()));
            assert!(!detail.contains("next-model") && !detail.contains("private"));
        }
    }

    #[test]
    fn error_classes() {
        let http = |c| Failure::new("HTTPError", Kind::Http, "x").with_status(Some(c));
        assert_eq!(error_class(&http(429)), "quota");
        assert_eq!(error_class(&http(401)), "auth");
        assert_eq!(error_class(&http(503)), "upstream_5xx");
        assert_eq!(error_class(&http(404)), "upstream_http");
        assert_eq!(error_class(&Failure::timeout("t")), "timeout");
        assert_eq!(
            error_class(&Failure::new("URLError", Kind::Connection, "x")),
            "connection"
        );
        assert_eq!(error_class(&Failure::runtime("x")), "internal");
    }

    #[test]
    fn chunks_from_payload() {
        let payload = json!({"id": "c1", "created": 1, "choices": [{"message": {"role": "assistant", "content": "hi",
            "tool_calls": [{"id": "t", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
            "finish_reason": "tool_calls"}]});
        let chunks = stream_chunks(&payload);
        assert_eq!(chunks.len(), 4);
        assert_eq!(
            chunks[2]["choices"][0]["delta"]["tool_calls"][0]["index"],
            0
        );
        assert_eq!(chunks[3]["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn delegate_keeps_chain() {
        let cfg =
            json!({"routes": {"subscription": [{"provider": "openai-codex", "model": "gpt"}]}});
        let d = json!({"route": "subscription", "provider": "openai-codex", "model": "gpt"});
        // Worker disabled by default: decision unchanged.
        assert_eq!(delegate_to_claude_worker(d.clone(), &cfg), d);
    }

    #[test]
    fn delegate_preserves_selected_claude_model() {
        let cfg = json!({"claude_worker":{"enabled":true,"workloads":["agentic"],
            "binary":std::env::current_exe().unwrap().to_string_lossy()}});
        let d = json!({"route":"subscription","provider":"anthropic","model":"claude-sonnet-5-5",
            "workload":"agentic","difficulty":"hard"});
        let picked = delegate_with_health(d, &cfg, &auth_health::Health::new());
        assert_eq!(picked["provider"], "claude-code");
        assert_eq!(picked["model"], "claude-sonnet-5-5");
    }

    #[test]
    fn delegate_skips_benched_worker() {
        let cfg = json!({
            "routes": {"subscription": [{"provider": "openai-codex", "model": "gpt"}]},
            "claude_worker": {"enabled": true, "workloads": ["agentic"], "min_difficulty": "simple",
                "binary": std::env::current_exe().unwrap().to_string_lossy()}
        });
        let d = json!({"route": "subscription", "provider": "openai-codex", "model": "gpt",
                       "workload": "agentic", "difficulty": "moderate"});
        let cred = pool_credential(&cfg, claude_worker::PROVIDER);
        let healthy = auth_health::Health::new();
        assert_eq!(
            delegate_with_health(d.clone(), &cfg, &healthy)["provider"],
            claude_worker::PROVIDER
        );
        let mut benched = auth_health::Health::new();
        benched.insert(
            cred.clone(),
            json!({"ok": false, "retry_after": util::now() + 600.0, "detail": "runtime_quota_error"}),
        );
        assert_eq!(delegate_with_health(d.clone(), &cfg, &benched), d);
        let mut expired = auth_health::Health::new();
        expired.insert(
            cred,
            json!({"ok": false, "retry_after": util::now() - 1.0, "detail": "runtime_quota_error"}),
        );
        assert_eq!(
            delegate_with_health(d, &cfg, &expired)["provider"],
            claude_worker::PROVIDER
        );
    }
}

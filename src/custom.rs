//! Custom APIs: user-defined OpenAI-compatible providers, managed from the dashboard.
//!
//! Each one is a `custom_providers` entry in routes.json (never a secret): id
//! `custom-<slug>`, label, base URL, billing mode and the models it serves, each with
//! optional OpenRouter benchmark slugs and prices. Its API key lives in the credential
//! store (`credentials::custom_key`). Once saved it joins the subscription pool like a
//! built-in plan: the capability matrix scores its models, the pool ranks them, failover,
//! cooldown and context handoff apply to it, and evolution learns from its outcomes.
//!
//! Upstream error bodies are never surfaced (they can echo credentials).

use crate::credentials;
use crate::http::{Failure, Kind, Request};
use crate::{catalog, pool, util};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

pub const PREFIX: &str = "custom-";
pub const MAX_PROVIDERS: usize = 10;
pub const MAX_MODELS: usize = 200;
const MAX_LISTED_MODELS: usize = 1000;
const COMPLETE_TIMEOUT: f64 = 300.0;
const LIST_TIMEOUT: f64 = 20.0;
/// Pool share a newly added provider gets when the operator does not pick one.
pub const DEFAULT_SHARE: f64 = 0.1;
pub const BILLING: [&str; 2] = ["per_token", "subscription"];
const FIELDS: [&str; 6] = ["id", "label", "base_url", "billing", "enabled", "models"];
const MODEL_FIELDS: [&str; 4] = ["id", "benchmark_slugs", "input_usd_per_m", "output_usd_per_m"];

struct Res {
    id: Regex,
    model: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        id: Regex::new(r"^custom-[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$").expect("regex"),
        model: Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/+@\-]{0,199}$").expect("regex"),
    })
}

/// Provider ids in the custom namespace (`custom-groq`, `custom-local-vllm`).
pub fn is_custom_id(id: &str) -> bool {
    res().id.is_match(id)
}

/// `custom-<slug>` from a display name, or `None` when nothing usable is left.
pub fn slugify(label: &str) -> Option<String> {
    let mut slug = String::new();
    for c in label.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(32).collect();
    let id = format!("{}{}", PREFIX, slug.trim_end_matches('-'));
    is_custom_id(&id).then_some(id)
}

pub fn entries(cfg: &Value) -> Vec<Value> {
    util::get(cfg, "custom_providers")
        .as_array()
        .cloned()
        .unwrap_or_default()
}

pub fn find(cfg: &Value, id: &str) -> Option<Value> {
    entries(cfg)
        .into_iter()
        .find(|e| util::get_str(e, "id") == Some(id))
}

/// Is `id` a custom provider defined in this configuration?
pub fn known(cfg: &Value, id: &str) -> bool {
    is_custom_id(id) && find(cfg, id).is_some()
}

pub fn enabled(entry: &Value) -> bool {
    entry.get("enabled").map(util::truthy).unwrap_or(true)
}

pub fn label(entry: &Value) -> String {
    util::str_or(entry, "label", util::str_or(entry, "id", "")).to_string()
}

pub fn billing(entry: &Value) -> &str {
    match util::get_str(entry, "billing") {
        Some("subscription") => "subscription",
        _ => "per_token",
    }
}

/// Base URL without a trailing slash, or `None` when it is not a plain http(s) URL.
pub fn clean_base_url(raw: &str) -> Option<String> {
    let url = raw.trim().trim_end_matches('/');
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next().unwrap_or("");
    let ok = !host.is_empty()
        && url.len() <= 300
        && !host.contains('@')
        && !url.contains(['?', '#'])
        && url.chars().all(|c| c.is_ascii_graphic());
    ok.then(|| url.to_string())
}

fn err<T>(m: impl Into<String>) -> Result<T, String> {
    Err(m.into())
}

fn price_ok(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.as_f64().is_some_and(|f| f.is_finite() && (0.0..=10_000.0).contains(&f)))
}

/// Validate the `custom_providers` list (routes.json).
pub fn validate(list: &Value) -> Result<(), String> {
    let Some(list) = list.as_array().filter(|l| l.len() <= MAX_PROVIDERS) else {
        return err(format!("custom_providers must be a list of at most {}", MAX_PROVIDERS));
    };
    let mut ids = HashSet::new();
    for e in list {
        let Some(obj) = e.as_object() else {
            return err("each custom provider must be an object");
        };
        if let Some(k) = obj.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return err(format!("unknown custom provider field: {}", k));
        }
        let id = util::str_or(e, "id", "");
        if !is_custom_id(id) {
            return err("custom provider id must look like custom-name (lowercase letters, digits, dashes)");
        }
        if !ids.insert(id.to_string()) {
            return err(format!("duplicate custom provider id: {}", id));
        }
        let name = util::str_or(e, "label", "");
        if name.trim().is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return err(format!("{}: label must be 1 to 64 characters", id));
        }
        if clean_base_url(util::str_or(e, "base_url", "")).is_none() {
            return err(format!("{}: base_url must be an http(s) URL without credentials", id));
        }
        if let Some(b) = e.get("billing") {
            if !b.as_str().is_some_and(|b| BILLING.contains(&b)) {
                return err(format!("{}: billing must be per_token or subscription", id));
            }
        }
        if e.get("enabled").is_some_and(|v| !v.is_boolean()) {
            return err(format!("{}: enabled must be true or false", id));
        }
        let Some(models) = e
            .get("models")
            .and_then(Value::as_array)
            .filter(|m| !m.is_empty() && m.len() <= MAX_MODELS)
        else {
            return err(format!("{}: pick between 1 and {} models", id, MAX_MODELS));
        };
        let mut seen = HashSet::new();
        for m in models {
            let Some(mo) = m.as_object() else {
                return err(format!("{}: each model must be an object", id));
            };
            if let Some(k) = mo.keys().find(|k| !MODEL_FIELDS.contains(&k.as_str())) {
                return err(format!("{}: unknown model field: {}", id, k));
            }
            let mid = util::str_or(m, "id", "");
            if !res().model.is_match(mid) {
                return err(format!("{}: invalid model id {:?}", id, mid));
            }
            if !seen.insert(mid.to_string()) {
                return err(format!("{}: duplicate model {}", id, mid));
            }
            if let Some(slugs) = m.get("benchmark_slugs") {
                let ok = slugs.as_array().is_some_and(|a| {
                    a.len() <= 5
                        && a.iter().all(|s| s.as_str().is_some_and(|s| res().model.is_match(s)))
                });
                if !ok {
                    return err(format!("{}: benchmark_slugs of {} must be up to 5 model slugs", id, mid));
                }
            }
            for field in ["input_usd_per_m", "output_usd_per_m"] {
                if m.get(field).is_some_and(|v| !price_ok(v)) {
                    return err(format!("{}: {} of {} must be a number from 0 to 10000", id, field, mid));
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ transport

fn upstream_error(name: &str, f: Failure) -> Failure {
    if f.kind != Kind::Http {
        // Connection/timeout failures carry no upstream body; keep their own message.
        return Failure::new("CustomApiError", f.kind, format!("{}: {}", name, f.message));
    }
    let mut out = Failure::new(
        "CustomApiError",
        Kind::Other,
        format!("{} request failed (HTTP {})", name, f.status.unwrap_or(0)),
    )
    .with_status(f.status);
    out.retry_after = f.retry_after;
    out
}

fn request<'a>(url: &'a str, timeout: f64, key: &str) -> Request<'a> {
    let r = Request::new(url, timeout).no_redirects();
    if key.is_empty() {
        r
    } else {
        r.bearer(key)
    }
}

/// Model ids from an OpenAI-style `/models` payload (`data[].id`; `models[]` accepted too).
pub fn parse_models(payload: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for list in ["data", "models"] {
        for m in util::get(payload, list).as_array().into_iter().flatten() {
            let id = match m {
                Value::String(s) => s.as_str(),
                other => util::get_str(other, "id")
                    .or_else(|| util::get_str(other, "name"))
                    .unwrap_or(""),
            };
            if res().model.is_match(id) && !out.iter().any(|x| x == id) {
                out.push(id.to_string());
            }
        }
    }
    out.sort();
    out.truncate(MAX_LISTED_MODELS);
    out
}

/// `GET {base}/models`: proves the URL and key work and lists what the endpoint serves.
pub fn list_models(base_url: &str, key: &str) -> Result<Vec<String>, Failure> {
    let base = clean_base_url(base_url).ok_or_else(|| Failure::value("base URL must be http(s)"))?;
    let url = format!("{}/models", base);
    let payload = request(&url, LIST_TIMEOUT, key)
        .get_json()
        .map_err(|f| upstream_error("Custom API", f))?;
    let models = parse_models(&payload);
    if models.is_empty() {
        return Err(Failure::value(
            "The endpoint answered but listed no models (expected OpenAI-style {\"data\": [{\"id\": ...}]})",
        ));
    }
    Ok(models)
}

/// One tiny completion with `model`: proves the key is accepted (a public `/models` list
/// does not) and the model is served. A 429 still proves the key, so it passes.
pub fn probe(base_url: &str, key: &str, model: &str) -> Result<(), Failure> {
    let base = clean_base_url(base_url).ok_or_else(|| Failure::value("base URL must be http(s)"))?;
    let url = format!("{}/chat/completions", base);
    let body = json!({"model": model, "stream": false, "max_tokens": 16,
                      "messages": [{"role": "user", "content": "Reply with OK."}]});
    match request(&url, LIST_TIMEOUT * 3.0, key).post_json(&body) {
        Ok(_) => Ok(()),
        Err(f) if f.kind == Kind::Http && f.status == Some(429) => Ok(()),
        Err(f) => Err(upstream_error(&format!("Test request to {}", model), f)),
    }
}

/// Buffered Chat Completions round trip through a custom provider.
pub fn complete(cfg: &Value, id: &str, model: &str, body: &Value) -> Result<Value, Failure> {
    let entry = find(cfg, id)
        .filter(enabled)
        .ok_or_else(|| Failure::runtime(format!("custom provider {} is not configured or disabled", id)))?;
    let name = label(&entry);
    let base = clean_base_url(util::str_or(&entry, "base_url", ""))
        .ok_or_else(|| Failure::runtime(format!("{}: invalid base URL", name)))?;
    let mut payload = body.as_object().cloned().unwrap_or_default();
    payload.insert("model".into(), json!(model));
    payload.insert("stream".into(), json!(false));
    payload.remove("stream_options");
    let url = format!("{}/chat/completions", base);
    let key = credentials::custom_key(id);
    let result = request(&url, COMPLETE_TIMEOUT, &key)
        .post_json(&Value::Object(payload))
        .map_err(|f| upstream_error(&name, f))?;
    if !util::get(&result, "choices").as_array().is_some_and(|c| !c.is_empty()) {
        return Err(Failure::new(
            "CustomApiError",
            Kind::Other,
            format!("{} returned no completion choices", name),
        ));
    }
    Ok(result)
}

// ------------------------------------------------------------------ matrix

fn bare(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

fn norm(s: &str) -> String {
    catalog::normalize_model_key(&s.to_lowercase())
}

/// OpenRouter ids that look like `model` (exact, else same name under any vendor).
pub fn suggest_slugs(model: &str, openrouter_ids: &[String]) -> Vec<String> {
    let m = norm(model);
    let exact: Vec<String> = openrouter_ids
        .iter()
        .filter(|id| norm(id) == m)
        .take(3)
        .cloned()
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let mb = norm(bare(&m));
    openrouter_ids
        .iter()
        .filter(|id| norm(bare(id)) == mb)
        .take(3)
        .cloned()
        .collect()
}

/// One matrix row source per enabled custom model: (provider, model, benchmark slugs,
/// explicit blended USD per million tokens).
pub fn matrix_models(cfg: &Value, openrouter_ids: &[String]) -> Vec<(String, String, Vec<String>, Option<f64>)> {
    let mut out = Vec::new();
    for e in entries(cfg).iter().filter(|e| enabled(e)) {
        let id = util::str_or(e, "id", "");
        if !is_custom_id(id) {
            continue;
        }
        for m in util::get(e, "models").as_array().into_iter().flatten() {
            let model = util::str_or(m, "id", "");
            if model.is_empty() {
                continue;
            }
            let explicit: Vec<String> = util::get(m, "benchmark_slugs")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect();
            let mut slugs = if explicit.is_empty() {
                suggest_slugs(model, openrouter_ids)
            } else {
                explicit
            };
            if !slugs.iter().any(|s| s == model) {
                slugs.push(model.to_string());
            }
            let price = match (
                util::num(util::get(m, "input_usd_per_m")),
                util::num(util::get(m, "output_usd_per_m")),
            ) {
                (Some(p), Some(c)) => Some((3.0 * p + c) / 4.0),
                (Some(p), None) => Some(p),
                (None, Some(c)) => Some(c),
                (None, None) => None,
            };
            out.push((id.to_string(), model.to_string(), slugs, price));
        }
    }
    out
}

// ------------------------------------------------------------------ config edits

/// Current target shares, defaults included (what the pool actually uses).
fn shares_of(cfg: &Value) -> Map<String, Value> {
    pool::settings(cfg)
        .target_share
        .into_iter()
        .map(|(k, v)| (k, util::f64v(v)))
        .collect()
}

/// Give `id` share `s` (0..0.9); every other plan keeps its proportion of the rest.
pub fn set_share(shares: &mut Map<String, Value>, id: &str, s: f64) {
    let s = s.clamp(0.0, 0.9);
    let others: f64 = shares
        .iter()
        .filter(|(k, _)| k.as_str() != id)
        .filter_map(|(_, v)| v.as_f64())
        .sum();
    for (k, v) in shares.iter_mut() {
        if k != id {
            let old = v.as_f64().unwrap_or(0.0);
            let new = if others > 0.0 { old * (1.0 - s) / others } else { 0.0 };
            *v = util::f64v(util::round_to(new, 4));
        }
    }
    shares.insert(id.to_string(), util::f64v(util::round_to(s, 4)));
    fix_rounding(shares);
}

/// Drop `id`; the remaining plans are scaled back up to a total of 1.
pub fn remove_share(shares: &mut Map<String, Value>, id: &str) {
    shares.remove(id);
    let total: f64 = shares.values().filter_map(Value::as_f64).sum();
    if total <= 0.0 {
        return;
    }
    for v in shares.values_mut() {
        let old = v.as_f64().unwrap_or(0.0);
        *v = util::f64v(util::round_to(old / total, 4));
    }
    fix_rounding(shares);
}

/// Put the rounding remainder on the largest share so the total is exactly 1.
fn fix_rounding(shares: &mut Map<String, Value>) {
    let total: f64 = shares.values().filter_map(Value::as_f64).sum();
    let diff = 1.0 - total;
    if diff.abs() < 1e-12 || shares.is_empty() {
        return;
    }
    let top = shares
        .iter()
        .max_by(|a, b| {
            a.1.as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&b.1.as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(k, _)| k.clone());
    if let Some(k) = top {
        let v = shares[&k].as_f64().unwrap_or(0.0) + diff;
        shares.insert(k, util::f64v(util::round_to(v, 6)));
    }
}

/// Insert or replace `entry` and put it in the pool with `share` (None: keep the current
/// share, or `DEFAULT_SHARE` for a new provider). Returns the new configuration.
pub fn upsert(cfg: &Value, entry: Value, share: Option<f64>) -> Value {
    let mut cfg = cfg.clone();
    let id = util::str_or(&entry, "id", "").to_string();
    let mut list = entries(&cfg);
    match list.iter().position(|e| util::get_str(e, "id") == Some(id.as_str())) {
        Some(i) => list[i] = entry,
        None => list.push(entry),
    }
    cfg["custom_providers"] = Value::Array(list);
    let mut shares = shares_of(&cfg);
    let current = shares.get(&id).and_then(Value::as_f64);
    let target = share.or(current).unwrap_or(DEFAULT_SHARE);
    set_share(&mut shares, &id, target);
    if !cfg.get("pool").is_some_and(Value::is_object) {
        cfg["pool"] = json!({});
    }
    let mut subs = util::get(util::get(&cfg, "pool"), "subscriptions")
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !subs.iter().any(|s| util::get_str(s, "provider") == Some(id.as_str())) {
        subs.push(json!({"provider": id, "credential": id}));
    }
    cfg["pool"]["subscriptions"] = Value::Array(subs);
    cfg["pool"]["target_share"] = Value::Object(shares);
    cfg
}

/// Remove provider `id` everywhere it is referenced. `Err` when that would leave the
/// subscription route empty.
pub fn remove(cfg: &Value, id: &str) -> Result<Value, String> {
    let mut cfg = cfg.clone();
    let list: Vec<Value> = entries(&cfg)
        .into_iter()
        .filter(|e| util::get_str(e, "id") != Some(id))
        .collect();
    cfg["custom_providers"] = Value::Array(list);
    if let Some(pool) = cfg.get_mut("pool").and_then(Value::as_object_mut) {
        if let Some(subs) = pool.get_mut("subscriptions").and_then(Value::as_array_mut) {
            subs.retain(|s| util::get_str(s, "provider") != Some(id));
        }
    }
    if cfg.pointer("/pool/target_share").is_some_and(Value::is_object) {
        let mut shares = shares_of(&cfg);
        remove_share(&mut shares, id);
        cfg["pool"]["target_share"] = Value::Object(shares);
    }
    if let Some(routes) = cfg.get_mut("routes").and_then(Value::as_object_mut) {
        for (name, route) in routes.iter_mut() {
            if let Some(list) = route.as_array_mut() {
                list.retain(|c| util::get_str(c, "provider") != Some(id));
                if name == "subscription" && list.is_empty() {
                    return Err("this provider is the only subscription route candidate; add another first".into());
                }
            } else if util::get_str(route, "provider") == Some(id) {
                return Err(format!("the {} route uses this provider; change it first", name));
            }
        }
    }
    Ok(cfg)
}

/// Dashboard view: configuration plus non-secret status. The key itself never leaves.
pub fn public_view(cfg: &Value) -> Vec<Value> {
    let shares = shares_of(cfg);
    let pool_subs: Vec<String> = util::get(util::get(cfg, "pool"), "subscriptions")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| util::get_str(s, "provider").map(str::to_string))
        .collect();
    entries(cfg)
        .into_iter()
        .map(|e| {
            let id = util::str_or(&e, "id", "").to_string();
            util::merged(
                &e,
                vec![
                    ("billing", json!(billing(&e))),
                    ("enabled", json!(enabled(&e))),
                    ("key_configured", json!(!credentials::custom_key(&id).is_empty())),
                    ("in_pool", json!(pool_subs.contains(&id))),
                    ("target_share", shares.get(&id).cloned().unwrap_or(json!(0.0))),
                ],
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn provider(id: &str) -> Value {
        json!({"id": id, "label": "Groq", "base_url": "https://api.groq.com/openai/v1",
               "billing": "per_token", "models": [{"id": "llama-3.3-70b-versatile"}]})
    }

    #[test]
    fn ids_and_slugs() {
        assert!(is_custom_id("custom-groq"));
        assert!(is_custom_id("custom-local-vllm2"));
        assert!(!is_custom_id("custom-"));
        assert!(!is_custom_id("custom-Groq"));
        assert!(!is_custom_id("custom--x-"));
        assert!(!is_custom_id("openrouter"));
        assert_eq!(slugify("Groq Cloud!").as_deref(), Some("custom-groq-cloud"));
        assert_eq!(slugify("  vLLM @ home ").as_deref(), Some("custom-vllm-home"));
        assert_eq!(slugify("!!!"), None);
    }

    #[test]
    fn base_urls() {
        assert_eq!(clean_base_url("https://api.x.ai/v1/").as_deref(), Some("https://api.x.ai/v1"));
        assert_eq!(clean_base_url("http://192.168.1.5:8000/v1").as_deref(), Some("http://192.168.1.5:8000/v1"));
        assert!(clean_base_url("ftp://x").is_none());
        assert!(clean_base_url("https://user:pw@x.com/v1").is_none());
        assert!(clean_base_url("https://x.com/v1?key=1").is_none());
        assert!(clean_base_url("https://").is_none());
    }

    #[test]
    fn validation() {
        assert!(validate(&json!([provider("custom-groq")])).is_ok());
        assert!(validate(&json!([provider("custom-groq"), provider("custom-groq")])).is_err());
        assert!(validate(&json!([provider("groq")])).is_err());
        let mut p = provider("custom-a");
        p["models"] = json!([]);
        assert!(validate(&json!([p])).is_err());
        let mut p = provider("custom-a");
        p["api_key"] = json!("sk-should-not-be-here");
        assert!(validate(&json!([p])).unwrap_err().contains("unknown"));
        let mut p = provider("custom-a");
        p["models"] = json!([{"id": "m", "input_usd_per_m": -1}]);
        assert!(validate(&json!([p])).is_err());
        let mut p = provider("custom-a");
        p["models"] = json!([{"id": "m", "benchmark_slugs": ["meta-llama/llama-3.3-70b-instruct"],
                              "input_usd_per_m": 0.59, "output_usd_per_m": 0.79}]);
        assert!(validate(&json!([p])).is_ok());
    }

    #[test]
    fn model_list_parsing() {
        let p = json!({"data": [{"id": "b"}, {"id": "a"}, {"id": "a"}, {"id": "bad id"}]});
        assert_eq!(parse_models(&p), vec!["a", "b"]);
        assert_eq!(parse_models(&json!({"models": [{"name": "llama3:8b"}]})), vec!["llama3:8b"]);
        assert!(parse_models(&json!({"object": "list"})).is_empty());
    }

    #[test]
    fn slug_suggestions() {
        let or: Vec<String> = ["meta-llama/llama-3.3-70b-instruct", "qwen/qwen3.8-max", "openai/gpt-6.2-sol"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(suggest_slugs("qwen/qwen3.8-max", &or), vec!["qwen/qwen3.8-max"]);
        assert_eq!(suggest_slugs("Qwen3.8-Max", &or), vec!["qwen/qwen3.8-max"]);
        assert_eq!(suggest_slugs("llama-3.3-70b-instruct", &or), vec!["meta-llama/llama-3.3-70b-instruct"]);
        assert!(suggest_slugs("llama-3.3-70b-versatile", &or).is_empty());
    }

    #[test]
    fn matrix_models_use_explicit_slugs_and_prices() {
        let mut p = provider("custom-groq");
        p["models"] = json!([
            {"id": "llama-3.3-70b-instruct"},
            {"id": "fast", "benchmark_slugs": ["qwen/qwen3.8-flash"], "input_usd_per_m": 1.0, "output_usd_per_m": 5.0}
        ]);
        let mut off = provider("custom-off");
        off["enabled"] = json!(false);
        let cfg = json!({"custom_providers": [p, off]});
        let or = vec!["meta-llama/llama-3.3-70b-instruct".to_string()];
        let rows = matrix_models(&cfg, &or);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].2, vec!["meta-llama/llama-3.3-70b-instruct", "llama-3.3-70b-instruct"]);
        assert_eq!(rows[0].3, None);
        assert_eq!(rows[1].2, vec!["qwen/qwen3.8-flash", "fast"]);
        assert_eq!(rows[1].3, Some(2.0));
    }

    fn total(m: &Map<String, Value>) -> f64 {
        m.values().filter_map(Value::as_f64).sum()
    }

    #[test]
    fn shares_rebalance_to_one() {
        let mut s: Map<String, Value> = serde_json::from_value(
            json!({"openai-codex": 0.28, "anthropic": 0.22, "opencode-go": 0.5}),
        )
        .unwrap();
        set_share(&mut s, "custom-groq", 0.2);
        assert!((total(&s) - 1.0).abs() < 1e-9);
        assert_eq!(s["custom-groq"], json!(0.2));
        assert!((s["opencode-go"].as_f64().unwrap() - 0.4).abs() < 1e-3);
        remove_share(&mut s, "custom-groq");
        assert!((total(&s) - 1.0).abs() < 1e-9);
        assert!((s["opencode-go"].as_f64().unwrap() - 0.5).abs() < 1e-3);
    }

    #[test]
    fn upsert_and_remove_keep_config_valid() {
        let base = json!({
            "routes": {"subscription": [{"provider": "opencode-go", "model": "glm"}],
                       "budget": {"provider": "openrouter", "model": "a/b"},
                       "premium": {"provider": "openrouter", "model": "a/c"}},
            "decision_model": "x/y",
            "pool": {"subscriptions": [{"provider": "opencode-go", "credential": "opencode-go"}],
                     "target_share": {"opencode-go": 1.0}}
        });
        let cfg = upsert(&base, provider("custom-groq"), None);
        assert_eq!(cfg["pool"]["target_share"]["custom-groq"], json!(DEFAULT_SHARE));
        assert_eq!(cfg["pool"]["subscriptions"].as_array().unwrap().len(), 2);
        crate::validate::validate(&cfg).expect("valid after upsert");
        // Editing keeps the chosen share unless a new one is given.
        let mut edited = provider("custom-groq");
        edited["label"] = json!("Groq EU");
        let cfg = upsert(&cfg, edited, None);
        assert_eq!(cfg["pool"]["target_share"]["custom-groq"], json!(DEFAULT_SHARE));
        assert_eq!(cfg["custom_providers"].as_array().unwrap().len(), 1);
        let mut cfg = upsert(&cfg, provider("custom-groq"), Some(0.3));
        assert_eq!(cfg["pool"]["target_share"]["custom-groq"], json!(0.3));
        cfg["routes"]["subscription"]
            .as_array_mut()
            .unwrap()
            .push(json!({"provider": "custom-groq", "model": "llama-3.3-70b-versatile"}));
        crate::validate::validate(&cfg).expect("custom route candidate is valid");
        let out = remove(&cfg, "custom-groq").unwrap();
        assert!(out["custom_providers"].as_array().unwrap().is_empty());
        assert_eq!(out["pool"]["target_share"], json!({"opencode-go": 1.0}));
        assert_eq!(out["routes"]["subscription"].as_array().unwrap().len(), 1);
        crate::validate::validate(&out).expect("valid after remove");
        // A route that would be left empty blocks the removal.
        let mut only = cfg.clone();
        only["routes"]["subscription"] = json!([{"provider": "custom-groq", "model": "m"}]);
        assert!(remove(&only, "custom-groq").is_err());
    }

    #[test]
    fn unknown_custom_ids_are_rejected_by_validation() {
        let cfg = json!({
            "routes": {"subscription": [{"provider": "custom-ghost", "model": "m"}],
                       "budget": {"provider": "openrouter", "model": "a/b"},
                       "premium": {"provider": "openrouter", "model": "a/c"}},
            "decision_model": "x/y"
        });
        assert!(crate::validate::validate(&cfg).is_err());
    }

    /// One-shot HTTP server: answers every request with `body`, records request heads.
    fn serve(status: &str, body: &'static str, hits: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let status = status.to_string();
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..hits {
                let (mut s, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.to_lowercase().starts_with("content-length:") {
                        len = line[15..].trim().parse().unwrap_or(0);
                    }
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                let mut buf = vec![0u8; len];
                reader.read_exact(&mut buf).unwrap();
                head.push_str(&String::from_utf8_lossy(&buf));
                seen.push(head);
                let resp = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                s.write_all(resp.as_bytes()).unwrap();
            }
            seen
        });
        (url, handle)
    }

    #[test]
    fn probe_rejects_bad_keys_but_accepts_rate_limits() {
        let (url, h) = serve("401 Unauthorized", r#"{"error":{"message":"bad key sk-x"}}"#, 1);
        let e = probe(&url, "sk-wrong", "m").unwrap_err();
        let seen = h.join().unwrap();
        assert_eq!(e.status, Some(401));
        assert!(e.message.contains("Test request to m") && !e.message.contains("sk-x"));
        assert!(seen[0].starts_with("POST /v1/chat/completions"));
        assert!(seen[0].to_lowercase().contains("authorization: bearer sk-wrong"));
        assert!(seen[0].contains("\"max_tokens\":16"));
        let (url, h) = serve("429 Too Many Requests", "{}", 1);
        assert!(probe(&url, "k", "m").is_ok());
        h.join().unwrap();
    }

    #[test]
    fn lists_models_without_a_key() {
        let (url, h) = serve("200 OK", r#"{"data":[{"id":"m2"},{"id":"m1"}]}"#, 1);
        assert_eq!(list_models(&url, "").unwrap(), vec!["m1", "m2"]);
        let seen = h.join().unwrap();
        assert!(seen[0].starts_with("GET /v1/models"));
        assert!(!seen[0].to_lowercase().contains("authorization"));
    }

    #[test]
    fn completes_and_hides_upstream_errors() {
        let (url, h) = serve(
            "200 OK",
            r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#,
            1,
        );
        let mut p = provider("custom-mock");
        p["base_url"] = json!(url);
        let cfg = json!({"custom_providers": [p]});
        let body = json!({"messages": [{"role": "user", "content": "hello"}], "stream": true,
                          "stream_options": {"include_usage": true}});
        let out = complete(&cfg, "custom-mock", "llama-3.3-70b-versatile", &body).unwrap();
        assert_eq!(out["choices"][0]["message"]["content"], "hi");
        let seen = h.join().unwrap();
        assert!(seen[0].starts_with("POST /v1/chat/completions"));
        assert!(seen[0].contains("\"model\":\"llama-3.3-70b-versatile\""));
        assert!(seen[0].contains("\"stream\":false"));
        assert!(!seen[0].contains("stream_options"));

        let (url, h) = serve("429 Too Many Requests", r#"{"error":{"message":"key sk-secret over quota"}}"#, 1);
        let mut p = provider("custom-mock");
        p["base_url"] = json!(url);
        let cfg = json!({"custom_providers": [p]});
        let e = complete(&cfg, "custom-mock", "m", &body).unwrap_err();
        h.join().unwrap();
        assert_eq!(e.status, Some(429));
        assert!(!e.message.contains("sk-secret"));

        let mut off = provider("custom-off");
        off["enabled"] = json!(false);
        assert!(complete(&json!({"custom_providers": [off]}), "custom-off", "m", &body).is_err());
    }
}

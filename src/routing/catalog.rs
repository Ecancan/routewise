//! Live account catalogs and task-matched OpenRouter benchmark shortlists.

use crate::upstream::http::{Failure, Request};
use crate::{
    upstream::codex,
    access::credentials,
    {debug, util},
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const TTL: f64 = 3600.0;
const LOG: &str = "routewise.catalog";

/// Official benchmark endpoints are not equivalent: scores only rank within one workload.
pub const BENCHMARKS: &[(&str, &str, &str)] = &[
    (
        "coding",
        "source=design-arena&task_type=coding&arena=models&category=codecategories",
        "elo",
    ),
    (
        "agentic",
        "source=openrouter&benchmark_type=tau_bench_verified_airline",
        "accuracy",
    ),
    (
        "science",
        "source=openrouter&benchmark_type=gpqa_diamond",
        "accuracy",
    ),
    (
        "engineering",
        "source=artificial-analysis&task_type=engineering",
        "engineering_index",
    ),
    (
        "multilingual",
        "source=artificial-analysis&task_type=multilingual",
        "multilingual_index",
    ),
    (
        "finance",
        "source=artificial-analysis&task_type=finance-and-accounting",
        "finance_and_accounting_index",
    ),
    (
        "legal",
        "source=artificial-analysis&task_type=legal",
        "legal_index",
    ),
    (
        "medical",
        "source=artificial-analysis&task_type=healthcare-and-medical",
        "healthcare_and_medical_index",
    ),
    (
        "general",
        "source=artificial-analysis&task_type=intelligence",
        "intelligence_index",
    ),
];

/// (query, metric) for a workload, `general` for anything unknown.
pub fn benchmark(workload: &str) -> (&'static str, &'static str) {
    let row = BENCHMARKS
        .iter()
        .find(|(w, _, _)| *w == workload)
        .unwrap_or(&BENCHMARKS[BENCHMARKS.len() - 1]);
    (row.1, row.2)
}

fn cache() -> &'static Mutex<HashMap<String, (Instant, Value)>> {
    static C: OnceLock<Mutex<HashMap<String, (Instant, Value)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn clear_cache() {
    if let Ok(mut c) = cache().lock() {
        c.clear();
    }
}

pub fn fetch(url: &str, key: &str) -> Result<Value, Failure> {
    Request::new(url, 12.0).bearer(key).get_json()
}

pub fn cached(url: &str, key: &str) -> Result<Value, Failure> {
    if let Ok(c) = cache().lock() {
        if let Some((at, v)) = c.get(url) {
            if at.elapsed().as_secs_f64() < TTL {
                return Ok(v.clone());
            }
        }
    }
    let payload = fetch(url, key)?;
    if let Ok(mut c) = cache().lock() {
        c.insert(url.to_string(), (Instant::now(), payload.clone()));
    }
    Ok(payload)
}

/// Account-scoped live Codex model descriptions; a configured fallback otherwise.
pub fn codex_models(fallback: &str) -> Map<String, Value> {
    let key = "codex:standalone";
    if let Ok(c) = cache().lock() {
        if let Some((at, v)) = c.get(key) {
            if at.elapsed().as_secs_f64() < TTL {
                if let Some(m) = v.as_object() {
                    return m.clone();
                }
            }
        }
    }
    match codex::fetch_catalog(fallback) {
        Ok(models) => {
            if let Ok(mut c) = cache().lock() {
                c.insert(key.into(), (Instant::now(), Value::Object(models.clone())));
            }
            models
        }
        Err(e) => {
            debug!(LOG, "Standalone Codex catalog unavailable: {}", e);
            let mut m = Map::new();
            m.insert(
                fallback.into(),
                json!({"description": "Standalone mode: Hermes not available"}),
            );
            m
        }
    }
}

fn price_value(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// (input, output) USD per million tokens; infinite when unknown.
pub fn price(model: &Value) -> (f64, f64) {
    let pricing = util::get(model, "pricing");
    match (
        pricing.get("prompt").and_then(price_value),
        pricing.get("completion").and_then(price_value),
    ) {
        (Some(p), Some(c)) => (p * 1_000_000.0, c * 1_000_000.0),
        _ => (f64::INFINITY, f64::INFINITY),
    }
}

fn has(list: &Value, item: &str) -> bool {
    list.as_array()
        .map(|a| a.iter().any(|v| v.as_str() == Some(item)))
        .unwrap_or(false)
}

pub(crate) fn accepts_images(model: &Value) -> bool {
    has(&model["architecture"]["input_modalities"], "image")
}

fn with_vision(model: &Value) -> Value {
    let mut row = model.clone();
    row["vision"] = json!(accepts_images(model));
    row
}

fn ctx_len(model: &Value) -> f64 {
    util::num(util::get(model, "context_length")).unwrap_or(0.0)
}

/// Only explicitly zero-priced text models; hourly revalidation of promotions.
pub fn free_models(
    key: &str,
    tools_required: bool,
    minimum_context: f64,
) -> Result<Vec<Value>, Failure> {
    let base = credentials::base_url(credentials::Api::OpenRouter);
    let catalog = cached(&format!("{base}/models"), key)?;
    let models = catalog
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("KeyError", crate::upstream::http::Kind::Other, "'data'"))?;
    let mut eligible = Vec::new();
    for model in models {
        let name = util::str_or(model, "id", "");
        if name.is_empty()
            || name.starts_with("openrouter/")
            || util::str_or(model, "name", "").starts_with("Router:")
        {
            continue;
        }
        let pricing = util::get(model, "pricing")
            .as_object()
            .cloned()
            .unwrap_or_default();
        let costs: Option<Vec<f64>> = pricing.values().map(price_value).collect();
        let Some(costs) = costs else { continue };
        if price(model) != (0.0, 0.0) || costs.is_empty() || costs.iter().any(|c| *c != 0.0) {
            continue;
        }
        if !has(
            util::get(util::get(model, "architecture"), "output_modalities"),
            "text",
        ) {
            continue;
        }
        if tools_required && !has(util::get(model, "supported_parameters"), "tools") {
            continue;
        }
        if ctx_len(model) < minimum_context {
            continue;
        }
        eligible.push(with_vision(model));
    }
    Ok(eligible)
}

/// One key for every spelling of a model across catalogs and benchmarks.
pub fn normalize_model_key(model_id: &str) -> String {
    let mut key = model_id.trim();
    if let Some(rest) = key.strip_prefix('~') {
        key = rest;
    }
    if let Some(rest) = key.strip_suffix(":free") {
        key = rest;
    }
    strip_date(key)
}

/// Remove a trailing `-YYYYMMDD`.
pub fn strip_date(slug: &str) -> String {
    let b = slug.as_bytes();
    if b.len() >= 9 {
        let tail = &b[b.len() - 9..];
        if tail[0] == b'-' && tail[1..].iter().all(u8::is_ascii_digit) {
            return slug[..slug.len() - 9].to_string();
        }
    }
    slug.to_string()
}

pub fn index_scores_by_key(scores: &HashMap<String, f64>) -> HashMap<String, f64> {
    let mut out: HashMap<String, f64> = HashMap::new();
    for (slug, score) in scores {
        let key = normalize_model_key(slug);
        if !key.is_empty() {
            let e = out.entry(key).or_insert(f64::NEG_INFINITY);
            *e = e.max(*score);
        }
    }
    out
}

pub fn score_for_model(indexed: &HashMap<String, f64>, model_id: &str) -> Option<f64> {
    indexed.get(&normalize_model_key(model_id)).copied()
}

pub fn catalog_score(indexed: &HashMap<String, f64>, model: &Value) -> Option<f64> {
    score_for_model(indexed, util::str_or(model, "id", ""))
}

pub fn benchmark_scores(key: &str, workload: &str) -> (HashMap<String, f64>, String) {
    if key.is_empty() {
        return (HashMap::new(), String::new());
    }
    let (query, metric) = benchmark(workload);
    let base = credentials::base_url(credentials::Api::OpenRouter);
    let mut scores: HashMap<String, f64> = HashMap::new();
    if let Ok(payload) = cached(
        &format!("{base}/benchmarks?{query}"),
        key,
    ) {
        for entry in util::get(&payload, "data").as_array().into_iter().flatten() {
            let score = util::num(util::get(entry, metric));
            let slug = util::str_or(entry, "model_permaslug", "");
            if let (Some(score), false) = (score, slug.is_empty()) {
                let e = scores.entry(slug.to_string()).or_insert(f64::NEG_INFINITY);
                *e = e.max(score);
            }
        }
    }
    (scores, metric.to_string())
}

fn policy_num(policy: &Value, key: &str, default: f64) -> f64 {
    util::num(util::get(policy, key)).unwrap_or(default)
}

/// Quality a model may give up in budget mode: candidates within this distance
/// of the best benchmark score compete on price, cheapest first.
pub const BUDGET_QUALITY_FLOOR: f64 = 0.25;

/// Indices of the models that clear the budget quality floor, cheapest first
/// (input + output price per million), benchmark score breaking ties.
pub fn cheap_order(eligible: &[Value], score: impl Fn(&Value) -> Option<f64>) -> Vec<usize> {
    let top = eligible
        .iter()
        .filter_map(&score)
        .fold(f64::NEG_INFINITY, f64::max);
    let mut ranked: Vec<usize> = (0..eligible.len())
        .filter(|i| score(&eligible[*i]).is_some_and(|q| q >= top - BUDGET_QUALITY_FLOOR))
        .collect();
    let blended = |i: usize| {
        let (p, c) = price(&eligible[i]);
        p + c
    };
    ranked.sort_by(|a, b| {
        blended(*a)
            .partial_cmp(&blended(*b))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                score(&eligible[*b])
                    .partial_cmp(&score(&eligible[*a]))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    ranked
}

/// Filter the whole account catalog, then shortlist via relevant real scores.
/// `prefer_cheap` (Budget route toggle) orders the shortlist by cheapest model
/// that still clears the quality floor instead of by benchmark score.
pub fn openrouter_models(
    key: &str,
    workload: &str,
    policy: &Value,
    fallback: &str,
    tools_required: bool,
    prefer_cheap: bool,
) -> Result<(Vec<Value>, HashMap<String, f64>), Failure> {
    if key.is_empty() {
        return Ok((Vec::new(), HashMap::new()));
    }
    let base = credentials::base_url(credentials::Api::OpenRouter);
    let catalog = cached(&format!("{base}/models/user"), key)?;
    let rows = catalog
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("KeyError", crate::upstream::http::Kind::Other, "'data'"))?;
    let mut eligible = Vec::new();
    for model in rows {
        let name = util::str_or(model, "id", "");
        if name.is_empty() || util::str_or(model, "name", "").starts_with("Router:") {
            continue;
        }
        if name.ends_with(":free") && !util::truthy(util::get(policy, "allow_free")) {
            continue;
        }
        if !has(
            util::get(util::get(model, "architecture"), "output_modalities"),
            "text",
        ) {
            continue;
        }
        if tools_required && !has(util::get(model, "supported_parameters"), "tools") {
            continue;
        }
        if ctx_len(model) < policy_num(policy, "minimum_context", 100000.0) {
            continue;
        }
        let (p, c) = price(model);
        if p < 0.0 || c < 0.0 {
            continue;
        }
        if p > policy_num(policy, "max_input_usd_per_million", 1.0)
            || c > policy_num(policy, "max_output_usd_per_million", 4.0)
        {
            continue;
        }
        eligible.push(with_vision(model));
    }
    let (scores, _) = benchmark_scores(key, workload);
    let by_key = index_scores_by_key(&scores);
    let mut ranked: Vec<&Value> = if prefer_cheap {
        cheap_order(&eligible, |m| catalog_score(&by_key, m))
            .into_iter()
            .map(|i| &eligible[i])
            .collect()
    } else {
        let mut by_score: Vec<&Value> = eligible
            .iter()
            .filter(|m| catalog_score(&by_key, m).is_some())
            .collect();
        by_score.sort_by(|a, b| {
            catalog_score(&by_key, b)
                .partial_cmp(&catalog_score(&by_key, a))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        by_score
    };
    ranked.truncate(6);
    let mut cheap: Vec<&Value> = eligible.iter().collect();
    cheap.sort_by(|a, b| {
        let (pa, ca) = price(a);
        let (pb, cb) = price(b);
        (pa + ca)
            .partial_cmp(&(pb + cb))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    cheap.truncate(3);
    let mut new: Vec<&Value> = eligible.iter().collect();
    new.sort_by(|a, b| {
        let ca = util::num(util::get(a, "created")).unwrap_or(0.0);
        let cb = util::num(util::get(b, "created")).unwrap_or(0.0);
        cb.partial_cmp(&ca).unwrap_or(std::cmp::Ordering::Equal)
    });
    new.truncate(2);
    let preferred: Vec<&Value> = eligible
        .iter()
        .filter(|m| util::str_or(m, "id", "") == fallback)
        .collect();
    // `{m["id"]: m for m in [...]}.values()`: first position wins, last value wins.
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, Value> = HashMap::new();
    for m in ranked.into_iter().chain(cheap).chain(new).chain(preferred) {
        let id = util::str_or(m, "id", "").to_string();
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(id, m.clone());
    }
    let out = order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect();
    Ok((out, scores))
}

type CreditCache = (f64, Option<Value>, String);
fn credit_cache() -> &'static Mutex<CreditCache> {
    static C: OnceLock<Mutex<CreditCache>> = OnceLock::new();
    C.get_or_init(|| Mutex::new((0.0, None, String::new())))
}

/// OpenRouter account credit + key spend as limit entries (read-only, fail-open).
pub fn openrouter_limits(key: &str, ttl: f64) -> Option<Value> {
    if key.is_empty() {
        return None;
    }
    let now = util::now();
    let fingerprint = util::sha256_hex(key.as_bytes());
    if let Ok(c) = credit_cache().lock() {
        if c.2 == fingerprint && c.1.is_some() && now - c.0 < ttl {
            return c.1.clone();
        }
    }
    let get = |path: &str| -> Result<Value, Failure> {
        let url = format!("{}/{}", crate::access::credentials::base_url(crate::access::credentials::Api::OpenRouter), path);
        let v = Request::new(&url, 10.0).bearer(key).no_redirects().get_json()?;
        Ok(match v.get("data") {
            Some(d) if util::truthy(d) => d.clone(),
            _ => json!({}),
        })
    };
    let mut entries: Vec<Value> = Vec::new();
    match get("credits") {
        Ok(credits) => {
            let total = price_value(util::get(&credits, "total_credits")).unwrap_or(0.0);
            let used = price_value(util::get(&credits, "total_usage")).unwrap_or(0.0);
            if total > 0.0 {
                entries.push(json!({
                    "label": "Credits",
                    "used_percent": util::round_to(used / total * 100.0, 1),
                    "balance_usd": util::round_to(total - used, 4),
                    "total_usd": util::round_to(total, 4),
                }));
            }
        }
        Err(e) => debug!(LOG, "openrouter credits unavailable: {}", e.type_name),
    }
    match get("key") {
        Ok(info) => {
            if let Some(limit) = util::num(util::get(&info, "limit")).filter(|l| *l > 0.0) {
                let usage = util::num(util::get(&info, "usage")).unwrap_or(0.0);
                entries.push(json!({
                    "label": "Key limit",
                    "used_percent": util::round_to(usage / limit * 100.0, 1),
                    "balance_usd": util::get(&info, "limit_remaining"),
                    "reset_at": util::get(&info, "limit_reset"),
                }));
            }
            let free = util::get(&info, "free_model_daily_requests");
            if let Some(limit) = util::num(util::get(free, "limit")).filter(|l| *l > 0.0) {
                let used = util::get(free, "used").clone();
                let used_n = util::num(&used).unwrap_or(0.0);
                let used_s = if used.is_null() {
                    "0".to_string()
                } else {
                    used.to_string()
                };
                entries.push(json!({
                    "label": "Free models (daily)",
                    "used_percent": util::round_to(used_n / limit * 100.0, 1),
                    "detail": format!("{}/{}", used_s, util::get(free, "limit")),
                }));
            }
            entries.push(json!({"label": "Key spend", "spend_usd": {
                "day": util::get(&info, "usage_daily"),
                "week": util::get(&info, "usage_weekly"),
                "month": util::get(&info, "usage_monthly"),
            }}));
        }
        Err(e) => debug!(LOG, "openrouter key info unavailable: {}", e.type_name),
    }
    let data = if entries.is_empty() {
        None
    } else {
        Some(Value::Array(entries))
    };
    if let Ok(mut c) = credit_cache().lock() {
        *c = (now, data.clone(), fingerprint);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_requires_image_input() {
        for (architecture, expected) in [
            (json!({"input_modalities":["text","image"]}), true),
            (json!({"input_modalities":["text"],"output_modalities":["image"]}), false),
            (json!({"input_modalities":"image"}), false),
            (Value::Null, false),
        ] {
            let row = with_vision(&json!({"id":"vision:free", "architecture":architecture}));
            assert_eq!(row["vision"], expected);
        }
    }

    #[test]
    fn normalizes_model_keys() {
        assert_eq!(normalize_model_key("~vendor/x:free"), "vendor/x");
        assert_eq!(normalize_model_key("vendor/x-20261015"), "vendor/x");
        assert_eq!(normalize_model_key("vendor/x-2026"), "vendor/x-2026");
    }

    #[test]
    fn price_parses_strings() {
        let m = json!({"pricing": {"prompt": "0.000001", "completion": "0.000002"}});
        let (p, c) = price(&m);
        assert!((p - 1.0).abs() < 1e-9 && (c - 2.0).abs() < 1e-9);
        assert_eq!(price(&json!({})).0, f64::INFINITY);
    }

    #[test]
    fn cheap_order_prefers_lowest_price_above_the_quality_floor() {
        let rows = vec![
            json!({"id": "best", "pricing": {"prompt": "0.000010", "completion": "0.000030"}}),
            json!({"id": "good-cheap", "pricing": {"prompt": "0.000001", "completion": "0.000002"}}),
            json!({"id": "cheap-weak", "pricing": {"prompt": "0.0000001", "completion": "0.0000001"}}),
        ];
        let score = |m: &Value| match m["id"].as_str() {
            Some("best") => Some(0.95),
            Some("good-cheap") => Some(0.75),
            _ => Some(0.30),
        };
        // good-cheap is within the 0.25 floor of best and cheaper than it;
        // cheap-weak is below the floor and never wins.
        let order = cheap_order(&rows, score);
        let ids: Vec<&str> = order.iter().map(|i| rows[*i]["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["good-cheap", "best"]);
    }
}

//! routes.json validation (port of `management.validate`). Errors are `ValueError`-style
//! messages identical to the Python service, so the dashboard shows the same text.

use crate::util;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

pub const ROUTED_PROVIDERS: [&str; 8] = [
    "openrouter",
    "openai-codex",
    "anthropic",
    "opencode-console",
    "opencode-go",
    "claude-code",
    "openai-api",
    "anthropic-api",
];
pub const MAX_ALLOWED_HOSTS: usize = 20;
const WORKER_PERMISSION_MODES: [&str; 4] = ["default", "acceptEdits", "plan", "bypassPermissions"];
const WORKER_DIFFICULTIES: [&str; 3] = ["simple", "medium", "hard"];

struct Res {
    model: Regex,
    credential: Regex,
    hostname: fancy_regex::Regex,
    matrix: Regex,
    path: Regex,
    tool: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        model: Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/+\-]{0,199}$").expect("regex"),
        credential: Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._\-]{0,99}$").expect("regex"),
        hostname: fancy_regex::Regex::new(
            r"^(?=.{1,253}\z)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]([a-z0-9-]{0,61}[a-z0-9])?\z",
        )
        .expect("regex"),
        matrix: Regex::new(r"^[A-Za-z0-9._/-]{1,200}$").expect("regex"),
        path: Regex::new(r"^[~/][A-Za-z0-9._/ -]{0,255}$").expect("regex"),
        tool: Regex::new(r"^[A-Za-z][A-Za-z0-9_]{0,63}(\([^()\n]{1,120}\))?$").expect("regex"),
    })
}

pub fn hostname_ok(name: &str) -> bool {
    res().hostname.is_match(name).unwrap_or(false)
}

type R = Result<(), String>;

fn err<T>(m: impl Into<String>) -> Result<T, String> {
    Err(m.into())
}

fn model_ok(v: &Value) -> bool {
    v.as_str().map(|s| res().model.is_match(s)).unwrap_or(false)
}

fn is_claude(model: &str) -> bool {
    model.to_lowercase().contains("claude")
}

fn is_gpt(model: &str) -> bool {
    let low = model.to_lowercase();
    let bare = low.split_once('/').map(|(_, b)| b).unwrap_or(&low);
    bare.starts_with("gpt-")
        || bare.starts_with("gpt ")
        || low.contains("/gpt-")
        || low.contains("chatgpt")
}

/// A built-in routed provider, or a custom provider defined in this configuration.
fn routed(cfg: &Value, provider: &str) -> bool {
    ROUTED_PROVIDERS.contains(&provider) || crate::upstream::custom::known(cfg, provider)
}

fn check_family(provider: &str, model: &str) -> R {
    // Custom gateways may legitimately serve any vendor's models.
    if crate::upstream::custom::is_custom_id(provider) {
        return Ok(());
    }
    if !matches!(provider, "anthropic" | "claude-code" | "anthropic-api") && is_claude(model) {
        return err(format!("Claude models must use anthropic: {}", model));
    }
    if !matches!(provider, "openai-codex" | "openai-api") && is_gpt(model) {
        return err(format!("GPT models must use openai-codex: {}", model));
    }
    Ok(())
}

/// A real JSON number (Python: `type(value) in (int, float)`, booleans excluded).
fn number(v: &Value, name: &str, low: f64, high: Option<f64>, integer: bool) -> R {
    let ok = match v {
        Value::Number(n) => {
            if integer && !(n.is_i64() || n.is_u64()) {
                false
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                f.is_finite() && f >= low && high.map(|h| f <= h).unwrap_or(true)
            }
        }
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        err(format!("invalid {}", name))
    }
}

fn keys(v: &Value) -> Vec<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn unknown(v: &Value, known: &[&str]) -> Vec<String> {
    let mut extra: Vec<String> = keys(v)
        .into_iter()
        .filter(|k| !known.contains(&k.as_str()))
        .collect();
    extra.sort();
    extra
}

pub fn context_compaction(value: &Value) -> R {
    let Some(settings) = value.as_object() else {
        return err("context_compaction must be an object");
    };
    if settings.get("enabled").is_some_and(|v| !v.is_boolean()) {
        return err("Auto Compress enabled must be a boolean");
    }
    if settings.get("threshold").is_some_and(|v| {
        !v.as_f64().is_some_and(|n| n > 0.05 && n < 1.0)
    }) {
        return err("Auto Compress threshold must be greater than 5% and less than 100%");
    }
    Ok(())
}

/// Quick actions choose an `auto-*` profile whose active pool serves one-step
/// requests. An absent key keeps the default policy (enabled, `auto-quick`).
pub fn quick_action(value: &Value) -> R {
    let Some(settings) = value.as_object() else {
        return err("quick_action must be an object");
    };
    if settings.get("enabled").is_some_and(|v| !v.is_boolean()) {
        return err("Quick actions enabled must be a boolean");
    }
    if let Some(profile) = settings.get("profile") {
        let ok = profile.as_str().is_some_and(|id| {
            id.strip_prefix("auto-").is_some_and(|name| {
                !name.is_empty()
                    && id.len() <= 64
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            })
        });
        if !ok {
            return err("Quick actions profile must be an auto-* profile ID");
        }
    }
    Ok(())
}

pub fn validate(cfg: &Value) -> R {
    if let Some(settings) = cfg.get("context_compaction") {
        context_compaction(settings)?;
    }
    if let Some(settings) = cfg.get("quick_action") {
        quick_action(settings)?;
    }
    crate::api::orchestration_control::validate_config(cfg).map_err(str::to_owned)?;
    let Some(routes) = cfg
        .get("routes")
        .and_then(Value::as_object)
        .filter(|_| cfg.is_object())
    else {
        return err("routes must be an object");
    };
    if !routes.contains_key("subscription") {
        return err("subscription route is required");
    }
    if !model_ok(util::get(cfg, "decision_model")) {
        return err("invalid decision model");
    }
    if let Some(list) = cfg.get("custom_providers") {
        crate::upstream::custom::validate(list)?;
    }
    for (name, route) in routes {
        if !["subscription", "budget", "premium"].contains(&name.as_str()) {
            return err(format!("unsupported route {}", name));
        }
        let candidates: Vec<&Value> = match route {
            Value::Array(a) => a.iter().collect(),
            other => vec![other],
        };
        if name == "subscription" && candidates.is_empty() {
            return err("subscription route needs at least one candidate");
        }
        for c in candidates {
            let provider = util::get_str(c, "provider").unwrap_or("");
            if !c.is_object() || !routed(cfg, provider) {
                return err(format!("unsupported provider in route {}", name));
            }
            if !model_ok(util::get(c, "model")) {
                return err(format!("invalid model for {}", name));
            }
            let model = util::str_or(c, "model", "");
            check_family(provider, model)?;
            if provider == "openrouter" && !model.contains('/') {
                return err("OpenRouter requires vendor/model");
            }
            if let Some(cred) = c.get("credential") {
                if !cred
                    .as_str()
                    .map(|s| res().credential.is_match(s))
                    .unwrap_or(false)
                {
                    return err(format!("invalid credential name for {}", name));
                }
            }
        }
    }
    if let Some(backends) = cfg.get("decision_backends") {
        let Some(list) = backends.as_array().filter(|l| !l.is_empty()) else {
            return err("decision_backends must be a non-empty list");
        };
        for b in list {
            let provider = util::get_str(b, "provider").unwrap_or("");
            if !b.is_object() || !ROUTED_PROVIDERS.contains(&provider) {
                return err("unsupported provider in decision_backends");
            }
            if !model_ok(util::get(b, "model")) {
                return err("invalid model in decision_backends");
            }
            check_family(provider, util::str_or(b, "model", ""))?;
        }
    }
    if let Some(hosts) = cfg.get("allowed_hosts") {
        let Some(list) = hosts.as_array().filter(|l| l.len() <= MAX_ALLOWED_HOSTS) else {
            return err(format!(
                "allowed_hosts must be a list of at most {} DNS names",
                MAX_ALLOWED_HOSTS
            ));
        };
        let mut seen = HashSet::new();
        for h in list {
            let ok = h
                .as_str()
                .map(|s| s == s.to_lowercase() && hostname_ok(s))
                .unwrap_or(false);
            if !ok {
                return err(
                    "allowed_hosts entries must be lowercase DNS names (no wildcard, port or IP)",
                );
            }
            seen.insert(h.as_str().unwrap_or(""));
        }
        if seen.len() != list.len() {
            return err("allowed_hosts contains duplicates");
        }
    }
    for field in ["premium_enabled", "budget_enabled", "allow_delegation", "fallback_free_only", "simple_economy", "simple_reset_affinity"] {
        if cfg.get(field).map(|v| !v.is_boolean()).unwrap_or(false) {
            return err(format!("{} must be boolean", field));
        }
    }
    for field in [crate::upstream::inference::FIELD, "codex_first_seconds", "codex_idle_seconds"] {
        if field != crate::upstream::inference::FIELD && cfg.get(crate::upstream::inference::FIELD).is_some() { continue; }
        if cfg.get(field).is_some_and(|v| !matches!(v.as_u64(), Some(1..=300))) {
            return err(format!("{field} must be an integer from 1 to 300"));
        }
    }
    if let Some(evo) = cfg.get("evolution") {
        validate_evolution(evo)?;
    }
    if let Some(mode) = cfg.get("routing_mode") {
        if !matches!(mode.as_str(), Some("subscription_pool") | Some("legacy")) {
            return err("routing_mode must be subscription_pool or legacy");
        }
    }
    for field in ["min_confidence", "minimum_openrouter_balance_usd"] {
        let v = cfg.get(field).cloned().unwrap_or(Value::from(0));
        let high = if field == "min_confidence" {
            Some(1.0)
        } else {
            None
        };
        if number(&v, field, 0.0, high, false).is_err() {
            return err(format!("invalid {}", field));
        }
    }
    let selection = cfg
        .get("model_selection")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    let Some(selection) = selection.as_object() else {
        return err("model_selection must be object");
    };
    for policy in selection.values() {
        let Some(p) = policy.as_object() else {
            return err("invalid selection policy");
        };
        for (field, value) in p {
            if field == "allow_free" {
                if !value.is_boolean() {
                    return err("allow_free must be boolean");
                }
            } else if matches!(
                field.as_str(),
                "minimum_context" | "max_input_usd_per_million" | "max_output_usd_per_million"
            ) && number(value, "selection limit", 0.0, None, false).is_err()
            {
                return err("invalid selection limit");
            }
        }
    }
    if let Some(pool) = cfg.get("pool") {
        validate_pool(pool, cfg)?;
    }
    if let Some(worker) = cfg.get("claude_worker") {
        validate_claude_worker(worker)?;
    }
    if cfg
        .get("anthropic_direct")
        .map(|v| !v.is_boolean())
        .unwrap_or(false)
    {
        return err("anthropic_direct must be true or false");
    }
    if let Some(refresh) = cfg.get("matrix_refresh") {
        if !refresh.is_object() || !unknown(refresh, &["max_age_seconds"]).is_empty() {
            return err("matrix_refresh only accepts max_age_seconds");
        }
        let age = refresh
            .get("max_age_seconds")
            .cloned()
            .unwrap_or(Value::from(86400));
        let ok = age
            .as_i64()
            .filter(|_| age.is_i64() || age.is_u64())
            .map(|a| (0..=30 * 86400).contains(&a))
            .unwrap_or(false);
        if !ok {
            return err("matrix_refresh.max_age_seconds must be 0 (off) to 2592000");
        }
    }
    Ok(())
}

const POOL_NUMBERS: [(&str, f64, f64); 8] = [
    ("share_alpha", 0.0, 10.0),
    ("share_prior_tokens", 0.0, 10_000_000.0),
    ("limit_used_soft", 0.0, 1.0),
    ("limit_used_hard", 0.0, 1.0),
    ("limit_alpha", 0.0, 10.0),
    ("pace_alpha", 0.0, 10.0),
    ("recency_penalty", 0.0, 1.0),
    ("imputed_penalty", 0.0, 1.0),
];
const POOL_INTS: [(&str, f64, f64); 3] = [
    ("shortlist_size", 1.0, 20.0),
    ("per_subscription", 1.0, 10.0),
    ("recency_window", 0.0, 200.0),
];

fn validate_pool(pool: &Value, cfg: &Value) -> R {
    if !pool.is_object() {
        return err("pool must be an object");
    }
    let mut known = vec!["matrix", "subscriptions", "target_share", "cost_weight"];
    known.extend(POOL_NUMBERS.iter().map(|p| p.0));
    known.extend(POOL_INTS.iter().map(|p| p.0));
    let extra = unknown(pool, &known);
    if !extra.is_empty() {
        return err(format!("unknown pool field: {}", extra.join(", ")));
    }
    if let Some(m) = pool.get("matrix") {
        if !m
            .as_str()
            .map(|s| res().matrix.is_match(s))
            .unwrap_or(false)
        {
            return err("invalid pool.matrix path");
        }
    }
    let subs = pool
        .get("subscriptions")
        .cloned()
        .unwrap_or(Value::Array(vec![]));
    let Some(subs) = subs.as_array().filter(|s| s.len() <= 20) else {
        return err("pool.subscriptions must be a list");
    };
    for s in subs {
        if !s.is_object() || !routed(cfg, util::get_str(s, "provider").unwrap_or("")) {
            return err("unsupported provider in pool.subscriptions");
        }
        if let Some(c) = s.get("credential") {
            if !c
                .as_str()
                .map(|x| res().credential.is_match(x))
                .unwrap_or(false)
            {
                return err("invalid credential in pool.subscriptions");
            }
        }
    }
    let share = pool
        .get("target_share")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    let Some(share) = share.as_object() else {
        return err("pool.target_share must be an object");
    };
    let mut total = 0.0;
    for (provider, value) in share {
        if !routed(cfg, provider) {
            return err("unsupported provider in pool.target_share");
        }
        number(value, "target share", 0.0, Some(1.0), false)?;
        total += value.as_f64().unwrap_or(0.0);
    }
    if !share.is_empty() && (total - 1.0).abs() > 0.01 {
        return err("pool.target_share must add up to 1");
    }
    let weights = pool
        .get("cost_weight")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    if !weights.is_object() || !unknown(&weights, &["simple", "moderate", "hard"]).is_empty() {
        return err("pool.cost_weight accepts simple, moderate and hard");
    }
    for v in weights.as_object().into_iter().flat_map(|o| o.values()) {
        number(v, "cost weight", 0.0, Some(10.0), false)?;
    }
    for (field, low, high) in POOL_NUMBERS {
        if let Some(v) = pool.get(field) {
            number(v, &format!("pool.{}", field), low, Some(high), false)?;
        }
    }
    for (field, low, high) in POOL_INTS {
        if let Some(v) = pool.get(field) {
            number(v, &format!("pool.{}", field), low, Some(high), true)?;
        }
    }
    let soft = pool
        .get("limit_used_soft")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let hard = pool
        .get("limit_used_hard")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    if soft > hard {
        return err("pool.limit_used_soft must not exceed limit_used_hard");
    }
    Ok(())
}

fn validate_evolution(evo: &Value) -> R {
    if !evo.is_object() {
        return err("evolution must be an object");
    }
    let extra = unknown(evo, &["live_labeling", "routing_mode"]);
    if !extra.is_empty() {
        return err(format!("unknown evolution field: {}", extra.join(", ")));
    }
    if evo
        .get("live_labeling")
        .map(|v| !v.is_boolean())
        .unwrap_or(false)
    {
        return err("evolution.live_labeling must be true or false");
    }
    if let Some(m) = evo.get("routing_mode") {
        if !matches!(m.as_str(), Some("off") | Some("shadow") | Some("on")) {
            return err("evolution.routing_mode must be off, shadow or on");
        }
    }
    Ok(())
}

fn validate_claude_worker(w: &Value) -> R {
    if !w.is_object() {
        return err("claude_worker must be an object");
    }
    let known = [
        "enabled",
        "binary",
        "workdir",
        "model",
        "permission_mode",
        "allowed_tools",
        "disallowed_tools",
        "max_turns",
        "timeout_seconds",
        "workloads",
        "min_difficulty",
        "max_transcript_chars",
        "max_result_chars",
        "pool_with_tools",
    ];
    let extra = unknown(w, &known);
    if !extra.is_empty() {
        return err(format!("unknown claude_worker field: {}", extra.join(", ")));
    }
    for flag in ["enabled", "pool_with_tools"] {
        if w.get(flag).map(|v| !v.is_boolean()).unwrap_or(false) {
            return err(format!("claude_worker.{} must be boolean", flag));
        }
    }
    for field in ["binary", "workdir"] {
        let v = w.get(field).cloned().unwrap_or(Value::from(""));
        let ok = v
            .as_str()
            .map(|s| s.is_empty() || res().path.is_match(s))
            .unwrap_or(false);
        if !ok {
            return err(format!(
                "claude_worker.{} must be an absolute path or empty",
                field
            ));
        }
    }
    let model = w.get("model").cloned().unwrap_or(Value::from(""));
    let Some(m) = model.as_str() else {
        return err("invalid claude_worker.model");
    };
    if !m.is_empty() && !res().model.is_match(m) {
        return err("invalid claude_worker.model");
    }
    if !m.is_empty()
        && !m.to_lowercase().contains("claude")
        && !["sonnet", "opus", "haiku"].contains(&m)
    {
        return err("claude_worker.model must be a Claude model");
    }
    if !WORKER_PERMISSION_MODES.contains(
        &w.get("permission_mode").and_then(Value::as_str).unwrap_or(
            if w.get("permission_mode").is_none() {
                "acceptEdits"
            } else {
                ""
            },
        ),
    ) {
        return err(format!(
            "claude_worker.permission_mode must be one of {}",
            WORKER_PERMISSION_MODES.join(", ")
        ));
    }
    if !WORKER_DIFFICULTIES.contains(&w.get("min_difficulty").and_then(Value::as_str).unwrap_or(
        if w.get("min_difficulty").is_none() {
            "medium"
        } else {
            ""
        },
    )) {
        return err("claude_worker.min_difficulty must be simple, medium or hard");
    }
    for field in ["allowed_tools", "disallowed_tools"] {
        let tools = w.get(field).cloned().unwrap_or(Value::Array(vec![]));
        let ok = tools
            .as_array()
            .map(|t| {
                t.len() <= 50
                    && t.iter()
                        .all(|x| x.as_str().map(|s| res().tool.is_match(s)).unwrap_or(false))
            })
            .unwrap_or(false);
        if !ok {
            return err(format!(
                "claude_worker.{} must be tool names like Read or Bash(git:*)",
                field
            ));
        }
    }
    let workloads = w.get("workloads").cloned().unwrap_or(Value::Array(vec![]));
    let ok = workloads
        .as_array()
        .map(|a| {
            a.iter().all(|x| {
                x.as_str()
                    .map(|s| crate::routing::router::WORKLOADS.contains(&s))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !ok {
        return err(format!(
            "claude_worker.workloads must come from: {}",
            crate::routing::router::WORKLOADS.join(", ")
        ));
    }
    for (field, low, high) in [
        ("max_turns", 1.0, 500.0),
        ("timeout_seconds", 30.0, 6.0 * 3600.0),
        ("max_transcript_chars", 1000.0, 1_000_000.0),
        ("max_result_chars", 1000.0, 1_000_000.0),
    ] {
        if let Some(v) = w.get(field) {
            number(
                v,
                &format!("claude_worker.{}", field),
                low,
                Some(high),
                true,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({"decision_model": "typesafe/jev-1.13", "routes": {
            "subscription": [{"provider": "openai-codex", "model": "gpt-6.2-sol"}],
            "budget": {"provider": "openrouter", "model": "deepseek/deepseek-v3.2"},
            "premium": {"provider": "openai-codex", "model": "gpt-6.2-sol"}}})
    }

    #[test]
    fn shipped_example_is_valid() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/data/routes.example.json"
        ))
        .unwrap();
        validate(&serde_json::from_str(&text).unwrap()).unwrap();
    }

    #[test]
    fn budget_and_premium_routes_are_optional() {
        // Only the subscription route is required; budget without a configured
        // model is served by the OpenRouter catalog, premium is deprecated.
        let c = json!({"decision_model": "typesafe/jev-1.13", "routes": {
            "subscription": [{"provider": "openai-codex", "model": "gpt-6.2-sol"}]}});
        validate(&c).unwrap();
        let mut c = base();
        c["budget_enabled"] = json!(true);
        validate(&c).unwrap();
        c["budget_enabled"] = json!("on");
        assert_eq!(validate(&c).unwrap_err(), "budget_enabled must be boolean");
        let mut c = base();
        c["routes"] = json!({"subscription": [{"provider": "openai-codex", "model": "gpt-6.2-sol"}], "legacy": {"provider": "openrouter", "model": "a/b"}});
        assert_eq!(validate(&c).unwrap_err(), "unsupported route legacy");
    }

    #[test]
    fn quick_action_settings() {
        let mut c = base();
        validate(&c).unwrap();
        c["quick_action"] = json!({"enabled": true, "profile": "auto-quick"});
        validate(&c).unwrap();
        c["quick_action"] = json!({"enabled": false});
        validate(&c).unwrap();
        c["quick_action"] = json!({"enabled": "yes"});
        assert_eq!(validate(&c).unwrap_err(), "Quick actions enabled must be a boolean");
        c["quick_action"] = json!({"profile": "quick"});
        assert_eq!(validate(&c).unwrap_err(), "Quick actions profile must be an auto-* profile ID");
        c["quick_action"] = json!({"profile": "auto-"});
        assert!(validate(&c).is_err());
        c["quick_action"] = json!(["auto-quick"]);
        assert_eq!(validate(&c).unwrap_err(), "quick_action must be an object");
    }

    #[test]
    fn family_rule() {
        let mut c = base();
        c["routes"]["budget"] = json!({"provider": "openrouter", "model": "anthropic/claude-x"});
        assert_eq!(
            validate(&c).unwrap_err(),
            "Claude models must use anthropic: anthropic/claude-x"
        );
    }

    #[test]
    fn hosts_and_pool() {
        let mut c = base();
        c["allowed_hosts"] = json!(["agent-services.tail9917a4.ts.net"]);
        validate(&c).unwrap();
        c["allowed_hosts"] = json!(["*.ts.net"]);
        assert!(validate(&c).is_err());
        let mut c = base();
        c["pool"] = json!({"target_share": {"openai-codex": 0.5}});
        assert_eq!(
            validate(&c).unwrap_err(),
            "pool.target_share must add up to 1"
        );
        c["pool"] = json!({"shortlist_size": 2.5});
        assert_eq!(validate(&c).unwrap_err(), "invalid pool.shortlist_size");
    }
}

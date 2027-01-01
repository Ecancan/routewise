//! Claude subscription usage windows (OAuth usage endpoint), read-only and fail-open.
//!
//! The Python service resolved the OAuth token through Hermes in-process; the
//! Rust service reads the same documented environment fallbacks
//! (`CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_TOKEN`). Without one, Claude rows are
//! balanced from the worker's observed windows, ledger share and 429 signals.

use crate::upstream::http::Request;
use crate::util;
use serde_json::{json, Value};

const OAUTH_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const TIMEOUT: f64 = 15.0;

const OAUTH_WINDOWS: [(&str, &str, bool); 4] = [
    ("five_hour", "Current session", false),
    ("seven_day", "Current week", false),
    ("seven_day_opus", "Opus week", true),
    ("seven_day_sonnet", "Sonnet week", true),
];

/// RFC3339 -> epoch seconds.
pub fn parse_dt(value: &Value) -> Option<f64> {
    let s = value.as_str()?;
    if s.is_empty() {
        return None;
    }
    let s = s.replace('Z', "+00:00");
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&s) {
        return Some(dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9);
    }
    chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|dt| dt.and_utc().timestamp() as f64)
}

fn is_oauth_shaped(token: &str) -> bool {
    if token.is_empty()
        || ["sk-ant-api", "sk-ant-usr", "sk-ant-svc", "sk-ant-admin"]
            .iter()
            .any(|p| token.starts_with(p))
    {
        return false;
    }
    ["sk-ant-", "eyJ", "cc-"]
        .iter()
        .any(|p| token.starts_with(p))
}

/// OAuth usage payload -> (windows, extra usage detail).
pub fn oauth_windows(payload: &Value) -> (Vec<Value>, Option<Value>) {
    let mut windows = Vec::new();
    for (key, label, model_scoped) in OAUTH_WINDOWS {
        let src = util::get(payload, key);
        let Some(used) = util::num(util::get(src, "utilization")) else {
            continue;
        };
        let pct = if used <= 1.0 { used * 100.0 } else { used };
        windows.push(json!({
            "label": label, "used_percent": pct,
            "reset_at": parse_dt(util::get(src, "resets_at")),
            "scope": if model_scoped { "model" } else { "account" },
        }));
    }
    let extra = util::get(payload, "extra_usage");
    let mut detail = None;
    if util::truthy(util::get(extra, "is_enabled")) {
        let used = util::num(util::get(extra, "used_credits"));
        let limit = util::num(util::get(extra, "monthly_limit"));
        if let (Some(u), Some(l)) = (used, limit) {
            if l != 0.0 {
                let currency = util::get_str(extra, "currency")
                    .filter(|c| !c.is_empty())
                    .unwrap_or("USD");
                detail = Some(
                    json!({"type": "extra_usage", "used_credits": u, "monthly_limit": l,
                                     "currency": currency, "used_percent": 100.0 * u / l}),
                );
            }
        }
    }
    (windows, detail)
}

fn resolve_oauth_token() -> String {
    for name in ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_TOKEN"] {
        if let Ok(v) = std::env::var(name) {
            if !v.trim().is_empty() {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

/// Subscription windows for the `anthropic` pool seat, or None.
pub fn fetch_oauth_usage() -> Option<Value> {
    let tok = resolve_oauth_token();
    if !is_oauth_shaped(&tok) {
        return None;
    }
    let payload = Request::new(OAUTH_USAGE_URL, TIMEOUT)
        .bearer(&tok)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1.0")
        .get_json()
        .ok()?;
    let empty = json!({});
    let (windows, extra) = oauth_windows(if payload.is_object() {
        &payload
    } else {
        &empty
    });
    Some(json!({"windows": windows, "extra_usage": extra}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_from_payload() {
        let p = json!({"five_hour": {"utilization": 0.25, "resets_at": "2026-12-12T10:00:00Z"},
                       "seven_day_opus": {"utilization": 40}});
        let (w, extra) = oauth_windows(&p);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["used_percent"], 25.0);
        assert_eq!(w[1]["scope"], "model");
        assert!(w[0]["reset_at"].is_number());
        assert!(extra.is_none());
    }
}

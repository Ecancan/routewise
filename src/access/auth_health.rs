//! Subscription credential health.
//!
//! Skips a candidate that is rate-limited (429) or failing auth (401) until a backoff
//! elapses. Routewise records those failures itself (`record_failure`), so it works with no
//! other tool installed. When the Hermes CLI happens to be present its `auth list` view is
//! merged in as an extra, optional source and wins over the recorded backoff. Fails open.

use crate::{persistence::paths, {util}};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::OnceLock;

pub const CACHE_TTL: f64 = 60.0;
pub const AUTH_FAIL_BACKOFF: f64 = 900.0;

pub type Health = Map<String, Value>;

fn cache_path() -> PathBuf {
    paths::auth_health_cache()
}

/// The Hermes CLI, if one is installed (never required).
fn hermes_executable() -> Option<String> {
    if let Some(found) = util::which("hermes") {
        return Some(found);
    }
    let home = paths::home();
    [home.join(".local/bin/hermes"), home.join("bin/hermes")]
        .into_iter()
        .find(|c| c.is_file())
        .map(|c| c.to_string_lossy().into_owned())
}

/// Backoffs Routewise recorded itself that have not expired yet.
fn live_failures(previous: &Health, now: f64) -> Health {
    previous
        .iter()
        .filter(|(_, info)| {
            util::get_str(info, "detail") == Some("runtime_quota_error")
                && util::num(util::get(info, "retry_after")).is_some_and(|t| t > now)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

struct Res {
    header: Regex,
    duration: Regex,
    rate: Regex,
    auth: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        header: Regex::new(r"^(\S[\w.\-]*)\s*\(\d+ credentials?\)").expect("regex"),
        duration: Regex::new(r"\((\d+)h\s*(\d+)m\s+left\)").expect("regex"),
        rate: Regex::new(r"rate-limited \(429\)").expect("regex"),
        auth: Regex::new(r"auth failed|authentication_error|\(401\)").expect("regex"),
    })
}

pub fn parse_auth_list(text: &str) -> Health {
    let r = res();
    let mut providers = Map::new();
    let mut current: Option<String> = None;
    let now = util::now();
    for raw in text.lines() {
        if let Some(c) = r.header.captures(raw.trim()) {
            current = Some(c[1].to_string());
            continue;
        }
        let line = raw.trim();
        let Some(cur) = current.as_ref() else {
            continue;
        };
        if !line.contains("id=") {
            continue;
        }
        let info = if r.rate.is_match(line) {
            let retry = match r.duration.captures(line) {
                Some(m) => {
                    now + (m[1].parse::<f64>().unwrap_or(0.0) * 3600.0
                        + m[2].parse::<f64>().unwrap_or(0.0) * 60.0)
                }
                None => now + AUTH_FAIL_BACKOFF,
            };
            json!({"ok": false, "retry_after": retry, "detail": line})
        } else if r.auth.is_match(line) {
            json!({"ok": false, "retry_after": now + AUTH_FAIL_BACKOFF, "detail": line})
        } else {
            json!({"ok": true, "retry_after": null, "detail": line})
        };
        let replace = match providers.get(cur) {
            None => true,
            Some(prev) => {
                !util::truthy(util::get(prev, "ok")) && util::truthy(util::get(&info, "ok"))
            }
        };
        if replace {
            providers.insert(cur.clone(), info);
        }
    }
    providers
}

fn write_cache(providers: &Health) {
    let path = cache_path();
    let payload = json!({"checked_at": util::now(), "providers": providers});
    let _ = util::replace_write(&path, payload.to_string().as_bytes(), None);
}

fn read_cached() -> Health {
    util::read_json(&cache_path())
        .and_then(|p| p.get("providers").and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

pub fn refresh() -> Health {
    let providers = match hermes_executable() {
        Some(exe) => crate::upstream::proc::quick(&exe, &["auth", "list"], 15.0)
            .map(|o| parse_auth_list(&o.stdout))
            .unwrap_or_default(),
        // Standalone: our own recorded backoffs are the only health signal.
        None => live_failures(&read_cached(), util::now()),
    };
    write_cache(&providers);
    providers
}

pub fn load() -> Health {
    if let Some(payload) = util::read_json(&cache_path()) {
        let checked = util::num(util::get(&payload, "checked_at")).unwrap_or(0.0);
        if util::now() - checked < CACHE_TTL {
            if let Some(p) = payload.get("providers").and_then(Value::as_object) {
                return p.clone();
            }
        }
    }
    refresh()
}

pub fn is_available(credential: &str, providers: &Health) -> bool {
    let Some(info) = providers.get(credential) else {
        return true;
    };
    if util::truthy(util::get(info, "ok")) {
        return true;
    }
    match util::num(util::get(info, "retry_after")) {
        Some(retry) => util::now() >= retry,
        None => false,
    }
}

pub fn record_failure(credential: &str, backoff: f64) -> Health {
    let mut providers = load();
    providers.insert(
        credential.to_string(),
        json!({"ok": false, "retry_after": util::now() + backoff, "detail": "runtime_quota_error"}),
    );
    write_cache(&providers);
    providers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_keeps_unexpired_runtime_failures_only() {
        let now = util::now();
        let mut prev = Health::new();
        prev.insert("a".into(), json!({"ok": false, "retry_after": now + 500.0, "detail": "runtime_quota_error"}));
        prev.insert("b".into(), json!({"ok": false, "retry_after": now - 100.0, "detail": "runtime_quota_error"}));
        prev.insert("c".into(), json!({"ok": false, "retry_after": now + 1000.0, "detail": "id=x auth failed"}));
        let kept = live_failures(&prev, now);
        assert_eq!(kept.keys().collect::<Vec<_>>(), vec!["a"]);
        assert!(!is_available("a", &kept));
        assert!(is_available("b", &kept));
    }

    #[test]
    fn parses_hermes_auth_list() {
        let text = "openai-codex (2 credentials)\n  #1 id=a rate-limited (429) (1h 30m left)\n  #2 id=b ok\nanthropic (1 credential)\n  #1 id=c auth failed\n";
        let p = parse_auth_list(text);
        assert_eq!(p["openai-codex"]["ok"], true);
        assert_eq!(p["anthropic"]["ok"], false);
        assert!(!is_available("anthropic", &p));
        assert!(is_available("openai-codex", &p));
        assert!(is_available("unknown", &p));
    }
}

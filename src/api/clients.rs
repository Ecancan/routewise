//! Who sent a request: machine (via Tailscale) and harness (via headers).
//! Nothing here is a secret and nothing comes from the prompt.

use crate::{upstream::proc, {util}};
use axum::http::HeaderMap;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};

const WHOIS_TTL: f64 = 3600.0;
const WHOIS_FAIL_TTL: f64 = 300.0;

/// First value of a header, `""` when absent (Python `headers.get(name) or ""`).
pub fn hget<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn token_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[^A-Za-z0-9._ +()/-]").expect("regex"))
}

fn ua_rules() -> &'static Vec<(Regex, &'static str)> {
    static R: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    R.get_or_init(|| {
        [
            (
                r"(?i)^opencode/(?:[^/\s]+/)?(?P<v>[0-9][^/\s]*)",
                "opencode",
            ),
            (r"(?i)^hermes(?:-agent)?/(?P<v>[^\s]+)", "hermes"),
            (r"(?i)claude-cli/(?P<v>[^\s(]+)", "claude-code"),
            (r"(?i)^codex[_-]?(?:cli|exec)?/(?P<v>[^\s]+)", "codex"),
            (r"(?i)^OpenAI/Python (?P<v>[^\s]+)", "python-openai"),
            (r"(?i)^OpenAI/JS (?P<v>[^\s]+)", "js-openai"),
            (r"(?i)^ai-sdk/(?P<v>[^\s]+)", "ai-sdk"),
            (r"(?i)^curl/(?P<v>[^\s]+)", "curl"),
            (r"(?i)^python-(?:requests|urllib)/?(?P<v>[^\s]*)", "python"),
        ]
        .iter()
        .map(|(p, n)| (Regex::new(p).expect("regex"), *n))
        .collect()
    })
}

fn clean(value: &str, limit: usize) -> String {
    util::take_chars(token_re().replace_all(value, "").trim(), limit)
}

/// (name, version) of the calling client; ("", "") when nothing identifies it.
pub fn harness(headers: &HeaderMap) -> (String, String) {
    let explicit = {
        let a = hget(headers, "X-Routewise-Client");
        if a.is_empty() {
            hget(headers, "X-Jev-Client")
        } else {
            a
        }
    };
    if !explicit.is_empty() {
        let (name, version) = explicit
            .trim()
            .split_once('/')
            .unwrap_or((explicit.trim(), ""));
        return (clean(name, 32).to_lowercase(), clean(version, 32));
    }
    let agent = hget(headers, "User-Agent").trim();
    for (pattern, name) in ua_rules() {
        if let Some(m) = pattern.captures(agent) {
            return (
                name.to_string(),
                clean(m.name("v").map(|v| v.as_str()).unwrap_or(""), 32),
            );
        }
    }
    let title = hget(headers, "X-Title");
    if !title.is_empty() {
        return (
            clean(title, 32).to_lowercase().replace(' ', "-"),
            String::new(),
        );
    }
    if !agent.is_empty() {
        let product = agent.split_whitespace().next().unwrap_or("");
        let (name, version) = product.split_once('/').unwrap_or((product, ""));
        return (clean(name, 32).to_lowercase(), clean(version, 32));
    }
    (String::new(), String::new())
}

fn tailscale() -> Option<String> {
    util::which("tailscale").or_else(|| {
        ["/usr/bin/tailscale", "/usr/local/bin/tailscale"]
            .iter()
            .find(|p| std::path::Path::new(p).exists())
            .map(|p| p.to_string())
    })
}

fn cache() -> &'static Mutex<HashMap<String, (f64, Value)>> {
    static C: OnceLock<Mutex<HashMap<String, (f64, Value)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Machine facts for a tailnet address, cached. Empty object when unknown.
pub fn whois(address: &str) -> Value {
    let now = util::now();
    if let Ok(c) = cache().lock() {
        if let Some((exp, info)) = c.get(address) {
            if *exp > now {
                return info.clone();
            }
        }
    }
    let mut info = json!({});
    if let Some(exe) = tailscale() {
        if let Some(out) = proc::quick(&exe, &["whois", "--json", address], 3.0) {
            if out.success() {
                if let Ok(data) = serde_json::from_str::<Value>(&out.stdout) {
                    let node = util::get(&data, "Node");
                    let host = util::get(node, "Hostinfo");
                    let computed = util::str_or(node, "ComputedName", "");
                    let machine = if computed.is_empty() {
                        util::str_or(node, "Name", "")
                            .split('.')
                            .next()
                            .unwrap_or("")
                            .to_string()
                    } else {
                        computed.to_string()
                    };
                    info = json!({"machine": clean(&machine, 64), "os": clean(util::str_or(host, "OS", ""), 16)});
                }
            }
        }
    }
    let ttl = if util::truthy(util::get(&info, "machine")) {
        WHOIS_TTL
    } else {
        WHOIS_FAIL_TTL
    };
    if let Ok(mut c) = cache().lock() {
        c.insert(address.to_string(), (now + ttl, info.clone()));
    }
    info
}

fn is_loopback(address: &str) -> bool {
    address
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Client facts for one request: machine, os, harness, version, address.
pub fn identify(headers: &HeaderMap, peer: &str) -> Value {
    let (name, version) = harness(headers);
    let mut address = peer.to_string();
    let forwarded = hget(headers, "X-Forwarded-For")
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if !forwarded.is_empty() && is_loopback(peer) {
        if let Ok(ip) = forwarded.parse::<IpAddr>() {
            address = ip.to_string();
        }
    }
    let (mut machine, os_name) = if is_loopback(&address) {
        (
            util::hostname().split('.').next().unwrap_or("").to_string(),
            String::new(),
        )
    } else {
        let found = whois(&address);
        (
            util::str_or(&found, "machine", "").to_string(),
            util::str_or(&found, "os", "").to_string(),
        )
    };
    if machine.is_empty() {
        machine = clean(hget(headers, "X-Routewise-Machine"), 64);
    }
    json!({"machine": machine, "os": os_name, "harness": name, "version": version, "address": address})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_from_user_agent() {
        let mut h = HeaderMap::new();
        h.insert("User-Agent", "opencode/1.2.3 ai-sdk".parse().unwrap());
        assert_eq!(harness(&h), ("opencode".into(), "1.2.3".into()));
        let mut h = HeaderMap::new();
        h.insert("X-Routewise-Client", "Hermes/0.9".parse().unwrap());
        assert_eq!(harness(&h), ("hermes".into(), "0.9".into()));
    }
}

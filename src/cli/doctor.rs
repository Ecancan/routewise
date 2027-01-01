//! `routewise doctor`: which upstreams can serve a request on this machine, and through what.
//!
//! Needs no running server and no other agent tool. Never prints a secret: API keys are
//! reported only as "configured, from <source>".

use crate::access::credentials::{self, Api};
use crate::{upstream::providers, {util}};
use serde_json::{json, Value};

fn rows() -> Vec<Value> {
    providers::report()
}

/// Operator-facing notes about what is missing for a self-contained setup.
fn notes(rows: &[Value]) -> Vec<String> {
    let ready = |id: &str| {
        rows.iter()
            .any(|r| r["provider"] == id && r["ready"] == true)
    };
    let mut out = Vec::new();
    if !rows.iter().any(|r| r["ready"] == true && r["provider"] != "openrouter") {
        out.push("No subscription or vendor-API upstream is usable: sign in with `codex login` / `claude auth login`, or set OPENAI_API_KEY / ANTHROPIC_API_KEY.".into());
    }
    if !credentials::has(Api::OpenRouter) {
        out.push(if ready("anthropic-api") || ready("opencode-go") {
            "No OpenRouter key: routing decisions use `decision_backends` chat models and there is no OpenRouter budget fallback.".into()
        } else {
            "No OpenRouter key: set OPENROUTER_API_KEY for routing decisions and the budget fallback.".into()
        });
    }
    out.push(if util::which("hermes").is_some() {
        "Hermes CLI found (optional; used only for its credential-health view and `install --hermes`).".into()
    } else {
        "Hermes CLI not found (not required).".into()
    });
    out
}

pub fn main(argv: &[String]) -> i32 {
    let json_out = argv.iter().any(|a| a == "--json");
    if let Some(bad) = argv.iter().find(|a| *a != "--json") {
        eprintln!("usage: routewise doctor [--json]\nroutewise doctor: error: unrecognized argument {}", bad);
        return 2;
    }
    let rows = rows();
    let notes = notes(&rows);
    let any_ready = rows.iter().any(|r| r["ready"] == true);
    if json_out {
        println!("{}", util::py_dumps(&json!({"providers": rows, "notes": notes, "ready": any_ready}), true, false));
    } else {
        println!("{:<16} {:<13} {:<6} {:<19} DETAIL", "PROVIDER", "ACCESS", "READY", "VIA");
        for r in &rows {
            let via = match r.get("fallback").and_then(Value::as_str) {
                Some(f) => format!("api_key→{}", f),
                None => r["via"].as_str().unwrap_or("").to_string(),
            };
            println!(
                "{:<16} {:<13} {:<6} {:<19} {}",
                r["provider"].as_str().unwrap_or(""),
                r["access"].as_str().unwrap_or(""),
                if r["ready"] == true { "yes" } else { "no" },
                via,
                r["detail"].as_str().unwrap_or("")
            );
        }
        println!();
        for n in &notes {
            println!("- {}", n);
        }
    }
    if any_ready {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_flag_missing_upstreams() {
        let none = vec![json!({"provider": "openai-codex", "ready": false})];
        assert!(notes(&none).iter().any(|n| n.starts_with("No subscription")));
        let some = vec![json!({"provider": "openai-codex", "ready": true})];
        assert!(!notes(&some).iter().any(|n| n.starts_with("No subscription")));
    }
}

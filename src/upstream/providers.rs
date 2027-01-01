//! Common provider interface.
//!
//! Every upstream Routewise can talk to answers the same two questions: *is it usable
//! right now, and through what* (`readiness`), and *give me a buffered OpenAI Chat
//! Completions answer* (`complete`). A vendor CLI (Codex, Claude Code, OpenCode Console)
//! is the preferred transport; when it is missing or signed out, an API key for the same
//! vendor takes over (`effective`). None of this involves Hermes or any other harness.

use crate::access::credentials::{self, Api};
use crate::upstream::http::{Failure, Kind};
use crate::{
    upstream::apikey,
    upstream::{codex, go, proc},
    {util},
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Flat-rate plan reached through the vendor's own CLI.
    Subscription,
    /// Metered API key.
    Api,
}

impl Access {
    pub fn label(self) -> &'static str {
        match self {
            Access::Subscription => "subscription",
            Access::Api => "api",
        }
    }
}

/// Non-secret answer to "can this provider serve a request now?".
#[derive(Clone, Debug)]
pub struct Readiness {
    pub ready: bool,
    /// `"cli"`, `"api_key"` or `"none"`.
    pub via: &'static str,
    pub detail: String,
}

impl Readiness {
    fn cli(ready: bool, detail: impl Into<String>) -> Self {
        Readiness { ready, via: if ready { "cli" } else { "none" }, detail: detail.into() }
    }
}

pub trait Provider: Sync {
    fn id(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn access(&self) -> Access;
    fn readiness(&self) -> Readiness;
    /// Buffered OpenAI Chat Completions round trip.
    fn complete(&self, _body: &Value, _model: &str, _sid: &str) -> Result<Value, Failure> {
        Err(Failure::new(
            "UnsupportedProvider",
            Kind::Other,
            format!("{} is not served through the generic completion path", self.id()),
        ))
    }
}

// ------------------------------------------------------------------ CLI sign-in probes

type Probe = (f64, bool, String);

fn probes() -> &'static Mutex<HashMap<&'static str, Probe>> {
    static P: OnceLock<Mutex<HashMap<&'static str, Probe>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Sign-in probes spawn a process; reuse a recent answer.
fn cached(name: &'static str, ttl: f64, f: impl FnOnce() -> (bool, String)) -> (bool, String) {
    if let Ok(map) = probes().lock() {
        if let Some((at, ok, detail)) = map.get(name) {
            if util::now() - at < ttl {
                return (*ok, detail.clone());
            }
        }
    }
    let (ok, detail) = f();
    if let Ok(mut map) = probes().lock() {
        map.insert(name, (util::now(), ok, detail.clone()));
    }
    (ok, detail)
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("regex")
}

fn run(args: &[&str]) -> Option<proc::Output> {
    let exe = util::which(args[0])?;
    proc::quick(&exe, &args[1..], 15.0)
}

/// Is the Codex CLI installed and signed in? (`codex login status`)
pub fn codex_state() -> (bool, String) {
    cached("codex", 60.0, || {
        if util::which("codex").is_none() {
            return (false, "codex CLI not installed".into());
        }
        let Some(r) = run(&["codex", "login", "status"]) else {
            return (false, "codex login status did not answer".into());
        };
        let text = format!("{}{}", r.stdout, r.stderr);
        if r.success() && re(r"(?i)logged in").is_match(&text) && !re(r"(?i)not logged in").is_match(&text) {
            (true, "codex CLI signed in".into())
        } else {
            (false, "codex CLI installed but not signed in (run `codex login`)".into())
        }
    })
}

pub fn codex_signed_in() -> bool {
    codex_state().0
}

pub fn claude_has_auth_command() -> bool {
    run(&["claude", "--help"])
        .map(|h| h.success() && re(r"(?m)^\s+auth(?:\s|$)").is_match(&h.stdout))
        .unwrap_or(false)
}

/// `None` when the Claude CLI is missing or too old to report sign-in.
pub fn claude_signed_in() -> Option<bool> {
    let (known, ok) = {
        let (ok, detail) = cached("claude", 60.0, || {
            if util::which("claude").is_none() || !claude_has_auth_command() {
                return (false, "unknown".into());
            }
            let signed = run(&["claude", "auth", "status"])
                .and_then(|r| serde_json::from_str::<Value>(&r.stdout).ok())
                .map(|v| v.get("loggedIn") == Some(&Value::Bool(true)))
                .unwrap_or(false);
            (signed, if signed { "signed in" } else { "signed out" }.into())
        });
        (detail != "unknown", ok)
    };
    known.then_some(ok)
}

// ------------------------------------------------------------------ providers

struct OpenAiCodex;
impl Provider for OpenAiCodex {
    fn id(&self) -> &'static str {
        "openai-codex"
    }
    fn label(&self) -> &'static str {
        "ChatGPT / Codex"
    }
    fn access(&self) -> Access {
        Access::Subscription
    }
    fn readiness(&self) -> Readiness {
        let (ok, detail) = codex_state();
        Readiness::cli(ok, detail)
    }
    fn complete(&self, body: &Value, model: &str, sid: &str) -> Result<Value, Failure> {
        codex::complete(body, model, sid)
    }
}

struct ClaudeCode;
impl Provider for ClaudeCode {
    fn id(&self) -> &'static str {
        "claude-code"
    }
    fn label(&self) -> &'static str {
        "Claude Code"
    }
    fn access(&self) -> Access {
        Access::Subscription
    }
    fn readiness(&self) -> Readiness {
        if util::which("claude").is_none() {
            return Readiness::cli(false, "claude CLI not installed");
        }
        match claude_signed_in() {
            Some(true) => Readiness::cli(true, "claude CLI signed in"),
            Some(false) => Readiness::cli(false, "claude CLI installed but not signed in (run `claude auth login`)"),
            None => Readiness::cli(false, "claude CLI cannot report sign-in; update Claude Code"),
        }
    }
    // The worker streams and needs the routing config: see `claude_worker`.
}

struct OpenCode(&'static str);
impl Provider for OpenCode {
    fn id(&self) -> &'static str {
        self.0
    }
    fn label(&self) -> &'static str {
        "OpenCode Go"
    }
    fn access(&self) -> Access {
        Access::Subscription
    }
    fn readiness(&self) -> Readiness {
        let creds = go::go_credentials();
        if creds.is_empty() {
            return Readiness::cli(false, "no Go API key or Console sign-in");
        }
        let labels: Vec<String> = creds.into_iter().map(|(l, _)| l).collect();
        Readiness {
            ready: true,
            via: if labels.iter().any(|l| l == "api_key") { "api_key" } else { "cli" },
            detail: format!("credentials: {}", labels.join(", ")),
        }
    }
    fn complete(&self, body: &Value, model: &str, _sid: &str) -> Result<Value, Failure> {
        go::complete(body, model)
    }
}

/// `anthropic` is the pool's Claude seat: the Claude Code worker when it is available,
/// otherwise the Anthropic API key. Only the latter goes through `complete`.
struct AnthropicSeat;
impl Provider for AnthropicSeat {
    fn id(&self) -> &'static str {
        "anthropic"
    }
    fn label(&self) -> &'static str {
        "Claude"
    }
    fn access(&self) -> Access {
        Access::Subscription
    }
    fn readiness(&self) -> Readiness {
        let cli = ClaudeCode.readiness();
        if cli.ready {
            return cli;
        }
        if credentials::has(Api::Anthropic) {
            return Readiness { ready: true, via: "api_key", detail: "Anthropic API key (CLI unavailable)".into() };
        }
        cli
    }
    fn complete(&self, body: &Value, model: &str, _sid: &str) -> Result<Value, Failure> {
        require_anthropic_api(effective(self.id()))?;
        apikey::anthropic_complete(body, model)
    }
}

fn require_anthropic_api(fallback: Option<&str>) -> Result<(), Failure> {
    if fallback == Some("anthropic-api") {
        return Ok(());
    }
    Err(Failure::new(
        "ClaudeWorkerRequired",
        Kind::Other,
        "The Claude seat requires the configured Claude Code worker; generic completion will not silently use a paid API. Configure the decision backend as anthropic-api explicitly or use Go, or configure the Claude worker.",
    ))
}

struct ApiProvider(Api);
impl Provider for ApiProvider {
    fn id(&self) -> &'static str {
        self.0.provider()
    }
    fn label(&self) -> &'static str {
        self.0.label()
    }
    fn access(&self) -> Access {
        Access::Api
    }
    fn readiness(&self) -> Readiness {
        let (key, source) = credentials::resolve(self.0);
        if key.is_empty() {
            Readiness { ready: false, via: "none", detail: format!("no {} key configured", self.0.label()) }
        } else {
            Readiness { ready: true, via: "api_key", detail: format!("key from {}", source.label()) }
        }
    }
    fn complete(&self, body: &Value, model: &str, _sid: &str) -> Result<Value, Failure> {
        match self.0 {
            Api::Anthropic => apikey::anthropic_complete(body, model),
            api => apikey::chat_complete(api, body, model),
        }
    }
}

static OPENAI_API: ApiProvider = ApiProvider(Api::OpenAi);
static ANTHROPIC_API_P: ApiProvider = ApiProvider(Api::Anthropic);
static OPENROUTER_P: ApiProvider = ApiProvider(Api::OpenRouter);
static GO_P: OpenCode = OpenCode("opencode-go");
static CONSOLE_P: OpenCode = OpenCode("opencode-console");

static REGISTRY: [&dyn Provider; 8] = [
    &OpenAiCodex,
    &AnthropicSeat,
    &ClaudeCode,
    &GO_P,
    &CONSOLE_P,
    &OPENAI_API,
    &ANTHROPIC_API_P,
    &OPENROUTER_P,
];

pub fn get(id: &str) -> Option<&'static dyn Provider> {
    REGISTRY.iter().copied().find(|p| p.id() == id)
}

pub fn all() -> impl Iterator<Item = &'static dyn Provider> {
    REGISTRY.iter().copied()
}

/// Which provider actually serves `provider` right now when its vendor CLI cannot:
/// `Some(api_provider_id)` when an API key takes over, `None` to use `provider` as is.
pub fn effective(provider: &str) -> Option<&'static str> {
    match provider {
        "openai-codex" => effective_with_state(provider, codex_signed_in(), credentials::has(Api::OpenAi)),
        "anthropic" => effective_with_state(provider, claude_signed_in() == Some(true), credentials::has(Api::Anthropic)),
        _ => None,
    }
}

fn effective_with_state(provider: &str, cli_ready: bool, api_key: bool) -> Option<&'static str> {
    match provider {
        "openai-codex" if !cli_ready && api_key => Some("openai-api"),
        "anthropic" if !cli_ready && api_key => Some("anthropic-api"),
        _ => None,
    }
}

/// Non-secret status of every provider, for `routewise doctor` and the dashboard.
pub fn report() -> Vec<Value> {
    all()
        .map(|p| {
            report_row(p, p.readiness(), effective(p.id()))
        })
        .collect()
}

fn report_row(p: &dyn Provider, r: Readiness, fallback: Option<&str>) -> Value {
    let mut row = json!({
        "provider": p.id(), "label": p.label(), "access": p.access().label(),
        "ready": r.ready, "via": r.via, "detail": r.detail,
    });
    if let Some(api) = fallback {
        row["fallback"] = json!(api);
        row["access"] = json!(Access::Api.label());
        row["ready"] = json!(true);
        row["via"] = json!("api_key");
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_marks_ready_api_fallback_as_metered() {
        for ready in [true, false] {
            let row = report_row(&AnthropicSeat,
                Readiness { ready, via: "api_key", detail: "API fallback".into() },
                effective_with_state("anthropic", false, true));
            assert_eq!(row["access"], "api");
            assert_eq!(row["fallback"], "anthropic-api");
            assert_eq!(row["ready"], true);
        }
        let row = report_row(&AnthropicSeat, Readiness::cli(true, "signed in"), None);
        assert_eq!(row["access"], "subscription");
        assert!(row.get("fallback").is_none());
    }

    #[test]
    fn anthropic_generic_completion_requires_api_fallback() {
        assert!(require_anthropic_api(effective_with_state("anthropic", true, true)).is_err());
        assert!(require_anthropic_api(effective_with_state("anthropic", false, false)).is_err());
        assert!(require_anthropic_api(effective_with_state("anthropic", false, true)).is_ok());
    }

    #[test]
    fn anthropic_resolution_prefers_cli_over_api_key() {
        assert_eq!(effective_with_state("anthropic", true, true), None);
        assert_eq!(effective_with_state("anthropic", false, true), Some("anthropic-api"));
        assert_eq!(effective_with_state("anthropic", false, false), None);
        assert_eq!(effective_with_state("anthropic-api", true, true), None);
    }

    #[test]
    fn registry_ids_are_unique_and_resolvable() {
        let ids: Vec<&str> = all().map(|p| p.id()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(ids.len(), sorted.len());
        for id in ids {
            assert_eq!(get(id).map(|p| p.id()), Some(id));
        }
        assert!(get("hermes").is_none());
    }

    #[test]
    fn api_providers_report_not_ready_without_a_key() {
        // Key lookups read the real environment; only assert shape, not presence.
        let r = get("openai-api").unwrap().readiness();
        assert_eq!(r.ready, r.via == "api_key");
        assert_eq!(get("openai-api").unwrap().access(), Access::Api);
        assert_eq!(get("openai-codex").unwrap().access(), Access::Subscription);
    }
}

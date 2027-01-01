//! API-key credentials for the key-based providers (OpenRouter, OpenAI, Anthropic).
//!
//! One resolver for all of them, so the proxy, the `route` command, the dashboard
//! and `routewise doctor` agree on which key is in effect and where it came from.
//! Nothing here needs Hermes: the sources are Routewise's own credential store, the
//! process environment and (optionally) the env file next to the local token.
//!
//! Order per provider: credential store (`credentials.json`) > environment > env file.
//! A store entry that is present but empty is an explicit "disconnected": the
//! environment is then ignored for that provider (the dashboard's Remove button).

use crate::util;
use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    OpenRouter,
    OpenAi,
    Anthropic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Store,
    Env,
    EnvFile,
    None,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Store => "credential_store",
            Source::Env => "environment",
            Source::EnvFile => "env_file",
            Source::None => "none",
        }
    }
}

impl Api {
    pub const ALL: [Api; 3] = [Api::OpenRouter, Api::OpenAi, Api::Anthropic];

    /// Routewise provider id this key serves.
    pub fn provider(self) -> &'static str {
        match self {
            Api::OpenRouter => "openrouter",
            Api::OpenAi => "openai-api",
            Api::Anthropic => "anthropic-api",
        }
    }

    pub fn from_provider(provider: &str) -> Option<Api> {
        Api::ALL.into_iter().find(|a| a.provider() == provider)
    }

    pub fn label(self) -> &'static str {
        match self {
            Api::OpenRouter => "OpenRouter",
            Api::OpenAi => "OpenAI API",
            Api::Anthropic => "Anthropic API",
        }
    }

    /// Field name inside `credentials.json`.
    pub fn field(self) -> &'static str {
        match self {
            Api::OpenRouter => "openrouter",
            Api::OpenAi => "openai",
            Api::Anthropic => "anthropic",
        }
    }

    /// Environment variable names, most specific first.
    pub fn env_names(self) -> &'static [&'static str] {
        match self {
            Api::OpenRouter => &["ROUTEWISE_OPENROUTER_API_KEY", "OPENROUTER_API_KEY"],
            Api::OpenAi => &["ROUTEWISE_OPENAI_API_KEY", "OPENAI_API_KEY"],
            Api::Anthropic => &["ROUTEWISE_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"],
        }
    }

    /// Cheap shape check used before a key is stored or sent anywhere.
    pub fn format_ok(self, key: &str) -> bool {
        let body_ok = |rest: &str, min: usize| {
            rest.len() >= min
                && rest.len() <= 300
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        };
        match self {
            Api::OpenRouter => key.strip_prefix("sk-or-").map(|r| body_ok(r, 16)),
            Api::Anthropic => key.strip_prefix("sk-ant-").map(|r| body_ok(r, 16)),
            Api::OpenAi => key.strip_prefix("sk-").map(|r| body_ok(r, 16)),
        }
        .unwrap_or(false)
    }
}

fn clean(v: &str) -> String {
    v.trim().trim_matches('"').trim_matches('\'').trim().to_string()
}

/// `NAME=value` (optionally `export NAME=value`) from env-file text.
pub fn env_file_value(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim_start();
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        if let Some(v) = line.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            let v = clean(v);
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Pure resolution over explicit inputs (the unit-tested core).
pub fn resolve_with(
    api: Api,
    store: Option<&Value>,
    env: &dyn Fn(&str) -> Option<String>,
    env_file: &str,
) -> (String, Source) {
    if let Some(store) = store {
        match store.get(api.field()).and_then(Value::as_str) {
            Some(k) => {
                let k = clean(k);
                let source = if k.is_empty() { Source::None } else { Source::Store };
                return (k, source);
            }
            // The pre-0.5 "remove" wrote `{}`: still a disconnect for OpenRouter.
            None if api == Api::OpenRouter && store.as_object().is_some_and(Map::is_empty) => {
                return (String::new(), Source::None);
            }
            None => {}
        }
    }
    for name in api.env_names() {
        if let Some(v) = env(name).map(|v| clean(&v)).filter(|v| !v.is_empty()) {
            return (v, Source::Env);
        }
    }
    for name in api.env_names() {
        if let Some(v) = env_file_value(env_file, name) {
            return (v, Source::EnvFile);
        }
    }
    (String::new(), Source::None)
}

fn read_store() -> Option<Value> {
    let path = crate::persistence::paths::credentials_store();
    if !path.exists() {
        return None;
    }
    Some(
        util::read_json(&path)
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
    )
}

pub struct Snapshot {
    pub key: String,
    pub source: Source,
    pub usage_only: bool,
    pub revision: String,
}

pub fn snapshot(api: Api) -> Snapshot {
    let store = read_store();
    let file = std::fs::read_to_string(crate::persistence::paths::env_file()).unwrap_or_default();
    let (key, source) = resolve_with(api, store.as_ref(), &|n| std::env::var(n).ok(), &file);
    let mode = &store.as_ref().unwrap_or(&Value::Null)["provider_modes"][api.field()];
    let usage_only = mode["usage_only"].as_bool().unwrap_or(false);
    let revision = mode["revision"].as_str().unwrap_or(source.label()).to_owned();
    Snapshot { key, source, usage_only, revision }
}

pub fn resolve(api: Api) -> (String, Source) {
    let state = snapshot(api);
    // Model execution, catalog discovery and fallback must never resolve a monitoring key.
    if state.usage_only { (String::new(), Source::None) } else { (state.key, state.source) }
}

pub fn key(api: Api) -> String {
    resolve(api).0
}

pub fn has(api: Api) -> bool {
    !key(api).is_empty()
}

/// Persist `key` (empty string = explicit disconnect), keeping the other entries.
pub fn save(api: Api, key: &str, usage_only: bool) -> std::io::Result<()> {
    let mut store = updated_store(read_store(), api, key);
    store["provider_modes"][api.field()] = json!({
        "usage_only": usage_only, "revision": util::hex(&util::random_bytes(16))
    });
    util::atomic_json(&crate::persistence::paths::credentials_store(), &store)
}

fn updated_store(store: Option<Value>, api: Api, key: &str) -> Value {
    // Existing `{}` means OpenRouter was disconnected; a missing store does not.
    let legacy_disconnect = store.as_ref().and_then(Value::as_object).is_some_and(Map::is_empty);
    let mut store = store.unwrap_or_else(|| json!({}));
    if legacy_disconnect {
        store[Api::OpenRouter.field()] = json!("");
    }
    if let Some(obj) = store.as_object_mut() {
        obj.insert(api.field().into(), json!(key));
    }
    store
}



/// API key of a dashboard-defined custom provider (`custom.<id>` in the store); empty when
/// none is saved (keyless local servers are allowed).
pub fn custom_key(id: &str) -> String {
    read_store()
        .and_then(|s| s.get("custom")?.get(id)?.as_str().map(clean))
        .unwrap_or_default()
}

/// Save (`Some`) or forget (`None`) a custom provider's key, keeping everything else.
pub fn save_custom(id: &str, key: Option<&str>) -> std::io::Result<()> {
    let store = updated_custom_store(read_store(), id, key);
    util::atomic_json(&crate::persistence::paths::credentials_store(), &store)
}

fn updated_custom_store(store: Option<Value>, id: &str, key: Option<&str>) -> Value {
    // Keep a legacy `{}` OpenRouter disconnect explicit, as `updated_store` does.
    let legacy_disconnect = store.as_ref().and_then(Value::as_object).is_some_and(Map::is_empty);
    let mut store = store.unwrap_or_else(|| json!({}));
    if legacy_disconnect {
        store[Api::OpenRouter.field()] = json!("");
    }
    if let Some(obj) = store.as_object_mut() {
        let custom = obj.entry("custom").or_insert_with(|| json!({}));
        if !custom.is_object() {
            *custom = json!({});
        }
        if let Some(c) = custom.as_object_mut() {
            match key.map(clean).filter(|k| !k.is_empty()) {
                Some(k) => {
                    c.insert(id.to_string(), json!(k));
                }
                None => {
                    c.remove(id);
                }
            }
        }
    }
    store
}

/// Endpoint override for gateways and tests; the default is the vendor's API.
pub fn base_url(api: Api) -> String {
    let (var, default) = match api {
        Api::OpenAi => ("ROUTEWISE_OPENAI_BASE_URL", "https://api.openai.com/v1"),
        Api::Anthropic => ("ROUTEWISE_ANTHROPIC_BASE_URL", "https://api.anthropic.com"),
        Api::OpenRouter => ("ROUTEWISE_OPENROUTER_BASE_URL", "https://openrouter.ai/api/v1"),
    };
    std::env::var(var)
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| v.starts_with("http://") || v.starts_with("https://"))
        .unwrap_or_else(|| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn store_beats_env_beats_file() {
        let store = json!({"openai": "sk-store-aaaaaaaaaaaaaaaa"});
        let env = |n: &str| (n == "OPENAI_API_KEY").then(|| "sk-env".to_string());
        let file = "OPENAI_API_KEY=sk-file\n";
        let (k, s) = resolve_with(Api::OpenAi, Some(&store), &env, file);
        assert_eq!((k.as_str(), s), ("sk-store-aaaaaaaaaaaaaaaa", Source::Store));
        let (k, s) = resolve_with(Api::OpenAi, None, &env, file);
        assert_eq!((k.as_str(), s), ("sk-env", Source::Env));
        let (k, s) = resolve_with(Api::OpenAi, None, &no_env, file);
        assert_eq!((k.as_str(), s), ("sk-file", Source::EnvFile));
        assert_eq!(resolve_with(Api::OpenAi, None, &no_env, "").1, Source::None);
    }

    #[test]
    fn specific_env_name_wins() {
        let env = |n: &str| match n {
            "ROUTEWISE_ANTHROPIC_API_KEY" => Some("sk-ant-routewise".to_string()),
            "ANTHROPIC_API_KEY" => Some("sk-ant-generic".to_string()),
            _ => None,
        };
        assert_eq!(resolve_with(Api::Anthropic, None, &env, "").0, "sk-ant-routewise");
    }

    #[test]
    fn empty_store_entry_is_a_disconnect() {
        let env = |_: &str| Some("sk-or-from-env".to_string());
        let removed = json!({"openrouter": ""});
        assert_eq!(resolve_with(Api::OpenRouter, Some(&removed), &env, "").1, Source::None);
        // Another provider's entry does not disconnect OpenRouter...
        let other = json!({"openai": "sk-aaaaaaaaaaaaaaaaaaaa"});
        assert_eq!(resolve_with(Api::OpenRouter, Some(&other), &env, "").1, Source::Env);
        // ...but the legacy `{}` marker still does.
        assert_eq!(resolve_with(Api::OpenRouter, Some(&json!({})), &env, "").1, Source::None);
        assert_eq!(resolve_with(Api::OpenAi, Some(&json!({})), &env, "").1, Source::Env);
    }

    #[test]
    fn custom_keys_keep_other_entries_and_the_legacy_disconnect() {
        let env = |_: &str| Some("environment-test-key".to_string());
        let store = updated_custom_store(Some(json!({})), "custom-groq", Some("gsk-test"));
        assert_eq!(store, json!({"openrouter": "", "custom": {"custom-groq": "gsk-test"}}));
        assert_eq!(resolve_with(Api::OpenRouter, Some(&store), &env, "").1, Source::None);
        let store = updated_custom_store(Some(json!({"openai": "o"})), "custom-groq", Some(" k "));
        assert_eq!(store, json!({"openai": "o", "custom": {"custom-groq": "k"}}));
        let store = updated_custom_store(Some(store), "custom-groq", None);
        assert_eq!(store, json!({"openai": "o", "custom": {}}));
        assert_eq!(resolve_with(Api::OpenRouter, Some(&store), &env, "").1, Source::Env);
    }

    #[test]
    fn legacy_disconnect_survives_other_provider_updates() {
        let env = |_: &str| Some("environment-test-key".to_string());
        for api in [Api::OpenAi, Api::Anthropic] {
            for key in ["saved-test-key", ""] {
                let store = updated_store(Some(json!({})), api, key);
                assert_eq!(
                    resolve_with(Api::OpenRouter, Some(&store), &env, "OPENROUTER_API_KEY=file-test-key"),
                    (String::new(), Source::None),
                    "legacy disconnect lost updating {api:?}, removing={}", key.is_empty()
                );
                assert_eq!(store.get("openrouter"), Some(&json!("")));
                assert_eq!(store.get(api.field()), Some(&json!(key)));
            }
        }
    }

    #[test]
    fn credential_updates_preserve_nonlegacy_semantics() {
        let env = |_: &str| Some("environment-test-key".to_string());
        for original in [None, Some(json!({"anthropic": "existing-test-key"}))] {
            let store = updated_store(original, Api::OpenAi, "saved-test-key");
            assert!(store.get("openrouter").is_none());
            assert_eq!(resolve_with(Api::OpenRouter, Some(&store), &env, "").1, Source::Env);
        }
        let store = updated_store(Some(json!({})), Api::OpenRouter, "reconnected-test-key");
        assert_eq!(store, json!({"openrouter": "reconnected-test-key"}));
        let store = updated_store(
            Some(json!({"openrouter": "existing-test-key", "anthropic": "preserved-test-key"})),
            Api::OpenAi,
            "",
        );
        assert_eq!(store, json!({"openrouter": "existing-test-key", "anthropic": "preserved-test-key", "openai": ""}));
    }

    #[test]
    fn env_file_parsing_handles_quotes_and_export() {
        let text = "# c\nFOO=1\nexport OPENROUTER_API_KEY=\"sk-or-quoted\"\n";
        assert_eq!(env_file_value(text, "OPENROUTER_API_KEY").as_deref(), Some("sk-or-quoted"));
        assert_eq!(env_file_value("OPENROUTER_API_KEY_X=1\n", "OPENROUTER_API_KEY"), None);
        assert_eq!(env_file_value("OPENROUTER_API_KEY=\n", "OPENROUTER_API_KEY"), None);
    }

    #[test]
    fn scoped_openrouter_env_wins() {
        let env = |n: &str| match n {
            "ROUTEWISE_OPENROUTER_API_KEY" => Some("routewise-test-key".to_string()),
            "OPENROUTER_API_KEY" => Some("shared-test-key".to_string()),
            _ => None,
        };
        assert_eq!(resolve_with(Api::OpenRouter, None, &env, "").0, "routewise-test-key");
        assert_eq!(
            resolve_with(Api::OpenRouter, None, &no_env, "ROUTEWISE_OPENROUTER_API_KEY=file-test-key").0,
            "file-test-key"
        );
    }

    #[test]
    fn key_shapes() {
        assert!(Api::OpenRouter.format_ok("sk-or-v1-abcdefghijklmnop"));
        assert!(Api::Anthropic.format_ok("sk-ant-api03-abcdefghijklmnop"));
        assert!(Api::OpenAi.format_ok("sk-proj-abcdefghijklmnop"));
        assert!(!Api::OpenAi.format_ok("sk-short"));
        assert!(!Api::OpenAi.format_ok("sk-abc def ghijklmnopqrstu"));
        assert!(!Api::Anthropic.format_ok("sk-proj-abcdefghijklmnop"));
    }
}

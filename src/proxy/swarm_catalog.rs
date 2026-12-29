//! One effective catalog for discovery and direct authorization. Policy/credentials
//! never come from request metadata, and the public projection is an allowlist.
use super::{pool, providers, s, Failure, Request};
use crate::{
    claude_worker,
    credentials::{self, Api},
    custom, go,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

type AccountCache = Option<(String, Instant, Value)>;

pub(super) fn openrouter_account(key: &str, fresh: bool) -> Result<Value, Failure> {
    static CACHE: Mutex<AccountCache> = Mutex::new(None);
    let url = format!("{}/models/user", credentials::base_url(Api::OpenRouter));
    let identity = format!("{url}:{}", crate::util::sha256_hex(key.as_bytes()));
    if !fresh {
        if let Some((id, ts, rows)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if *id == identity && ts.elapsed() < Duration::from_secs(60) {
                return Ok(rows.clone());
            }
        }
    }
    let rows = Request::new(&url, 10.0)
        .bearer(key)
        .no_redirects()
        .get_json()
        .and_then(|v| {
            v.get("data")
                .filter(|r| r.is_array())
                .cloned()
                .ok_or_else(|| Failure::runtime("Invalid OpenRouter account catalog"))
        })?;
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((identity, Instant::now(), rows.clone()));
    Ok(rows)
}

pub(super) fn openrouter_caps(row: &Value, target: &Target) -> bool {
    row["id"] == target.model
        && contains(&row["architecture"]["output_modalities"], "text")
        && (!target.free || crate::matrix::is_free_text_model(row))
}

pub(super) fn narrow_openrouter(row: &Value, target: &mut Target) {
    target.tools &= contains(&row["supported_parameters"], "tools");
    target.vision &= crate::catalog::accepts_images(row);
    if let Some(limit) = row["context_length"].as_u64().filter(|n| *n > 0) {
        target.context = Some(target.context.map_or(limit, |n| n.min(limit)));
    }
}

#[derive(Clone, Copy)]
pub(super) enum Transport {
    OpenAi,
    OpenRouter,
    AnthropicApi,
    Codex,
    ClaudeCode,
    Go,
    Custom,
}

#[derive(Clone)]
pub(super) struct Target {
    pub row: Value,
    pub id: String,
    pub provider: String,
    pub model: String,
    pub transport: Transport,
    pub tools: bool,
    pub vision: bool,
    pub free: bool,
    pub subscription: bool,
    pub context: Option<u64>,
}

fn segment(part: &str) -> bool {
    !part.is_empty()
        && !matches!(part, "." | "..")
        && part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:+@-".contains(&c))
}

pub(super) fn split_id(id: &str) -> Option<(&str, &str)> {
    let (provider, model) = id.split_once('/')?;
    (id.len() <= 256
        && !provider.is_empty()
        && provider.len() <= 64
        && provider
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        && model.split('/').all(segment))
    .then_some((provider, model))
}

pub(crate) fn enabled_profile<'a>(cfg: &'a Value, id: &str) -> Option<&'a Value> {
    let name = id.strip_prefix("auto-")?;
    if name.is_empty()
        || id.len() > 64
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return None;
    }
    let profile = cfg["swarm"]["profiles"].get(id)?;
    (profile["enabled"] == true).then_some(profile)
}

fn contains(list: &Value, id: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|value| value.as_str() == Some(id)))
}

fn seat(cfg: &Value, provider: &str) -> bool {
    let configured = |row: &Value| s(row, "provider") == provider;
    let routes = &cfg["routes"]["subscription"];
    configured(routes)
        || routes
            .as_array()
            .is_some_and(|list| list.iter().any(configured))
        || (super::pool_mode(cfg)
            && (cfg["pool"]["subscriptions"]
                .as_array()
                .is_some_and(|list| list.iter().any(configured))
                || pool::settings(cfg)
                    .providers()
                    .iter()
                    .any(|name| name == provider)))
}

fn transport(
    cfg: &Value,
    provider: &str,
    model: &str,
    explicitly_allowed: bool,
    free: bool,
) -> Option<(Transport, bool)> {
    let free_only = cfg["fallback_free_only"] == true;
    match provider {
        "openai-codex" if seat(cfg, provider) => Some((Transport::Codex, true)),
        "anthropic" | "claude-code"
            if (seat(cfg, "anthropic") || seat(cfg, "claude-code"))
                && !super::anthropic_direct(cfg)
                && model.starts_with("claude-")
                && !model.contains('/') =>
        {
            let worker = claude_worker::config(cfg);
            let pin = s(&worker, "model");
            (pin.is_empty() || pin == model).then_some((Transport::ClaudeCode, true))
        }
        "opencode-go" | "opencode-console"
            if seat(cfg, provider)
                && !model
                    .strip_prefix("opencode-go/")
                    .unwrap_or(model)
                    .contains('/') =>
        {
            Some((Transport::Go, true))
        }
        "openrouter"
            if !model.starts_with("openrouter/")
                && model.contains('/')
                && (free
                    || (explicitly_allowed && !free_only && cfg["premium_enabled"] == true)) =>
        {
            Some((Transport::OpenRouter, false))
        }
        "openai-api" if explicitly_allowed && !free_only => Some((Transport::OpenAi, false)),
        "anthropic-api" if explicitly_allowed && !free_only => {
            Some((Transport::AnthropicApi, false))
        }
        p if custom::is_custom_id(p) => {
            let entry = custom::find(cfg, p).filter(custom::enabled)?;
            custom::clean_base_url(s(&entry, "base_url"))?;
            if !entry["models"]
                .as_array()
                .is_some_and(|models| models.iter().any(|m| s(m, "id") == model))
            {
                return None;
            }
            let subscription = custom::billing(&entry) == "subscription";
            (subscription || (explicitly_allowed && !free_only))
                .then_some((Transport::Custom, subscription))
        }
        _ => None,
    }
}

fn ready(transport: Transport, cfg: &Value, openrouter_key: &str) -> bool {
    match transport {
        Transport::OpenAi => credentials::has(Api::OpenAi),
        Transport::AnthropicApi => credentials::has(Api::Anthropic),
        Transport::OpenRouter => !openrouter_key.is_empty(),
        Transport::Codex => providers::codex_signed_in(),
        Transport::ClaudeCode => {
            super::claude_worker_ready(cfg) && providers::claude_signed_in() == Some(true)
        }
        Transport::Go => !go::go_credentials().is_empty(),
        Transport::Custom => true, // A configured local gateway may be intentionally keyless.
    }
}

pub(super) fn targets(cfg: &Value, key: &str, only: Option<&str>) -> BTreeMap<String, Target> {
    let policy = &cfg["swarm"]["catalog"];
    if policy.get("enabled").is_some_and(|v| v != true)
        || (!policy.is_null() && !policy.is_object())
    {
        return BTreeMap::new();
    }
    // Re-read the effective Matrix for both GET and POST. No stale grant survives a
    // file replacement (even on filesystems with coarse modification timestamps).
    let rows = pool::load_matrix(&super::matrix_path(cfg)).unwrap_or_default();
    let mut seen = BTreeMap::new();
    for row in rows {
        let provider = s(&row, "provider");
        let model = s(&row, "model");
        let id = format!("{provider}/{model}");
        if only.is_some_and(|only| only != id) || split_id(&id) != Some((provider, model)) {
            continue;
        }
        // Ambiguous identities fail closed rather than picking a duplicate's caps.
        seen.entry(id)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(row));
    }
    let mut readiness = HashMap::new();
    seen.into_iter()
        .filter_map(|(id, row)| {
            let row = row?;
            let (provider, model) = split_id(&id)?;
            let allowed = contains(&policy["allow"], &id);
            if row.get("available").is_some_and(|v| v != true)
                || row
                    .get("output_modalities")
                    .is_some_and(|v| !contains(v, "text"))
                || row
                    .get("input_modalities")
                    .is_some_and(|v| !contains(v, "text"))
                || contains(&policy["deny"], &id)
                || policy.get("deny").is_some_and(|v| !v.is_array())
                || (policy.get("allow").is_some() && !allowed)
            {
                return None;
            }
            let free = provider == "openrouter" && row["free"] == true;
            let (transport, subscription) = transport(cfg, provider, model, allowed, free)?;
            if !*readiness
                .entry(provider.to_owned())
                .or_insert_with(|| ready(transport, cfg, key))
            {
                return None;
            }
            let tools = !matches!(transport, Transport::ClaudeCode)
                && row
                    .get("tools")
                    .map_or(matches!(transport, Transport::Codex | Transport::Go), |v| {
                        v == true
                    });
            let target = Target {
                row: row.clone(),
                id: id.clone(),
                provider: provider.into(),
                model: model.into(),
                transport,
                vision: pool::supports_vision(&row),
                tools,
                free,
                subscription,
                context: row["context_length"].as_u64().filter(|n| *n > 0),
            };
            Some((id, target))
        })
        .collect()
}

pub(super) fn listing(
    cfg: &Value,
    key: &str,
    req: &crate::server::Req,
) -> Result<Value, &'static str> {
    let provider = req.q1("provider");
    let tools = match req.q1("tools").as_deref() {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => return Err("tools must be true or false"),
    };
    let vision = match req.q1("input_modality").as_deref() {
        None | Some("text") => false,
        Some("image") => true,
        _ => return Err("input_modality must be text or image"),
    };
    let accepts = |owner: &str, t: bool, v: bool| {
        provider.as_deref().map_or(true, |p| p == owner)
            && tools.map_or(true, |wanted| wanted == t)
            && (!vision || v)
    };
    let entry = |id: &str, owner: &str, tools: bool, vision: bool, context: Option<u64>| {
        let mut v = json!({"id":id,"object":"model","created":0,"owned_by":owner,
            "input_modalities": if vision { vec!["text", "image"] } else { vec!["text"] },
            "output_modalities":["text"],"supports_tools":tools});
        if let Some(context) = context {
            v["context_length"] = json!(context);
        }
        v
    };
    let mut data = Vec::new();
    if accepts("routewise", true, true) {
        data.push(entry("auto", "routewise", true, true, None));
        if let Some(profiles) = cfg["swarm"]["profiles"].as_object() {
            let mut ids: Vec<_> = profiles
                .keys()
                .filter(|id| enabled_profile(cfg, id).is_some())
                .collect();
            ids.sort_unstable();
            data.extend(
                ids.into_iter()
                    .map(|id| entry(id, "routewise", true, true, None)),
            );
        }
    }
    if provider.as_deref() != Some("routewise") {
        let targets = targets(cfg, key, None);
        let account = if provider.as_deref().map_or(true, |p| p == "openrouter")
            && targets.values().any(|m| m.provider == "openrouter")
        {
            openrouter_account(key, req.q1("refresh").as_deref() == Some("1")).ok()
        } else {
            None
        };
        data.extend(targets.into_values().filter_map(|mut m| {
            if m.provider == "openrouter" {
                let row = account
                    .as_ref()?
                    .as_array()?
                    .iter()
                    .find(|r| openrouter_caps(r, &m))?;
                narrow_openrouter(row, &mut m);
            }
            accepts(&m.provider, m.tools, m.vision)
                .then(|| entry(&m.id, &m.provider, m.tools, m.vision, m.context))
        }));
    }
    Ok(json!({"object":"list","data":data}))
}

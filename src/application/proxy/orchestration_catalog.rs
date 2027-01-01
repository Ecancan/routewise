//! One eligible model set for profiles, discovery and direct authorization. Policy/credentials
//! never come from request metadata, and the public projection is an allowlist.
use super::{pool, providers, s, Failure, Request};
use crate::{upstream::{claude_worker, custom, go}, access::credentials::{self, Api}};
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
        && (!target.free || crate::routing::matrix::is_free_text_model(row))
}

pub(super) fn narrow_openrouter(row: &Value, target: &mut Target) {
    target.tools &= contains(&row["supported_parameters"], "tools");
    target.vision &= crate::routing::catalog::accepts_images(row);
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
    let profile = cfg["orchestration"]["profiles"].get(id)?;
    (profile["enabled"] == true).then_some(profile)
}

pub(super) fn profile_allows(profile: &Value, id: &str) -> bool {
    match profile.get("active_pool") {
        None => true,
        Some(pool) => pool
            .as_str()
            .is_some_and(|pool| contains(&profile["pools"][pool]["models"], id)),
    }
}

fn contains(list: &Value, id: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|value| value.as_str() == Some(id)))
}

fn seat(cfg: &Value, provider: &str, for_picker: bool) -> bool {
    let configured = |row: &Value| s(row, "provider") == provider;
    let routes = &cfg["routes"]["subscription"];
    configured(routes)
        || routes
            .as_array()
            .is_some_and(|list| list.iter().any(configured))
        || ((for_picker || super::pool_mode(cfg))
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
    for_picker: bool,
) -> Option<(Transport, bool)> {
    let free_only = cfg["fallback_free_only"] == true;
    match provider {
        "openai-codex" if seat(cfg, provider, for_picker) => Some((Transport::Codex, true)),
        "anthropic" | "claude-code"
            if (seat(cfg, "anthropic", for_picker) || seat(cfg, "claude-code", for_picker))
                && !super::anthropic_direct(cfg)
                && model.starts_with("claude-")
                && !model.contains('/') =>
        {
            let worker = claude_worker::config(cfg);
            let pin = s(&worker, "model");
            (pin.is_empty() || pin == model).then_some((Transport::ClaudeCode, true))
        }
        "opencode-go" | "opencode-console"
            if seat(cfg, provider, for_picker)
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

fn direct_enabled(cfg: &Value) -> bool {
    cfg["orchestration"]["catalog"]
        .get("enabled")
        .map_or(true, |enabled| enabled == true)
}

/// `direct_id` restricts an explicit direct request, not the targets of an Auto profile.
pub(super) fn targets(cfg: &Value, key: &str, direct_id: Option<&str>) -> BTreeMap<String, Target> {
    catalog_targets(cfg, key, direct_id, false, false)
}

pub(super) fn subscription_picker(cfg: &Value, key: &str) -> BTreeMap<String, Target> {
    catalog_targets(cfg, key, None, true, false)
}

pub(super) fn fixed_auto_targets(cfg: &Value, key: &str) -> BTreeMap<String, Target> {
    catalog_targets(cfg, key, None, false, true)
}

fn catalog_targets(
    cfg: &Value,
    key: &str,
    direct_id: Option<&str>,
    for_picker: bool,
    fixed_auto: bool,
) -> BTreeMap<String, Target> {
    let policy = &cfg["orchestration"]["catalog"];
    if (direct_id.is_some() && !direct_enabled(cfg))
        || policy.get("enabled").is_some_and(|v| !v.is_boolean())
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
        if direct_id.is_some_and(|only| only != id) || split_id(&id) != Some((provider, model)) {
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
            let (mut transport, mut subscription) =
                transport(cfg, provider, model, allowed, free, for_picker)?;
            if fixed_auto
                && matches!(transport, Transport::Codex)
                && cfg["fallback_free_only"] != true
                && providers::effective(provider) == Some("openai-api")
            {
                transport = Transport::OpenAi;
                subscription = false;
            }
            if for_picker && !subscription {
                return None;
            }
            if !*readiness.entry(provider.to_owned()).or_insert_with(|| {
                if fixed_auto && matches!(transport, Transport::ClaudeCode) {
                    // The worker preflight owns sign-in and spawn classification.
                    super::claude_worker_ready(cfg)
                } else {
                    ready(transport, cfg, key)
                }
            }) {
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
    req: Option<&crate::api::server::Req>,
    scoped: Option<&crate::access::client_tokens::Client>,
) -> Result<Value, &'static str> {
    let query = |name| req.and_then(|req| req.q1(name));
    let provider = query("provider");
    let tools = match query("tools").as_deref() {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => return Err("tools must be true or false"),
    };
    let vision = match query("input_modality").as_deref() {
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
    let inherited = scoped.map_or(true, |c| c.unrestricted_models());
    if inherited && accepts("routewise", true, true) {
        data.push(entry("auto", "routewise", true, true, None));
    }
    let profiles: BTreeMap<_, _> = cfg["orchestration"]["profiles"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| {
            provider.as_deref().map_or(true, |p| p == "routewise")
                && scoped.map_or(true, |c| c.allows(id))
        })
        .filter_map(|(id, _)| enabled_profile(cfg, id).map(|profile| (id, profile)))
        .collect();
    let show_direct = direct_enabled(cfg) && provider.as_deref() != Some("routewise");
    let scoped_auto = !inherited && scoped.is_some_and(|c| c.allows("auto"))
        && provider.as_deref().map_or(true, |p| p == "routewise");
    if show_direct || !profiles.is_empty() || scoped_auto {
        let targets = targets(cfg, key, None);
        let relevant = |m: &Target| {
            scoped.map_or(true, |c| c.allows(&m.id))
                && (scoped_auto
                    || (show_direct && provider.as_deref().map_or(true, |p| p == m.provider))
                    || profiles.values().any(|p| profile_allows(p, &m.id)))
        };
        let account = if targets
            .values()
            .any(|m| m.provider == "openrouter" && relevant(m))
        {
            openrouter_account(key, query("refresh").as_deref() == Some("1")).ok()
        } else {
            None
        };
        let eligible: Vec<_> = targets
            .into_values()
            .filter(relevant)
            .filter_map(|mut m| {
                if m.provider == "openrouter" {
                    let row = account
                        .as_ref()?
                        .as_array()?
                        .iter()
                        .find(|r| openrouter_caps(r, &m))?;
                    narrow_openrouter(row, &mut m);
                }
                Some(m)
            })
            .collect();
        if scoped_auto
            && eligible
                .iter()
                .any(|m| accepts("routewise", m.tools, m.vision))
        {
            let tools = eligible.iter().any(|m| m.tools);
            let vision = eligible.iter().any(|m| m.vision);
            data.push(entry("auto", "routewise", tools, vision, None));
        }
        for (id, profile) in profiles {
            let mut members = eligible
                .iter()
                .filter(|m| {
                    profile_allows(profile, &m.id) && accepts("routewise", m.tools, m.vision)
                })
                .peekable();
            if members.peek().is_some() {
                let (tools, vision) =
                    members.fold((false, false), |(t, v), m| (t || m.tools, v || m.vision));
                data.push(entry(id, "routewise", tools, vision, None));
            }
        }
        if show_direct {
            data.extend(
                eligible
                    .iter()
                    .filter(|m| accepts(&m.provider, m.tools, m.vision))
                    .map(|m| entry(&m.id, &m.provider, m.tools, m.vision, m.context)),
            );
        }
    }
    Ok(json!({"object":"list","data":data}))
}

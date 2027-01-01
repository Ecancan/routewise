//! Session-only configuration control plane. These records are policy inputs,
//! not inference credentials and not permissions conveyed by request metadata.

use crate::api::server::{App, Req, Sink};
use crate::{
    access::dashboard_users,
    api::management,
    {util},
    routing::validate,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

type Object = Map<String, Value>;
type Check<T = ()> = Result<T, &'static str>;
const SECTIONS: [&str; 6] = ["catalog", "profiles", "agents", "workflows", "scheduler", "clients"];
const OWNED: [&str; 3] = ["agents", "workflows", "clients"];
const PROFILES: [&str; 7] = ["auto-fast", "auto-quality", "auto-economy", "auto-coding", "auto-reasoning", "auto-worker", "auto-orchestrator"];
pub(crate) const MAX_BODY: usize = 256 * 1024;
const MAX_RULE: usize = 16 * 1024;
const MAX_VERSIONS: usize = 64;
const MAX_STATE: usize = 8 * 1024 * 1024;

pub(crate) const API_PREFIX: &str = "/api/orchestration";
pub(crate) const LEGACY_API_PREFIX: &str = "/api/swarm";

pub(crate) fn route_tail(path: &str) -> Option<&str> {
    [API_PREFIX, LEGACY_API_PREFIX].into_iter().find_map(|prefix| {
        path.strip_prefix(prefix).filter(|tail| tail.is_empty() || tail.starts_with('/'))
    })
}

pub(crate) fn identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn direct_model(s: &str) -> bool {
    let Some((provider, rest)) = s.split_once('/') else { return false };
    identifier(provider) && s.len() <= 256 && rest.split('/').all(|p| {
        !p.is_empty() && !matches!(p, "." | "..") && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:@+".contains(&b))
    })
}

fn object(v: &Value) -> Check<&Object> {
    v.as_object().ok_or("JSON object required")
}

fn fields(o: &Object, allowed: &[&str]) -> Check {
    if o.keys().any(|k| !allowed.contains(&k.as_str())) { return Err("unknown field"); }
    Ok(())
}

fn string<'a>(v: &'a Value, key: &str) -> Check<&'a str> {
    v.get(key).and_then(Value::as_str).ok_or("missing or invalid string field")
}

fn required_bool(v: &Value, key: &str) -> Check {
    v.get(key).and_then(Value::as_bool).map(|_| ()).ok_or("missing or invalid boolean field")
}

fn entries(v: &Value, max: usize) -> Check<&Object> {
    let o = object(v)?;
    if o.len() > max { return Err("too many entries"); }
    Ok(o)
}

fn references(orchestration: &Value, v: &Value, section: &str, owner: &str) -> Check {
    let values = v.as_array().filter(|a| a.len() <= 128).ok_or("invalid reference list")?;
    let mut seen = HashSet::new();
    for value in values {
        let id = value.as_str().filter(|s| identifier(s)).ok_or("invalid reference ID")?;
        if !seen.insert(id) || !owned_by(&orchestration[section][id], owner) { return Err("invalid, duplicate or unavailable reference"); }
    }
    Ok(())
}

fn owned_by(value: &Value, owner: &str) -> bool {
    value.get("owner").and_then(Value::as_str) == Some(owner)
}

pub(crate) fn owns_records(cfg: &Value, owner: &str) -> bool {
    OWNED.iter().any(|section| {
        cfg["orchestration"][*section]
            .as_object()
            .is_some_and(|records| records.values().any(|r| owned_by(r, owner)))
    })
}

fn owner(v: &Value) -> Check<&str> {
    let email = string(v, "owner")?;
    if !dashboard_users::valid_email(email) || dashboard_users::normalize_email(&v["owner"]) != email {
        return Err("invalid owner");
    }
    Ok(email)
}

fn dag(orchestration: &Value, v: &Value) -> Check {
    fields(object(v)?, &["owner", "nodes", "edges"])?;
    let owner = owner(v)?;
    let nodes = entries(&v["nodes"], 128)?;
    if nodes.is_empty() { return Err("orchestration requires nodes"); }
    let mut incoming = HashMap::new();
    for (node, agent) in nodes {
        let id = agent.as_str().filter(|s| identifier(s)).ok_or("invalid agent ID")?;
        if !identifier(node) || !owned_by(&orchestration["agents"][id], owner) { return Err("invalid node or unavailable agent"); }
        incoming.insert(node.as_str(), 0usize);
    }
    let edges = v["edges"].as_array().filter(|a| a.len() <= 1024).ok_or("invalid edge list")?;
    let mut outgoing: HashMap<&str, HashSet<&str>> = HashMap::new();
    for edge in edges {
        let edge = edge.as_array().filter(|a| a.len() == 2).ok_or("invalid edge")?;
        let a = edge[0].as_str().filter(|a| nodes.contains_key(*a)).ok_or("invalid edge source")?;
        let b = edge[1].as_str().and_then(|b| incoming.get_key_value(b).map(|(key, _)| *key)).ok_or("invalid edge target")?;
        if !outgoing.entry(a).or_default().insert(b) { return Err("duplicate edge"); }
        *incoming.get_mut(b).expect("known node") += 1;
    }
    let mut ready: Vec<_> = incoming.iter().filter_map(|(&id, &n)| (n == 0).then_some(id)).collect();
    let mut visited = 0;
    while let Some(id) = ready.pop() {
        visited += 1;
        for &next in outgoing.get(id).into_iter().flatten() {
            let n = incoming.get_mut(next).expect("known node");
            *n -= 1;
            if *n == 0 { ready.push(next); }
        }
    }
    if visited != nodes.len() { return Err("orchestration must be acyclic"); }
    Ok(())
}

fn rule_content(v: &Value, field: &str) -> Check {
    let text = string(v, field)?;
    if text.trim().is_empty() || text.len() > MAX_RULE || text.contains('\0') { return Err("invalid rule content"); }
    Ok(())
}

fn agent(v: &Value, orchestration: &Value) -> Check {
    fields(object(v)?, &["owner", "role", "model", "rules"])?;
    owner(v)?;
    if !matches!(string(v, "role")?, "orchestrator" | "worker" | "reviewer") { return Err("invalid agent role"); }
    let model = string(v, "model")?;
    if model != "auto" && !PROFILES.contains(&model) && orchestration["profiles"].get(model).is_none() && !direct_model(model) { return Err("invalid model ID"); }
    let rules = v["rules"].as_array().filter(|a| !a.is_empty() && a.len() <= MAX_VERSIONS).ok_or("invalid rule history")?;
    for (i, rule) in rules.iter().enumerate() {
        fields(object(rule)?, &["version", "content"])?;
        if rule["version"].as_u64() != Some(i as u64 + 1) { return Err("invalid rule version"); }
        rule_content(rule, "content")?;
    }
    Ok(())
}

fn scheduler(v: &Value) -> Check {
    crate::application::orchestration_scheduler::SchedulerConfig::parse(v).map(|_|()).map_err(|_|"invalid scheduler policy")
}

/// Validates persisted data as well as HTTP candidates. Absent sections use defaults.
pub(crate) fn validate_config(cfg: &Value) -> Check {
    let Some(orchestration) = cfg.get("orchestration") else { return Ok(()); };
    let o = object(orchestration)?;
    fields(o, &SECTIONS)?;
    for (section, value) in o {
        match section.as_str() {
            "catalog" => {
                let catalog = object(value)?;
                fields(catalog, &["enabled", "allow", "deny"])?;
                if catalog.contains_key("enabled") { required_bool(value, "enabled")?; }
                for key in ["allow", "deny"] {
                    if let Some(list) = catalog.get(key) {
                        let list = list.as_array().filter(|a| a.len() <= 2048).ok_or("invalid catalog model list")?;
                        let mut seen = HashSet::new();
                        for id in list {
                            let id = id.as_str().filter(|id| direct_model(id)).ok_or("invalid catalog model ID")?;
                            if !seen.insert(id) { return Err("duplicate catalog model ID"); }
                        }
                    }
                }
            }
            "profiles" => for (id, profile) in entries(value, PROFILES.len() + 32)? {
                if id == "auto" {
                    fields(object(profile)?, &["enabled", "pools", "active_pool", "strategy"])?;
                    if profile["enabled"] != true { return Err("Default profile cannot be disabled"); }
                    if profile.get("strategy").is_some() && !PROFILES.contains(&string(profile, "strategy")?) {
                        return Err("invalid ranking strategy");
                    }
                } else if PROFILES.contains(&id.as_str()) {
                    fields(object(profile)?, &["enabled", "pools", "active_pool"])?;
                } else {
                    let slug = id.strip_prefix("auto-").ok_or("invalid custom profile ID")?;
                    if id.len() > 64 || slug.split('-').any(|part| part.is_empty() ||
                        !part.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())) {
                        return Err("invalid custom profile ID");
                    }
                    fields(object(profile)?, &["enabled", "pools", "active_pool", "strategy"])?;
                    if !PROFILES.contains(&string(profile, "strategy")?) { return Err("invalid ranking strategy"); }
                    string(profile, "active_pool")?;
                }
                required_bool(profile, "enabled")?;
                if let Some(pools) = profile.get("pools") {
                    for (pool_id, pool) in entries(pools, 32)? {
                        if pool_id.len() > 48 || !identifier(pool_id) || pool_id.eq_ignore_ascii_case("default") {
                            return Err("invalid profile pool ID");
                        }
                        fields(object(pool)?, &["name", "models"])?;
                        let name = string(pool, "name")?;
                        if name.trim().is_empty() || name.len() > 120 || name.chars().any(char::is_control) {
                            return Err("invalid profile pool name");
                        }
                        let models = pool["models"].as_array().filter(|a| !a.is_empty() && a.len() <= 2048)
                            .ok_or("profile pool requires 1–2048 models")?;
                        let mut seen = HashSet::new();
                        for model in models {
                            let id = model.as_str().filter(|id| direct_model(id)).ok_or("invalid profile pool model ID")?;
                            if !seen.insert(id) { return Err("duplicate profile pool model ID"); }
                        }
                    }
                }
                if profile.get("active_pool").is_some() {
                    let id = string(profile, "active_pool")?;
                    if profile["pools"].get(id).is_none() { return Err("active profile pool not found"); }
                }
            },
            "scheduler" => {
                scheduler(value)?;
                let known=crate::application::orchestration_runtime::providers(cfg);
                if value["providers"].as_object().is_some_and(|m|m.keys().any(|k|!known.contains(k))){return Err("unknown scheduler provider");}
            },
            _ => for (id, record) in entries(value, 256)? {
                if !identifier(id) { return Err("invalid record ID"); }
                match section.as_str() {
                    "agents" => agent(record, orchestration)?,
                    "workflows" => dag(orchestration, record)?,
                    "clients" => {
                        fields(object(record)?, &["owner", "enabled", "agents", "workflows", "integration"])?;
                        let email = owner(record)?;
                        required_bool(record, "enabled")?;
                        if let Some(v) = record.get("integration") {
                            if !matches!(v.as_str(), Some("hermes" | "opencode" | "codex" | "claude")) {
                                return Err("unknown client integration");
                            }
                        }
                        for k in ["agents", "workflows"] {
                            if let Some(ids) = record.get(k) { references(orchestration, ids, k, email)?; }
                        }
                    }
                    _ => unreachable!(),
                }
            },
        }
    }
    if serde_json::to_vec(orchestration).map_err(|_| "invalid orchestration config")?.len() > MAX_STATE { return Err("orchestration config too large"); }
    Ok(())
}

fn view(orchestration: &Value, section: &str, user: &str) -> Value {
    let v = &orchestration[section];
    if OWNED.contains(&section) {
        Value::Object(v.as_object().into_iter().flatten().filter(|(_, r)| owned_by(r, user))
            .map(|(id, r)| (id.clone(), r.clone())).collect())
    } else {
        v.as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}))
    }
}

fn record(section: &str, previous: &Value, mut body: Value, user: &str) -> Check<Value> {
    if object(&body)?.contains_key("owner") { return Err("owner is assigned by the server"); }
    if section == "agents" {
        fields(object(&body)?, &["role", "model", "rule"])?;
        let rule = object(&body)?.get("rule").cloned();
        let mut rules = previous["rules"].as_array().cloned().unwrap_or_default();
        if let Some(rule) = rule {
            rule_content(&body, "rule")?;
            body.as_object_mut().expect("validated object").remove("rule");
            if rules.last().and_then(|r| r.get("content")) != Some(&rule) {
                if rules.len() >= MAX_VERSIONS { return Err("rule history limit reached"); }
                rules.push(json!({"version": rules.len() + 1, "content": rule}));
            }
        }
        body["rules"] = json!(rules);
    }
    body["owner"] = json!(user);
    Ok(body)
}

pub(crate) fn handle(app: &App, req: &Req, sink: &Sink, tail: &str) {
    use crate::application::orchestration_compat as compat;
    if !management::local_request(app, req) { return sink.error(403, "same-origin host required"); }
    if let Some(id) = tail.strip_prefix("/runs/").filter(|id| identifier(id)) {
        if let Some(key) = crate::access::client_tokens::authenticate(req) {
            if !matches!(req.method.as_str(), "GET" | "PUT") { return sink.error(405,"Method not allowed"); }
            let body = if req.method == "PUT" {
                if req.body.len() > MAX_BODY { return sink.error(413,"Invalid request size"); }
                match serde_json::from_slice::<Value>(&req.body) {
                    Ok(v) if v.is_object() => v,
                    _ => return sink.error(400,"JSON object required"),
                }
            } else { Value::Null };
            return app.dag.panel(&app.cfg()["orchestration"], &key.owner, Some(id), &req.method, body, sink, false, Some(&key));
        }
    }
    if management::session_user(app, req).is_none() { return sink.error(401, "Sign in to continue"); }
    if tail == "/options" {
        if req.method != "GET" { return sink.error(405, "method not allowed"); }
        let Some(user) = management::session_user(app, req) else { return sink.error(401, "Sign in to continue"); };
        if !management::ready_account(&user) { return sink.error(403, "Change your password to continue"); }
        let cfg = app.cfg();
        let administrator = user == dashboard_users::administrator_email();
        let models = crate::routing::pool::load_matrix(&crate::application::proxy::matrix_path(&cfg))
            .unwrap_or_default().iter().filter_map(|row| {
                let id = format!("{}/{}", row["provider"].as_str()?, row["model"].as_str()?);
                direct_model(&id).then_some(id)
            }).collect::<std::collections::BTreeSet<_>>();
        let subscription_candidates = if administrator {
            crate::application::proxy::fixed_subscription_candidates(&cfg, &app.key())
        } else { Vec::new() };
        return sink.send_json(200, &json!({"models": models, "administrator": administrator, "subscription_candidates": subscription_candidates}));
    }
    let legacy = req.route().starts_with(LEGACY_API_PREFIX);
    if tail == "/monitor" {
        if req.method!="GET" {return sink.error(405,"method not allowed");}
        let Some(user)=management::session_user(app,req) else{return sink.error(401,"Sign in to continue")};
        if !management::ready_account(&user){return sink.error(403,"Change your password to continue");}
        return app.runtime.monitor(&user,sink,legacy);
    }
    let (section, id) = match tail.strip_prefix('/') {
        None => (None, None),
        Some(tail) => {
            let (section, id) = tail.split_once('/').map_or((tail, None), |(s, id)| (s, Some(id)));
            let section = if section == "orchestrations" { "workflows" } else { section };
            if section != "runs" && (!SECTIONS.contains(&section) || id.is_some_and(|id| !identifier(id) || !OWNED.contains(&section))) {
                return sink.error(404, "not found");
            }
            (Some(section), id)
        }
    };
    if !matches!(req.method.as_str(), "GET" | "PUT" | "DELETE") { return sink.error(405, "method not allowed"); }
    let writing = req.method != "GET";
    if writing && req.header("Origin").is_empty() { return sink.error(403, "Origin required"); }
    let mut body = if req.method == "PUT" {
        if req.body.len() > MAX_BODY { return sink.error(413, "invalid request size"); }
        if !req.header("Content-Type").split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json") {
            return sink.error(415, "application/json required");
        }
        match serde_json::from_slice::<Value>(&req.body) {
            Ok(v) if v.is_object() => v,
            _ => return sink.error(400, "JSON object required"),
        }
    } else { Value::Null };
    // Serialize against legacy writers, and recheck the session after waiting.
    let Ok(_guard) = app.lock.lock() else { return sink.error(500, "configuration unavailable"); };
    let Some(user) = management::session_user(app, req) else { return sink.error(401, "Sign in to continue"); };
    if !management::ready_account(&user) { return sink.error(403, "Change your password to continue"); }
    if !management::local_request(app, req) { return sink.error(403, "same-origin host required"); }
    if let Err(e) = compat::request(section, &mut body) { return sink.error(400, e); }
    let mut cfg = app.cfg();
    let orchestration = &cfg["orchestration"];
    if section == Some("runs") {
        if id.is_some_and(|id| !id.split('/').all(identifier)) {return sink.error(404,"not found");}
        return app.dag.panel(orchestration, &user, id, &req.method, body, sink, legacy, None);
    }
    if !writing {
        let mut data = match (section, id) {
            (None, _) => Value::Object(SECTIONS.iter().map(|s| ((*s).into(), view(orchestration, s, &user))).collect()),
            (Some(s), None) => view(orchestration, s, &user),
            (Some(s), Some(id)) if owned_by(&orchestration[s][id], &user) => orchestration[s][id].clone(),
            _ => return sink.error(404, "not found"),
        };
        if legacy { compat::response(section, id.is_some(), &mut data); }
        return sink.send_json(200, &data);
    }
    let Some(section) = section else { return sink.error(405, "method not allowed"); };
    let deleting = req.method == "DELETE";
    let (status, mut result) = if let Some(id) = id {
        let previous = &orchestration[section][id];
        let exists = !previous.is_null();
        if (exists && !owned_by(previous, &user)) || (deleting && !exists) {
            return sink.error(404, "not found");
        }
        if deleting {
            cfg["orchestration"][section].as_object_mut().expect("validated section").remove(id);
            (200, json!({"status": "deleted"}))
        } else {
            let value = match record(section, previous, body, &user) { Ok(v) => v, Err(e) => return sink.error(400, e) };
            cfg["orchestration"][section][id] = value.clone();
            (if exists { 200 } else { 201 }, value)
        }
    } else if OWNED.contains(&section) {
        return sink.error(405, "record ID required");
    } else {
        if user != dashboard_users::administrator_email() { return sink.error(403, "Instance administrator required"); }
        let value = if deleting { json!({}) } else { body };
        cfg["orchestration"][section] = value.clone();
        (200, value)
    };
    if let Err(e) = validate::validate(&cfg) { return sink.error(400, &e); }
    // Acquire the publication guard before attempting persistence. Neither
    // routing readers nor another writer can see an uncommitted candidate.
    let Ok(mut current) = app.cfg.write() else { return sink.error(500, "configuration unavailable"); };
    if util::atomic_json(&app.config_path, &cfg).is_err() { return sink.error(500, "configuration write failed"); }
    *current = cfg;
    if legacy { compat::response(Some(section), id.is_some(), &mut result); }
    sink.send_json(status, &result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_rejects_unknown_types_and_checks_defaults() {
        assert!(scheduler(&json!({})).is_ok());
        assert!(scheduler(&json!({"agent": {"max_cost_microusd": 0}})).is_ok());
        assert!(scheduler(&json!({"max_concurrent": 1})).is_err());
        assert!(scheduler(&json!({"max_concurrent": 1, "root_reserve": 0})).is_ok());
        assert!(scheduler(&json!({"providers": {"test": {"requests_per_minute": 0}}})).is_err());
        assert!(scheduler(&json!({"orchestration": null})).is_err());
    }

    #[test]
    fn dag_requires_same_owner_and_rejects_cycles() {
        let orchestration = json!({"agents": {"a": {"owner":"a@example.test"}}});
        let mut graph = json!({"owner":"a@example.test", "nodes":{"a":"a","b":"a"}, "edges":[["a","b"]]});
        assert!(dag(&orchestration, &graph).is_ok());
        graph["owner"] = json!("b@example.test");
        assert!(dag(&orchestration, &graph).is_err());
        graph["owner"] = json!("a@example.test");
        graph["edges"] = json!([["a", "b"], ["b", "a"]]);
        assert!(dag(&orchestration, &graph).is_err());
    }
}

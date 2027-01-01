//! Exact-model inference for direct, profile and fixed priority routes.
use super::admission;
use super::orchestration_catalog::{self, Target, Transport};
use super::{
    elapsed_ms, error_class, record_inference, request_context, s, sse_line, stream_chunks, App,
    Failure, Images, Kind, Request, Sink, Turn,
};
use crate::{
    access::{auth_health, credentials::{self, Api}},
    upstream::apikey,
    upstream::{claude_worker, codex, custom, go},
    routing::pool,
    {util},
};
use serde_json::{json, Value};
use crate::upstream::inference::{self, Response};
use std::time::Instant;

const FIELDS: &[&str] = &[
    "messages",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "stop",
    "seed",
    "stream",
    "stream_options",
    "frequency_penalty",
    "presence_penalty",
    "response_format",
    "logit_bias",
    "logprobs",
    "top_logprobs",
    "reasoning_effort",
    "n",
];

fn validate(body: &Value, target: &Target, client_only: bool) -> Result<(), &'static str> {
    let tool_history = super::messages(body).iter().any(|m| {
        matches!(s(m, "role"), "tool" | "function")
            || !m["tool_calls"].is_null()
            || !m["function_call"].is_null()
    });
    if matches!(target.transport, Transport::ClaudeCode) && client_only {
        return Err(claude_worker::CLIENT_ONLY);
    }
    if !target.tools
        && (super::tools_required(body) || tool_history || util::truthy(&body["functions"]))
    {
        return Err("Model does not support client tools");
    }
    if !body["functions"].is_null() || !body["function_call"].is_null() {
        return Err("Use tools and tool_choice instead of legacy functions");
    }
    if !(body["modalities"].is_null() || body["modalities"] == json!(["text"]))
        || !body["audio"].is_null()
        || super::messages(body).iter().any(|m| {
            m["content"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|part| !matches!(s(part, "type"), "text" | "image_url"))
        })
    {
        return Err("Unsupported chat modality");
    }
    let images = Images::new(body);
    if images.required()
        && (!target.vision
            || (matches!(
                target.transport,
                Transport::AnthropicApi | Transport::ClaudeCode
            ) && !images.inline))
    {
        return Err("Model or transport does not support this image input");
    }
    for name in ["max_tokens", "max_completion_tokens"] {
        if !body[name].is_null() && !body[name].as_u64().is_some_and(|n| n > 0) {
            return Err("Output token limit must be a positive integer");
        }
    }
    let context = body["max_completion_tokens"].as_u64().map_or_else(
        || request_context(body),
        |limit| crate::routing::vision::context(body) + limit as f64,
    );
    if target.context.is_some_and(|limit| context > limit as f64) {
        return Err("Request exceeds the model context limit");
    }
    if (!body["n"].is_null() && body["n"] != 1)
        || (!body["stream"].is_null() && !body["stream"].is_boolean())
    {
        return Err("Expected n=1 and a boolean stream flag");
    }
    Ok(())
}

fn observe_model(expected: &str, value: &Value, actual: &mut String) -> Result<(), Failure> {
    if let Some(model) = value.as_str().filter(|v| !v.is_empty()) {
        // Upstream's own model identity is ledger data, never client-facing.
        if model.len() <= 250
            && orchestration_catalog::split_id(&format!("model/{model}")).is_some()
        {
            *actual = model.to_owned();
        }
        if model != expected {
            return Err(Failure::runtime(
                "Upstream did not serve the requested model",
            ));
        }
    }
    Ok(())
}

fn write(sink: &Sink, data: Vec<u8>) -> Result<(), Failure> {
    sink.write(data)
        .map_err(|_| Failure::new("BrokenPipeError", Kind::Connection, "client disconnected"))
}

// Only validated upstream events enter the exact-model client stream.
fn relay_frame(
    mut frame: Value, expected: &str, id: &str, sink: &Sink,
    actual: &mut String, usage: &mut Option<Value>,
) -> Result<(), Failure> {
    if frame["usage"].is_object() { *usage = Some(frame["usage"].clone()); }
    let Some(choices) = frame["choices"].as_array() else { return Ok(()); };
    if !choices.is_empty() && frame["model"].as_str().is_none_or(str::is_empty) {
        return Err(inference::incomplete());
    }
    observe_model(expected, &frame["model"], actual)?;
    frame["model"] = json!(id);
    frame["object"] = json!("chat.completion.chunk");
    sink.open_sse(200);
    write(sink, sse_line(&frame))
}

struct Attempt<'a> {
    target: &'a Target,
    cfg: &'a Value,
    body: Value,
    stream: bool,
    sink: &'a Sink,
}

impl Attempt<'_> {
    fn run(
        &mut self,
        key: &str,
        turn: &Turn,
        actual: &mut String,
        usage: &mut Option<Value>,
    ) -> Result<Option<Value>, Failure> {
        let target = self.target;
        let (model, provider) = (target.model.as_str(), target.provider.as_str());
        let mut expected = model;
        let seconds = inference::seconds(self.cfg);
        let payload = match target.transport {
            Transport::OpenAi | Transport::OpenRouter | Transport::Custom => {
                let (base, key) = match target.transport {
                    Transport::OpenAi => {
                        if let Some(limit) = self
                            .body
                            .as_object_mut()
                            .and_then(|o| o.remove("max_tokens"))
                        {
                            self.body
                                .as_object_mut()
                                .expect("request object")
                                .entry("max_completion_tokens")
                                .or_insert(limit);
                        }
                        (
                            credentials::base_url(Api::OpenAi),
                            credentials::key(Api::OpenAi),
                        )
                    }
                    Transport::OpenRouter => {
                        let base = credentials::base_url(Api::OpenRouter);

                        self.body["provider"] =
                            json!({"allow_fallbacks":false,"require_parameters":true});
                        if target.free {
                            self.body["provider"]["max_price"] =
                                json!({"prompt":0,"completion":0,"request":0});
                        }
                        (base, key.to_owned())
                    }
                    Transport::Custom => {
                        let entry = custom::find(self.cfg, provider)
                            .filter(custom::enabled)
                            .ok_or_else(|| Failure::runtime("Custom transport unavailable"))?;
                        (
                            custom::clean_base_url(s(&entry, "base_url"))
                                .ok_or_else(|| Failure::runtime("Invalid custom transport"))?,
                            credentials::custom_key(provider),
                        )
                    }
                    _ => unreachable!(),
                };
                if key.is_empty() && !matches!(target.transport, Transport::Custom) {
                    return Err(Failure::runtime("Direct credential unavailable"));
                }
                let url = format!("{base}/chat/completions");
                let req = Request::new(&url, 180.0).no_redirects();
                let req = if key.is_empty() {
                    req
                } else {
                    req.bearer(&key)
                };
                if self.stream {
                    self.body["stream_options"] = json!({"include_usage": true});
                    match inference::post_sse(&req, &self.body, seconds)? {
                        Response::Json(value) => value,
                        Response::Sse(mut stream) => {
                            turn.flow.streaming();
                            while let Some(frame) = stream.next_event()? {
                                turn.flow.observe(&frame);
                                relay_frame(frame, model, &target.id, self.sink, actual, usage)?;
                            }
                            return Ok(None);
                        }
                    }
                } else {
                    self.body.as_object_mut().expect("request object").remove("stream_options");
                    inference::post_json(&req, &self.body, seconds)?
                }
            }
            Transport::Codex | Transport::ClaudeCode => {
                let claude = matches!(target.transport, Transport::ClaudeCode);
                let key = if claude {
                    "claude-code"
                } else {
                    "openai-codex"
                };
                if let Some(path) = crate::upstream::acp::select(self.cfg, key, &self.body)? {
                    crate::upstream::acp::complete_inference(&path, &self.body, model, seconds)?
                } else if claude {
                    claude_worker::complete_exact(&self.body, model, &turn.sid, self.cfg)?
                } else {
                    codex::complete_inference(&self.body, model, &turn.sid, true, seconds)?
                }
            }
            Transport::Go => {
                expected = model.strip_prefix("opencode-go/").unwrap_or(model);
                if self.stream {
                    let Some(value) = go::stream_inference(&self.body, expected, seconds, |frame| {
                        turn.flow.observe(&frame);
                        relay_frame(frame, expected, &target.id, self.sink, actual, usage)
                    })? else { return Ok(None); };
                    value
                } else {
                    go::complete_inference(&self.body, expected, seconds)?
                }
            }
            Transport::AnthropicApi => {
                expected = model.strip_prefix("anthropic/").unwrap_or(model);
                apikey::anthropic_inference(&self.body, model, true, seconds)?
            }
        };
        let observed = if matches!(target.transport, Transport::ClaudeCode) {
            &payload["_execution_model"]
        } else {
            &payload["model"]
        };
        turn.flow.observe(&payload);
        *usage = if matches!(target.transport, Transport::AnthropicApi) {
            payload.get("_provider_usage")
        } else {
            payload.get("usage")
        }
        .cloned();
        if observed.as_str().filter(|v| !v.is_empty()).is_none() {
            return Err(Failure::runtime("Missing upstream model identity"));
        }
        observe_model(expected, observed, actual)?;
        let mut reply = super::subscription_payload(payload)?;
        reply["model"] = json!(target.id);
        if let Some(object) = reply.as_object_mut() {
            object.remove("_execution_model");
            object.remove("_configured_model");
            object.remove("_provider_usage");
        }
        if matches!(target.transport, Transport::Codex | Transport::ClaudeCode) {
            let u = &reply["usage"];
            let n = |k: &str| u[k].as_i64().unwrap_or(0);
            let prompt = u["prompt_tokens"].as_i64().unwrap_or_else(|| {
                n("input_tokens")
                    .saturating_add(n("cache_read_tokens"))
                    .saturating_add(n("cache_write_tokens"))
            });
            let completion = n("completion_tokens");
            reply["usage"] = json!({"prompt_tokens":prompt,"completion_tokens":completion,
                "total_tokens":u["total_tokens"].as_i64().unwrap_or_else(|| prompt.saturating_add(completion))});
        }
        Ok(Some(reply))
    }
}

fn execution_provider(target: &Target) -> &str {
    match target.transport {
        Transport::ClaudeCode => "claude-code",
        Transport::OpenAi => "openai-api",
        Transport::AnthropicApi => "anthropic-api",
        _ => &target.provider,
    }
}

fn configured_routes(cfg: &Value) -> &[Value] {
    let configured = &cfg["routes"]["subscription"];
    configured
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(configured))
}

// Older API-only installations use the subscription field for metered endpoints.
// Preserve their existing path; never relax a mixed subscription list.
fn fixed_order(cfg: &Value) -> bool {
    cfg["routing_mode"] == "legacy"
        && configured_routes(cfg).iter().any(|route| {
            let provider = s(route, "provider");
            !provider.is_empty() && subscription_id(cfg, provider)
        })
}

fn subscription_id(cfg: &Value, provider: &str) -> bool {
    if custom::is_custom_id(provider) {
        custom::find(cfg, provider).is_some_and(|entry| custom::billing(&entry) == "subscription")
    } else {
        !matches!(provider, "openai-api" | "anthropic-api" | "openrouter")
    }
}

pub(super) fn subscription_retry(cfg: &Value, provider: &str) -> bool {
    subscription_id(cfg, provider) && crate::upstream::providers::effective(provider).is_none()
}

pub(super) fn fixed_policy_changed(before: &Value, after: &Value) -> bool {
    [
        "orchestration",
        "routes",
        "routing_mode",
        "pool",
        "acp",
        "claude_worker",
        "custom_providers",
        "fallback_free_only",
        "anthropic_direct",
    ]
    .iter()
    .any(|&field| before[field] != after[field])
}

pub(super) fn active_auto_pool(cfg: &Value) -> bool {
    cfg["orchestration"]["profiles"]["auto"].get("active_pool").is_some()
}

pub(super) fn fixed_auto(cfg: &Value) -> bool {
    if cfg["routing_mode"] != "legacy" {
        return false;
    }

    // Only an absent Matrix permits old unconstrained configs to use legacy Auto.
    active_auto_pool(cfg)
        || (fixed_order(cfg)
            && !std::fs::metadata(super::matrix_path(cfg))
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound))
}

fn fixed_available(cfg: &Value, candidates: Vec<(Target, String)>) -> Vec<(Target, String)> {
    if candidates.is_empty() {
        return candidates;
    }
    let mut providers: Vec<_> = candidates.iter().map(|(t, _)| t.provider.clone()).collect();
    providers.sort_unstable();
    providers.dedup();
    let limits = super::real_limits(120.0, &providers);
    let health = auth_health::load();
    let settings = pool::settings(cfg);
    let now = util::now();
    candidates
        .into_iter()
        .filter(|(t, credential)| {
            let used = pool::window_pressure(limits.get(&t.provider), now).0;
            (t.subscription
                || t.provider == "openai-codex" && matches!(t.transport, Transport::OpenAi))
                && pool::pool_family_ok(super::pool_provider(&t.provider), &t.model)
                && !pool::hard_limited(&settings, used)
                && (!t.subscription || auth_health::is_available(credential, &health))
                && auth_health::is_available(execution_provider(t), &health)
        })
        .collect()
}

pub(crate) fn fixed_subscription_candidates(cfg: &Value, key: &str) -> Vec<Value> {
    let profile = &cfg["orchestration"]["profiles"]["auto"];
    let candidates = orchestration_catalog::subscription_picker(cfg, key)
        .into_values()
        .filter(|t| orchestration_catalog::profile_allows(profile, &t.id))
        .filter(|t| {
            let probe = json!({"messages":[{"role":"user","content":"text"}]});
            crate::upstream::acp::select(cfg, execution_provider(t), &probe).is_ok()
        })
        .map(|t| {
            let credential = configured_routes(cfg)
                .iter()
                .find(|route| route["provider"] == t.provider && route["model"] == t.model)
                .and_then(|route| route["credential"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| super::pool_credential(cfg, &t.provider));
            (t, credential)
        })
        .collect();
    fixed_available(cfg, candidates).into_iter().map(|(t, credential)| {
        json!({"provider":t.provider,"model":t.model,"credential":credential})
    }).collect()
}

fn fixed_targets(
    cfg: &Value,
    targets: &mut std::collections::BTreeMap<String, Target>,
) -> Vec<(Target, String)> {
    let ordered = configured_routes(cfg)
        .iter()
        .filter_map(|route| {
            let provider = s(route, "provider");
            let model = s(route, "model");
            let credential = util::str_or(route, "credential", provider);
            let id = format!("{provider}/{model}");
            targets.remove(&id).map(|t| (t, credential.to_owned()))
        })
        .collect();
    fixed_available(cfg, ordered)
}

fn fixed_budget(
    app: &App,
    cfg: &Value,
    turn: &Turn,
    body: &Value,
    sink: &Sink,
    key: &str,
) -> Result<(), Failure> {
    let budget = &cfg["routes"]["budget"];
    let mut decision = json!({"route":"budget", "provider":budget["provider"], "model":budget["model"],
        "reason":"all_subscriptions_unavailable", "model_reason":"fixed_priority_exhausted"});
    let images = Images::new(body);
    fixed_budget_eligible(cfg, key)?;
    if cfg["fallback_free_only"] == true {
        decision = super::free_fallback(body, &decision, cfg, key, &mut |_| {}, Some(&turn.flow))?;
    } else if decision["provider"] == "openrouter" {
        let (model, reason) = super::select_upstream(
            &images.prompt(String::new()),
            &decision,
            cfg,
            key,
            super::tools_required(body),
            &images,
            &mut |_| {},
            Some(&turn.flow),
        )?;
        decision["model"] = json!(model);
        decision["model_reason"] = json!(reason);
    } else {
        return Err(Failure::runtime("No eligible budget fallback"));
    }
    turn.flow.fallback(
        s(&decision, "provider"),
        s(&decision, "model"),
        "budget",
        s(&decision, "reason"),
    );
    let mut outbound = body.clone();
    if let Some(obj) = outbound.as_object_mut() {
        for field in ["models", "route", "plugins", "transforms", "provider"] {
            obj.remove(field);
        }
    }
    super::execute_auto(app, cfg, key, &outbound, turn, sink, decision, false)
}

pub(super) fn fixed_budget_eligible(cfg: &Value, key: &str) -> Result<(), Failure> {
    if key.is_empty() {
        return Err(Failure::runtime("No available budget credential"));
    }
    if cfg["fallback_free_only"] != true
        && !super::router::openrouter_balance(key).is_ok_and(|balance| balance >= super::router::minimum_balance(cfg))
    {
        return Err(Failure::runtime("No available budget credit"));
    }
    Ok(())
}

fn canonical(id: &str) -> String {
    id.rsplit('/')
        .next()
        .unwrap_or(id)
        .trim_end_matches(":free")
        .to_ascii_lowercase()
}
fn score(profile: &str, t: &Target) -> f64 {
    let row = &t.row;
    let q = |k: &str| {
        row["quality"][k]
            .as_f64()
            // A missing benchmark is weaker evidence than a measured specialty.
            .or_else(|| row["quality"]["general"].as_f64().map(|v| v * 0.4))
            .unwrap_or(0.)
    };
    let cost = if t.free {
        0.
    } else {
        row["quota_cost"].as_f64().unwrap_or(1.).max(0.)
    };
    let speed = row["latency_ms"]
        .as_f64()
        .map_or(1. / (1. + cost), |ms| 1000. / (1000. + ms.max(0.)));
    match profile {
        "auto-fast" => speed,
        "auto-economy" => -cost + q("general") * 0.001,
        "auto-coding" => q("coding"),
        "auto-reasoning" => q("reasoning"),
        "auto-worker" => 0.55 * q("agentic") + 0.25 * q("coding") + 0.2 * speed - 0.15 * cost,
        "auto-orchestrator" => {
            0.5 * q("reasoning")
                + 0.3 * q("agentic")
                + 0.2 * q("general")
                + if t.tools { 0.1 } else { 0. }
        }
        _ => q("general"),
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn chat(
    app: &App,
    cfg: &Value,
    turn: &Turn,
    body: &Value,
    requested: &str,
    client_only: bool,
    sink: &Sink,
    scope: Option<&crate::application::orchestration_runtime::Scope>,
    subscription: bool,
    mut child: Option<&mut crate::application::orchestration_dag::Child>,
    managed: Option<(&crate::access::client_tokens::Client, Option<&crate::api::server::Req>)>,
    classified: Option<&Value>,
) -> Result<(), Failure> {
    let key = app.key();
    let profile = if requested == "auto" {
        match scope.map(|r| r.role.as_str()) {
            Some("worker") => "auto-worker",
            Some("orchestrator") => "auto-orchestrator",
            Some("reviewer") => "auto-reasoning",
            _ => "auto-quality",
        }
    } else {
        requested
    };
    let named = orchestration_catalog::enabled_profile(cfg, requested);
    let metered_pool = named.is_some_and(|p| {
        p["active_pool"]
            .as_str()
            .and_then(|id| p["pools"][id]["models"].as_array())
            .is_some_and(|models| {
                !models.is_empty()
                    && models.iter().all(|id| {
                        id.as_str()
                            .and_then(|id| id.split_once('/'))
                            .is_some_and(|(provider, _)| !subscription_id(cfg, provider))
                    })
            })
    });
    let fixed = if requested == "auto" {
        classified.is_some() || fixed_auto(cfg)
    } else {
        fixed_order(cfg) && named.is_some() && !metered_pool
    };
    if fixed && classified.is_none() {
        crate::routing::matrix::maybe_refresh(cfg, &key);
    }
    let policy = if fixed && requested == "auto" {
        cfg["orchestration"]["profiles"].get("auto")
    } else {
        named
    };
    // Only borrow the ranking formula. Membership always belongs to the requested alias.
    let profile = policy
        .and_then(|p| p["strategy"].as_str())
        .unwrap_or(profile);
    let ranked = requested == "auto" || policy.is_some();
    let mut account = None;
    let named_pool = policy.is_some_and(|p| p.get("active_pool").is_some());
    let mut reason = if named_pool {
        (404, "No eligible models in active profile pool")
    } else {
        (404, "Model not available")
    };
    let shared_auto = fixed
        && requested == "auto"
        && scope.is_none()
        && child.is_none()
        && managed.is_none()
        && !subscription;
    let mut targets = if shared_auto {
        orchestration_catalog::fixed_auto_targets(cfg, &key)
    } else {
        orchestration_catalog::targets(cfg, &key, (!ranked).then_some(requested))
    };
    let candidates: Vec<_> = if fixed {
        fixed_targets(cfg, &mut targets)
    } else {
        targets.into_values().map(|t| (t, String::new())).collect()
    };
    // A ranked profile picks only from what can serve right now: a subscription whose busiest
    // window is at the pool hard limit, or whose credential auth_health benched, drops out
    // before ranking so the pool's other members (e.g. free OpenRouter models) carry the turn.
    let (pool_settings, limits, health, now) = if !fixed && ranked {
        let mut providers: Vec<String> = candidates.iter().map(|(t, _)| t.provider.clone()).collect();
        providers.sort_unstable();
        providers.dedup();
        (
            Some(pool::settings(cfg)),
            super::real_limits(120.0, &providers),
            Some(auth_health::load()),
            util::now(),
        )
    } else {
        (None, serde_json::Map::new(), None, util::now())
    };
    let mut choices = Vec::new();
    let mut ranked_choices: Vec<(f64, Target, String)> = Vec::new();
    let mut high = f64::NEG_INFINITY;
    for (mut t, credential) in candidates {
        let id = &t.id;
        if let Some(settings) = &pool_settings {
            let used = pool::window_pressure(limits.get(&t.provider), now).0;
            if pool::hard_limited(settings, used) {
                continue;
            }
            if t.subscription {
                let cred = if credential.is_empty() {
                    super::pool_credential(cfg, &t.provider)
                } else {
                    credential.clone()
                };
                if let Some(health) = &health {
                    if !auth_health::is_available(&cred, health) {
                        continue;
                    }
                }
            }
        }
        if managed.is_some_and(|(c, _)| !c.allows(id)) {
            continue;
        }
        if policy.is_some_and(|p| !orchestration_catalog::profile_allows(p, id)) {
            continue;
        }
        if child.as_ref().is_some_and(|c| {
            c.excluded
                .iter()
                .any(|m| canonical(m) == canonical(&t.model))
        }) {
            continue;
        }
        if (subscription || named_pool && fixed) && !t.subscription
            || scope
                .and_then(|r| r.exclude.as_ref())
                .is_some_and(|m| canonical(m) == canonical(&t.model))
        {
            continue;
        }
        if matches!(t.transport, Transport::OpenRouter) {
            let Ok(rows) = account
                .get_or_insert_with(|| orchestration_catalog::openrouter_account(&key, true))
            else {
                reason = (503, "Model entitlement unavailable");
                continue;
            };
            let Some(row) = rows
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| orchestration_catalog::openrouter_caps(r, &t))
            else {
                continue;
            };
            orchestration_catalog::narrow_openrouter(row, &mut t);
        }
        if let Err(e) = validate(body, &t, client_only) {
            reason = (400, e);
            continue;
        }
        if fixed {
            if crate::upstream::acp::select(cfg, execution_provider(&t), body).is_ok() {
                choices.push((t, credential));
            }
        } else {
            let rank = score(profile, &t);
            if ranked {
                ranked_choices.push((rank, t, credential));
            } else if rank > high {
                high = rank;
                choices.clear();
                choices.push((t, credential));
            }
        }
    }
    // A ranked profile keeps every eligible pool member in score order so a rate-limited
    // or quota-failed pick can fail over to the next one (e.g. a busy free model).
    if ranked {
        ranked_choices.sort_by(|a, b| {
            b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal)
        });
        choices.extend(ranked_choices.into_iter().map(|(_, t, c)| (t, c)));
    }
    let budget_allowed = fixed
        && requested == "auto"
        && !named_pool
        && !subscription
        && scope.is_none()
        && child.is_none()
        && managed.is_none();
    if choices.is_empty() {
        if client_only && reason.0 == 400 {
            sink.error(reason.0, reason.1);
            turn.flow.end("error");
            return Ok(());
        }
        if budget_allowed {
            return fixed_budget(app, cfg, turn, body, sink, &key);
        }
        if let Some(c) = child.as_mut().filter(|_| named_pool) {
            c.error = Some(reason.1);
        }
        if let Some(r) = scope {
            app.runtime.abandon(r)
        }
        sink.error(reason.0, reason.1);
        turn.flow.end("error");
        return Ok(());
    }
    if shared_auto
        && choices
            .iter()
            .any(|(target, _)| !matches!(target.transport, Transport::Custom))
    {
        let chain: Vec<_> = choices.into_iter().map(|(target, credential)| {
            json!({"provider":execution_provider(&target),"model":target.model,
                "credential":if target.subscription { credential } else { execution_provider(&target).to_owned() }})
        }).collect();
        let mut decision = classified.cloned().unwrap_or_else(|| json!({"reason":"fixed_priority"}));
        for field in ["provider", "model", "credential"] {
            decision[field] = chain[0][field].clone();
        }
        decision["route"] = json!("subscription");
        decision["model_reason"] = json!("fixed_priority");
        decision["fixed_chain"] = json!(true);
        decision["fixed_pool"] = json!(named_pool);
        decision["alternatives"] = json!(chain);
        turn.flow.routed(
            s(&decision, "provider"),
            s(&decision, "model"),
            "subscription",
            s(&decision, "reason"),
        );
        let mut outbound = serde_json::Map::new();
        for &field in FIELDS {
            if let Some(value) = body.get(field) {
                outbound.insert(field.into(), value.clone());
            }
        }
        return super::execute_auto(
            app,
            cfg,
            &key,
            &Value::Object(outbound),
            turn,
            sink,
            decision,
            client_only,
        );
    }
    let root = match scope {
        Some(r) => r.agent.clone(),
        // Fixed routes and managed Auto share the standalone budget outside workflows.
        None if fixed || (requested == "auto" && managed.is_some()) => {
            super::auto_root(&app.runtime.scheduler, cfg)?
        }
        None => app
            .runtime
            .scheduler
            .new_orchestration()
            .map_err(|_| admission::denied())?,
    };
    let mut op = admission::open(&root)?;
    let mut choices = choices.into_iter().peekable();
    let mut retried = false;
    while let Some((mut target, credential)) = choices.next() {
        let selected = target.id.clone();
        target.id = requested.into();
        let stream = body["stream"] == true;
        let include_usage = body["stream_options"]["include_usage"] == true;
        let mut outbound = serde_json::Map::new();
        for &field in FIELDS {
            if let Some(value) = body.get(field) {
                outbound.insert(field.into(), value.clone());
            }
        }
        outbound.insert("model".into(), json!(target.model));
        // Never let metadata, provider routing options, model alternatives, server
        // tools or upstream plugin controls cross this boundary.
        let mut attempt = Attempt {
            target: &target,
            cfg,
            body: Value::Object(outbound),
            stream,
            sink,
        };
        let mut usage = None;
        let mut actual = target.model.clone();
        let started = Instant::now();
        let provider = execution_provider(&target);
        let (route, reason) = if fixed {
            ("subscription", "fixed_priority")
        } else if ranked {
            (
                "profile",
                if named_pool {
                    "named_pool_rank"
                } else {
                    "profile_rank"
                },
            )
        } else {
            ("direct", "explicit_model")
        };
        if retried {
            turn.flow
                .fallback(provider, &target.model, route, "quota_exhausted_failover");
        } else if ranked {
            turn.flow.routed(provider, &target.model, route, classified.map_or(reason, |d| s(d, "reason")));
        }
        turn.flow.select(provider, &target.model, route, reason);
        let bound = admission::reserve(
            &attempt.body,
            provider,
            target.free || target.subscription,
            &target.row,
        );
        let Ok(send) = admission::begin(&mut op, sink, provider, bound) else {
            if let Some(r) = scope {
                app.runtime.abandon(r)
            }
            sink.error(429, "Inference admission denied");
            turn.flow.end(if sink.disconnected() {
                "stopped"
            } else {
                "error"
            });
            return Ok(());
        };
        // A queued request must not survive grant revocation or a rule change.
        let current = app.cfg();
        if current["orchestration"] != cfg["orchestration"]
            || (fixed && fixed_policy_changed(cfg, &current))
        {
            if let Some(r) = scope {
                app.runtime.abandon(r);
            }
            sink.error(403, "Routing policy changed");
            return Ok(());
        }
        if managed.is_some_and(|(client, req)| {
            let active = match req {
                Some(req) => crate::access::client_tokens::authenticate(req),
                None => crate::access::client_tokens::by_principal(&client.principal),
            };
            !active.is_some_and(|c| {
                c.principal == client.principal
                    && c.allows(requested)
                    && c.allows(&selected)
                    && (req.is_none() || scope.map_or(true, |r| c.agents.contains(&r.id)))
            })
        }) {
            if let Some(r) = scope {
                app.runtime.abandon(r);
            }
            sink.error(403, "Client permissions changed");
            return Ok(());
        }
        if let Some(r) = scope {
            sink.scope(&r.orchestration);
        }
        if let Some(c) = child.as_ref() {
            if !app.dag.authorize(c, provider, &actual, retried) {
                sink.error(403, "Run stopped");
                return Ok(());
            }
        }
        turn.flow.attempt(&target.model);
        let result = attempt.run(&key, turn, &mut actual, &mut usage);
        let (reported, status) = if sink.disconnected() {
            ("", "stopped")
        } else if result.is_ok() {
            (actual.as_str(), "complete")
        } else {
            ("", "error")
        };
        turn.flow.result(provider, reported, status);
        let failure = result.as_ref().err();
        if let Some(error) = failure.filter(|_| fixed) {
            if error
                .status
                .is_some_and(|code| super::QUOTA_STATUS_CODES.contains(&code))
            {
                let health = auth_health::record_failure(
                    &credential,
                    pool::backoff_from_error(error, auth_health::AUTH_FAIL_BACKOFF),
                );
                while choices
                    .peek()
                    .is_some_and(|(_, binding)| !auth_health::is_available(binding, &health))
                {
                    choices.next();
                }
            }
        }
        let retry = (fixed || ranked)
            && !sink.disconnected()
            && !sink.sse_open()
            && failure.is_some_and(admission::safe)
            && (choices.peek().is_some() || (fixed && budget_allowed));
        send.finish(usage.as_ref(), failure, retry)?;
        let basis = if matches!(target.transport, Transport::OpenRouter) {
            super::cost_basis(usage.as_ref())
        } else if target.subscription {
            "subscription"
        } else {
            "api"
        };
        let event = record_inference(
            scope,
            turn,
            &if fixed {
                let mut decision = classified.cloned().unwrap_or_else(|| json!({"reason":reason}));
                decision["route"] = json!(route);
                decision["model_reason"] = json!(reason);
                if classified.is_some() && retried { decision["reason"] = json!("quota_exhausted_failover"); }
                decision
            } else {
                json!({"route":"direct","reason":"explicit_model","model_reason":target.id})
            },
            provider,
            &actual,
            if failure.is_some() {
                "error"
            } else {
                "complete"
            },
            usage
                .as_ref()
                .or_else(|| failure.and_then(|e| e.usage.as_deref())),
            basis,
            failure.map(|e| {
                if let Some(("timeout", detail)) = &e.safe { return ("timeout", detail.clone()); }
                let class = if sink.sse_open() {
                    "stream_interrupted"
                } else {
                    error_class(e)
                };
                (class, class.to_owned())
            }),
            elapsed_ms(started),
        );
        if retry {
            if choices.peek().is_none() {
                return fixed_budget(app, cfg, turn, body, sink, &key);
            }
            retried = true;
            continue;
        }
        if let Some(c) = child.as_mut() {
            c.event = event;
            c.actual = actual.clone();
        }
        if let Some(r) = scope {
            if let Some(id) = event.filter(|_| result.is_ok() && !sink.disconnected()) {
                app.runtime.complete(r, id, &actual)
            }
            if event.is_none() {
                turn.flow.end("error");
                if sink.sse_open() {
                    sink.sse_error("Ledger unavailable")
                } else {
                    sink.error(503, "Ledger unavailable")
                }
                return Ok(());
            }
        }
        match result {
            Ok(Some(reply)) if !stream => sink.send_json(200, &reply),
            Ok(Some(reply)) => {
                sink.open_sse(200);
                for chunk in stream_chunks(&reply) {
                    write(sink, sse_line(&chunk))?;
                }
                if include_usage {
                    write(
                        sink,
                        sse_line(
                            &json!({"id":reply["id"],"object":"chat.completion.chunk","created":reply["created"],
                    "model":target.id,"choices":[],"usage":reply["usage"]}),
                        ),
                    )?;
                }
                write(sink, b"data: [DONE]\n\n".to_vec())?;
            }
            Ok(None) => {
                write(sink, b"data: [DONE]\n\n".to_vec())?;
            }
            Err(_) if sink.sse_open() => sink.sse_error("Direct upstream stream interrupted"),
            Err(e) => {
                let status = match e.status {
                    Some(code @ (400 | 402 | 413 | 422 | 429 | 503 | 504)) => code,
                    _ if e.kind == Kind::Timeout => 504,
                    _ => 502,
                };
                sink.error(
                    status,
                    if matches!(target.transport, Transport::ClaudeCode)
                        && e.kind != Kind::WorkerNotStarted
                    {
                        super::WORKER_WARNING
                    } else {
                        "Direct upstream request failed"
                    },
                );
            }
        }
        return Ok(());
    }
    Ok(())
}

//! Exact-model inference. This module cannot call Auto selection, its fallback
//! loop, or provider transport resolution. Each accepted request gets one attempt.
use super::admission;
use super::orchestration_catalog::{self, Target, Transport};
use super::{
    elapsed_ms, error_class, record_inference, request_context, s, sse_line, stream_chunks, App,
    Failure, Images, Kind, Request, Sink, Turn,
};
use crate::{
    apikey, claude_worker, codex,
    credentials::{self, Api},
    custom, go, util,
};
use serde_json::{json, Value};
use std::io::{BufRead, Read};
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
        |limit| crate::vision::context(body) + limit as f64,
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

/// Relay single or multiline SSE events, not raw diagnostic frames. Truncation is
/// an error even if the upstream had already sent some content or finish_reason.
fn relay(
    reader: impl BufRead,
    target: &Target,
    sink: &Sink,
    actual: &mut String,
    usage: &mut Option<Value>,
) -> Result<(), Failure> {
    let mut reader = reader;
    let mut line = Vec::new();
    let mut data = Vec::new();
    let mut saw_choice = false;
    loop {
        const MAX_EVENT: usize = 2 * 1024 * 1024;
        line.clear();
        if (&mut reader)
            .take(MAX_EVENT as u64)
            .read_until(b'\n', &mut line)
            .map_err(crate::http::stream_failure)?
            == 0
        {
            return Err(Failure::runtime("Incomplete upstream stream"));
        }
        if line.len() >= MAX_EVENT {
            return Err(Failure::runtime("Oversized upstream event"));
        }
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(data_line) = line.strip_prefix(b"data:") {
            if !data.is_empty() {
                data.push(b'\n');
            }
            data.extend_from_slice(data_line.strip_prefix(b" ").unwrap_or(data_line));
            if data.len() >= MAX_EVENT {
                return Err(Failure::runtime("Oversized upstream event"));
            }
        } else if line.is_empty() && !data.is_empty() {
            if data == b"[DONE]" {
                return if saw_choice {
                    Ok(())
                } else {
                    Err(Failure::runtime("Empty upstream stream"))
                };
            }
            let mut frame: Value = serde_json::from_slice(&data)
                .map_err(|_| Failure::runtime("Invalid upstream event"))?;
            data.clear();
            if frame["usage"].is_object() {
                *usage = Some(frame["usage"].clone());
            }
            if !frame["error"].is_null() || !frame["choices"].is_array() {
                return Err(Failure::runtime("Upstream stream error"));
            }
            let has_choice = frame["choices"].as_array().is_some_and(|c| !c.is_empty());
            if has_choice && frame["model"].as_str().filter(|v| !v.is_empty()).is_none() {
                return Err(Failure::runtime("Missing upstream model identity"));
            }
            observe_model(&target.model, &frame["model"], actual)?;
            saw_choice |= has_choice;
            frame["model"] = json!(target.id);
            frame["object"] = json!("chat.completion.chunk");
            write(sink, sse_line(&frame))?;
        } else if line.first() == Some(&b':') {
            write(sink, b": keep-alive\n\n".to_vec())?;
        }
    }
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
                    let (status, reader) = req.post_stream(&self.body)?;
                    self.sink.open_sse(status);
                    relay(reader, target, self.sink, actual, usage)?;
                    return Ok(None);
                }
                self.body
                    .as_object_mut()
                    .expect("request object")
                    .remove("stream_options");
                req.post_json(&self.body)?
            }
            Transport::Codex | Transport::ClaudeCode => {
                let claude = matches!(target.transport, Transport::ClaudeCode);
                let key = if claude {
                    "claude-code"
                } else {
                    "openai-codex"
                };
                if let Some(path) = crate::acp::select(self.cfg, key, &self.body)? {
                    crate::acp::complete(&path, &self.body, model)?
                } else if claude {
                    claude_worker::complete_exact(&self.body, model, &turn.sid, self.cfg)?
                } else {
                    codex::complete_exact(&self.body, model, &turn.sid)?
                }
            }
            Transport::Go => {
                expected = model.strip_prefix("opencode-go/").unwrap_or(model);
                go::complete_exact(&self.body, expected)?
            }
            Transport::AnthropicApi => {
                expected = model.strip_prefix("anthropic/").unwrap_or(model);
                apikey::anthropic_complete_exact(&self.body, model)?
            }
        };
        let observed = if matches!(target.transport, Transport::ClaudeCode) {
            &payload["_execution_model"]
        } else {
            &payload["model"]
        };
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
    scope: Option<&crate::orchestration_runtime::Scope>,
    subscription: bool,
    mut child: Option<&mut crate::orchestration_dag::Child>,
    managed: Option<(&crate::client_tokens::Client, Option<&crate::server::Req>)>,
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
    let policy = orchestration_catalog::enabled_profile(cfg, requested);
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
    let mut best = None;
    let mut high = f64::NEG_INFINITY;
    for (id, mut t) in orchestration_catalog::targets(cfg, &key, (!ranked).then_some(requested)) {
        if managed.is_some_and(|(c, _)| !c.allows(&id)) {
            continue;
        }
        if policy.is_some_and(|p| !orchestration_catalog::profile_allows(p, &id)) {
            continue;
        }
        if child.as_ref().is_some_and(|c| {
            c.excluded
                .iter()
                .any(|m| canonical(m) == canonical(&t.model))
        }) {
            continue;
        }
        if subscription && !t.subscription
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
        let rank = score(profile, &t);
        if rank > high {
            high = rank;
            best = Some(t)
        }
    }
    let Some(mut target) = best else {
        if let Some(c) = child.as_mut().filter(|_| named_pool) {
            c.error = Some(reason.1);
        }
        if let Some(r) = scope {
            app.runtime.abandon(r)
        }
        sink.error(reason.0, reason.1);
        turn.flow.end("error");
        return Ok(());
    };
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
    let root = match scope {
        Some(r) => r.agent.clone(),
        // Managed Auto uses profile ranking, but is still standalone outside a workflow.
        None if requested == "auto" && managed.is_some() => {
            super::auto_root(&app.runtime.scheduler, cfg)?
        }
        None => app
            .runtime
            .scheduler
            .new_orchestration()
            .map_err(|_| admission::denied())?,
    };
    let mut op = admission::open(&root)?;
    let provider = if matches!(target.transport, Transport::ClaudeCode) {
        "claude-code"
    } else {
        &target.provider
    };
    let (route, reason) = if ranked {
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
    if ranked {
        turn.flow.routed(provider, &target.model, route, reason);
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
    if app.cfg()["orchestration"] != cfg["orchestration"] {
        if let Some(r) = scope {
            app.runtime.abandon(r);
        }
        sink.error(403, "Routing policy changed");
        return Ok(());
    }
    if managed.is_some_and(|(client, req)| {
        let active = match req {
            Some(req) => crate::client_tokens::authenticate(req),
            None => crate::client_tokens::by_principal(&client.principal),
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
        if !app.dag.authorize(c, provider, &actual) {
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
    send.finish(usage.as_ref(), result.as_ref().err(), false)?;
    let failure = result.as_ref().err();
    let provider = if matches!(target.transport, Transport::ClaudeCode) {
        "claude-code"
    } else {
        &target.provider
    };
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
        &json!({"route":"direct","reason":"explicit_model","model_reason":target.id}),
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
            let class = if sink.sse_open() {
                "stream_interrupted"
            } else {
                error_class(e)
            };
            (class, class.to_owned())
        }),
        elapsed_ms(started),
    );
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
    Ok(())
}

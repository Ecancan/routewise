//! Direct API-key transports: OpenAI Chat Completions and the Anthropic Messages API.
//!
//! They stand in when the vendor CLI (Codex, Claude Code) is not installed or not signed
//! in. Both return an OpenAI Chat Completions payload so the rest of the proxy cannot tell
//! them from a subscription transport. Responses are buffered; streaming clients get the
//! same synthesized stream the subscription transports use. Upstream error bodies are never
//! surfaced (they can echo credentials).

use crate::access::credentials::{self, Api};
use crate::upstream::http::{Failure, Kind, Request};
use crate::util;
use serde_json::{json, Map, Value};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";
const TIMEOUT: f64 = 300.0;
const DEFAULT_MAX_TOKENS: u64 = 4096;

fn api_error(api: Api, f: Failure) -> Failure {
    if f.kind != Kind::Http {
        return f;
    }
    let name = match api {
        Api::OpenAi => "OpenAIApiError",
        Api::Anthropic => "AnthropicApiError",
        Api::OpenRouter => "OpenRouterApiError",
    };
    let mut out = Failure::new(
        name,
        Kind::Other,
        format!("{} request failed (HTTP {})", api.label(), f.status.unwrap_or(0)),
    )
    .with_status(f.status);
    out.retry_after = f.retry_after;
    out
}

fn require_key(api: Api) -> Result<String, Failure> {
    let key = credentials::key(api);
    if key.is_empty() {
        return Err(Failure::runtime(format!("No {} key configured", api.label())));
    }
    Ok(key)
}

fn bare_model<'a>(model: &'a str, vendor: &str) -> &'a str {
    model
        .strip_prefix(vendor)
        .and_then(|m| m.strip_prefix('/'))
        .unwrap_or(model)
}

// ------------------------------------------------------------------ OpenAI

/// Buffered Chat Completions call to an OpenAI-compatible endpoint (OpenAI, OpenRouter)
/// with the caller's own API key.
pub fn chat_complete(api: Api, body: &Value, model: &str) -> Result<Value, Failure> {
    chat_round_trip(api, body, model, None)
}

pub fn chat_inference(api: Api, body: &Value, model: &str, seconds: u64) -> Result<Value, Failure> {
    chat_round_trip(api, body, model, Some(seconds))
}

fn chat_round_trip(api: Api, body: &Value, model: &str, seconds: Option<u64>) -> Result<Value, Failure> {
    let key = require_key(api)?;
    let mut payload = body.as_object().cloned().unwrap_or_default();
    let model = if api == Api::OpenAi { bare_model(model, "openai") } else { model };
    payload.insert("model".into(), json!(model));
    payload.insert("stream".into(), json!(false));
    payload.remove("stream_options");
    // Current OpenAI models take `max_completion_tokens`; `max_tokens` is rejected by some.
    if let Some(limit) = payload.remove("max_tokens") {
        payload.entry("max_completion_tokens").or_insert(limit);
    }
    let url = format!("{}/chat/completions", credentials::base_url(api));
    let req = Request::new(&url, TIMEOUT).bearer(&key).no_redirects();
    let payload = Value::Object(payload);
    if let Some(seconds) = seconds {
        return crate::upstream::inference::chat_json(crate::upstream::inference::post_json(&req, &payload, seconds)?);
    }
    let result = req.post_json(&payload).map_err(|f| api_error(api, f))?;
    let ok = util::get(&result, "choices")
        .as_array()
        .is_some_and(|c| !c.is_empty());
    if !ok {
        return Err(Failure::new(
            "OpenAIApiError",
            Kind::Other,
            format!("Invalid {} completion", api.label()),
        ));
    }
    Ok(result)
}

// ------------------------------------------------------------------ Anthropic

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                if p.get("type").and_then(Value::as_str).unwrap_or("text") == "text" {
                    p.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub(crate) fn image_block(url: &str) -> Option<Value> {
    use base64::Engine;
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, data) = rest.split_once(',')?;
        let media = meta.strip_suffix(";base64")?;
        if !matches!(media, "image/png" | "image/jpeg" | "image/webp" | "image/gif")
            || data.is_empty() || base64::engine::general_purpose::STANDARD.decode(data).is_err()
        {
            return None;
        }
        return Some(json!({"type": "image",
            "source": {"type": "base64", "media_type": media, "data": data}}));
    }
    (url.starts_with("https://") || url.starts_with("http://"))
        .then(|| json!({"type": "image", "source": {"type": "url", "url": url}}))
}

fn user_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) if !s.is_empty() => vec![json!({"type": "text", "text": s})],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p.get("type").and_then(Value::as_str).unwrap_or("text") {
                "text" => p
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .map(|t| json!({"type": "text", "text": t})),
                "image_url" => {
                    let image = p.get("image_url")?;
                    let url = image.as_str().or_else(|| image.get("url")?.as_str())?;
                    image_block(url)
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Anthropic wants alternating roles: fold consecutive same-role turns together.
fn push_turn(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last["role"] == role {
            if let Some(existing) = last["content"].as_array_mut() {
                existing.extend(blocks);
                return;
            }
        }
    }
    out.push(json!({"role": role, "content": blocks}));
}

fn tool_choice(choice: &Value) -> Option<Value> {
    match choice {
        Value::String(s) => match s.as_str() {
            "auto" => Some(json!({"type": "auto"})),
            "required" => Some(json!({"type": "any"})),
            _ => None,
        },
        Value::Object(_) => choice
            .pointer("/function/name")
            .and_then(Value::as_str)
            .map(|n| json!({"type": "tool", "name": n})),
        _ => None,
    }
}

/// OpenAI Chat Completions request -> Anthropic Messages request.
pub fn to_anthropic_request(body: &Value, model: &str) -> Value {
    let mut system: Vec<String> = Vec::new();
    let mut turns: Vec<Value> = Vec::new();
    for m in body
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let content = util::get(m, "content");
        match util::str_or(m, "role", "") {
            "system" | "developer" => {
                let t = text_of(content);
                if !t.is_empty() {
                    system.push(t);
                }
            }
            "user" => push_turn(&mut turns, "user", user_blocks(content)),
            "assistant" => {
                let mut blocks = user_blocks(&json!(text_of(content)));
                for call in util::get(m, "tool_calls").as_array().into_iter().flatten() {
                    let args = util::str_or(util::get(call, "function"), "arguments", "{}");
                    let input = serde_json::from_str::<Value>(args)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    blocks.push(json!({"type": "tool_use",
                        "id": util::str_or(call, "id", ""),
                        "name": util::str_or(util::get(call, "function"), "name", ""),
                        "input": input}));
                }
                push_turn(&mut turns, "assistant", blocks);
            }
            "tool" => push_turn(
                &mut turns,
                "user",
                vec![json!({"type": "tool_result",
                    "tool_use_id": util::str_or(m, "tool_call_id", ""),
                    "content": text_of(content)})],
            ),
            _ => {}
        }
    }
    if turns.first().map(|t| t["role"] != "user").unwrap_or(true) {
        turns.insert(
            0,
            json!({"role": "user", "content": [{"type": "text", "text": "(continue)"}]}),
        );
    }
    let max_tokens = ["max_tokens", "max_completion_tokens"]
        .iter()
        .find_map(|k| util::get(body, k).as_u64().filter(|n| *n > 0))
        .unwrap_or(DEFAULT_MAX_TOKENS);
    let mut req = Map::new();
    req.insert("model".into(), json!(bare_model(model, "anthropic")));
    req.insert("max_tokens".into(), json!(max_tokens));
    req.insert("messages".into(), Value::Array(turns));
    if !system.is_empty() {
        req.insert("system".into(), json!(system.join("\n\n")));
    }
    let choice = util::get(body, "tool_choice");
    let tools_off = choice.as_str() == Some("none");
    let tools: Vec<Value> = util::get(body, "tools")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| util::get_str(t, "type") == Some("function") && !tools_off)
        .map(|t| {
            let f = util::get(t, "function");
            let mut tool = Map::new();
            tool.insert("name".into(), json!(util::str_or(f, "name", "")));
            if let Some(d) = util::get_str(f, "description") {
                tool.insert("description".into(), json!(d));
            }
            let schema = util::get(f, "parameters");
            tool.insert(
                "input_schema".into(),
                if schema.is_object() {
                    schema.clone()
                } else {
                    json!({"type": "object", "properties": {}})
                },
            );
            Value::Object(tool)
        })
        .collect();
    if !tools.is_empty() {
        req.insert("tools".into(), Value::Array(tools));
        if let Some(c) = tool_choice(choice) {
            req.insert("tool_choice".into(), c);
        }
    }
    // Anthropic caps temperature at 1 and rejects temperature together with top_p.
    if let Some(t) = util::num(util::get(body, "temperature")) {
        req.insert("temperature".into(), json!(t.clamp(0.0, 1.0)));
    } else if let Some(p) = util::num(util::get(body, "top_p")) {
        req.insert("top_p".into(), json!(p));
    }
    let stops: Vec<Value> = match util::get(body, "stop") {
        Value::String(s) => vec![json!(s)],
        Value::Array(a) => a.iter().filter(|s| s.is_string()).cloned().collect(),
        _ => Vec::new(),
    };
    if !stops.is_empty() {
        req.insert("stop_sequences".into(), Value::Array(stops));
    }
    Value::Object(req)
}

/// Anthropic Messages response -> OpenAI Chat Completions payload.
pub fn from_anthropic_response(resp: &Value, model: &str) -> Result<Value, Failure> {
    let blocks = resp.get("content").and_then(Value::as_array).ok_or_else(|| {
        Failure::new("AnthropicApiError", Kind::Other, "Invalid Anthropic response")
            .with_usage(crate::upstream::claude_worker::worker_usage(&resp["usage"]))
    })?;
    let text = blocks
        .iter()
        .filter(|b| util::get_str(b, "type") == Some("text"))
        .filter_map(|b| util::get_str(b, "text"))
        .collect::<Vec<_>>()
        .join("");
    let calls: Vec<Value> = blocks
        .iter()
        .filter(|b| util::get_str(b, "type") == Some("tool_use"))
        .map(|b| {
            json!({"id": util::str_or(b, "id", ""), "type": "function",
                "function": {"name": util::str_or(b, "name", ""),
                             "arguments": util::get(b, "input").to_string()}})
        })
        .collect();
    let finish = match util::get_str(resp, "stop_reason") {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        Some("refusal") => "content_filter",
        _ => "stop",
    };
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert(
        "content".into(),
        if text.is_empty() && !calls.is_empty() {
            Value::Null
        } else {
            json!(text)
        },
    );
    if !calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(calls));
    }
    let usage = util::get(resp, "usage");
    let n = |k: &str| util::get(usage, k).as_u64().unwrap_or(0);
    let prompt = n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
    let completion = n("output_tokens");
    Ok(json!({
        "id": format!("chatcmpl-{}", util::str_or(resp, "id", "anthropic")),
        "object": "chat.completion",
        "created": util::now_i(),
        "model": model,
        "choices": [{"index": 0, "message": Value::Object(message), "finish_reason": finish}],
        "_provider_usage": crate::upstream::claude_worker::worker_usage(usage),
        "usage": {"prompt_tokens": prompt, "completion_tokens": completion,
                  "total_tokens": prompt + completion},
    }))
}

fn anthropic_request<'a>(url: &'a str, key: &str) -> Request<'a> {
    Request::new(url, TIMEOUT)
        .header("x-api-key", key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .no_redirects()
}

/// Buffered Messages API call with the caller's own Anthropic API key.
pub fn anthropic_complete(body: &Value, model: &str) -> Result<Value, Failure> {
    anthropic_round_trip(body, model, false, None)
}

pub fn anthropic_complete_exact(body: &Value, model: &str) -> Result<Value, Failure> {
    anthropic_round_trip(body, model, true, None)
}

pub fn anthropic_inference(body: &Value, model: &str, exact: bool, seconds: u64) -> Result<Value, Failure> {
    anthropic_round_trip(body, model, exact, Some(seconds))
}

fn anthropic_round_trip(body: &Value, model: &str, exact: bool, seconds: Option<u64>) -> Result<Value, Failure> {
    let key = require_key(Api::Anthropic)?;
    let url = format!("{}/v1/messages", credentials::base_url(Api::Anthropic));
    let req = anthropic_request(&url, &key);
    let payload = to_anthropic_request(body, model);
    let resp = match seconds {
        Some(seconds) => crate::upstream::inference::post_json(&req, &payload, seconds)?,
        None => req.post_json(&payload).map_err(|f| api_error(Api::Anthropic, f))?,
    };
    let mut result = from_anthropic_response(&resp, model).map_err(|f| {
        if seconds.is_some() { f.with_safe("incomplete_response", "") } else { f }
    })?;
    if exact {
        result["model"] = resp["model"].clone();
    }
    Ok(result)
}

/// Cheap authenticated read proving the key works (no tokens are spent).
pub fn verify(api: Api, key: &str) -> Result<(), Failure> {
    if key.is_empty() {
        return Err(Failure::value(format!("No {} key configured", api.label())));
    }
    let result = match api {
        Api::OpenAi => {
            let url = format!("{}/models", credentials::base_url(api));
            Request::new(&url, 15.0).bearer(key).no_redirects().get_json()
        }
        Api::Anthropic => {
            let url = format!("{}/v1/models?limit=1", credentials::base_url(api));
            anthropic_request(&url, key).get_json()
        }
        Api::OpenRouter => {
            let url = format!("{}/key", credentials::base_url(api));
            Request::new(&url, 15.0).bearer(key).no_redirects().get_json()
        }
    };
    result.map(|_| ()).map_err(|f| api_error(api, f))
}

/// Read one UTC day's organization totals. Never forward upstream text or dimensions.
pub fn usage_summary(api: Api, key: &str) -> Result<String, Failure> {
    let base = credentials::base_url(api);
    let day = chrono::Utc::now().date_naive();
    let (response, field, label) = match api {
        Api::OpenAi => {
            let start = day.and_time(chrono::NaiveTime::MIN).and_utc().timestamp();
            let url = format!("{base}/organization/usage/completions?start_time={start}&bucket_width=1d&limit=1");
            (Request::new(&url, 15.0).bearer(key).no_redirects().get_json(), "input_tokens", "input")
        }
        Api::Anthropic => {
            let url = format!("{base}/v1/organizations/usage_report/messages?starting_at={day}T00:00:00Z&bucket_width=1d&limit=1");
            (anthropic_request(&url, key).get_json(), "uncached_input_tokens", "uncached input")
        }
        Api::OpenRouter => return Err(Failure::value("Use OpenRouter key limits")),
    };
    let payload = response.map_err(|_| Failure::value("Cannot read organization usage. Check admin key permissions."))?;
    let invalid = || Failure::value("Invalid organization usage response");
    if payload.get("error").is_some() || payload["has_more"] == true {
        return Err(invalid());
    }
    let mut input = 0u64;
    let mut output = 0u64;
    for bucket in payload["data"].as_array().ok_or_else(invalid)? {
        for row in bucket["results"].as_array().ok_or_else(invalid)? {
            input = input.checked_add(row[field].as_u64().ok_or_else(invalid)?).ok_or_else(invalid)?;
            output = output.checked_add(row["output_tokens"].as_u64().ok_or_else(invalid)?).ok_or_else(invalid)?;
        }
    }
    Ok(format!("Organization today (UTC): {input} {label}, {output} output tokens"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn anthropic_image_sources() {
        let body = json!({"messages":[{"role":"user","content":[
            {"type":"image_url","image_url":"data:image/webp;base64,AAAA"},
            {"type":"text","text":"compare"},
            {"type":"image_url","image_url":{"url":"https://example.org/a"}}]}]});
        let req = to_anthropic_request(&body, "claude-x");
        assert_eq!(req["messages"][0]["content"], json!([
            {"type":"image","source":{"type":"base64","media_type":"image/webp","data":"AAAA"}},
            {"type":"text","text":"compare"},
            {"type":"image","source":{"type":"url","url":"https://example.org/a"}}]));
        assert!(image_block("data:text/plain;base64,AAAA").is_none());
        assert!(image_block("data:image/png;base64,!").is_none());
    }

    use super::*;

    #[test]
    fn request_translation_covers_system_tools_and_results() {
        let body = json!({
            "max_completion_tokens": 100,
            "temperature": 1.7,
            "stop": "END",
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "developer", "content": [{"type": "text", "text": "use tools"}]},
                {"role": "user", "content": "weather?"},
                {"role": "assistant", "content": "checking", "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "get_weather", "arguments": "{\"city\":\"Rome\"}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "sunny"},
                {"role": "user", "content": "thanks"}
            ],
            "tools": [{"type": "function", "function": {
                "name": "get_weather", "description": "d",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}}],
            "tool_choice": "required"
        });
        let r = to_anthropic_request(&body, "anthropic/claude-sonnet-5-5");
        assert_eq!(r["model"], "claude-sonnet-5-5");
        assert_eq!(r["max_tokens"], 100);
        assert_eq!(r["system"], "be brief\n\nuse tools");
        assert_eq!(r["temperature"], 1.0);
        assert_eq!(r["stop_sequences"], json!(["END"]));
        assert_eq!(r["tool_choice"], json!({"type": "any"}));
        assert_eq!(r["tools"][0]["input_schema"]["properties"]["city"]["type"], "string");
        let m = r["messages"].as_array().unwrap();
        // user, assistant(text+tool_use), user(tool_result + follow-up text merged)
        assert_eq!(m.len(), 3);
        assert_eq!(m[1]["content"][1]["type"], "tool_use");
        assert_eq!(m[1]["content"][1]["input"]["city"], "Rome");
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
        assert_eq!(m[2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(m[2]["content"][1]["text"], "thanks");
    }

    #[test]
    fn request_defaults_and_images_and_tool_choice_none() {
        let body = json!({
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]}],
            "tools": [{"type": "function", "function": {"name": "t"}}],
            "tool_choice": "none", "top_p": 0.5
        });
        let r = to_anthropic_request(&body, "claude-x");
        assert_eq!(r["max_tokens"], DEFAULT_MAX_TOKENS);
        assert!(r.get("tools").is_none());
        assert_eq!(r["top_p"], 0.5);
        assert_eq!(r["messages"][0]["content"][1]["source"]["media_type"], "image/png");
        assert_eq!(r["messages"][0]["content"][1]["source"]["data"], "AAAA");
    }

    #[test]
    fn leading_assistant_turn_gets_a_user_opener() {
        let r = to_anthropic_request(
            &json!({"messages": [{"role": "assistant", "content": "hi"}]}),
            "claude-x",
        );
        assert_eq!(r["messages"][0]["role"], "user");
        assert_eq!(r["messages"][1]["role"], "assistant");
    }

    #[test]
    fn translated_wire_zero_is_not_provider_usage() {
        let out = from_anthropic_response(&json!({"content":[]}), "fixture").unwrap();
        assert_eq!(out["usage"]["prompt_tokens"], 0);
        assert!(out["_provider_usage"]["input_tokens"].is_null());
        assert!(out["_provider_usage"]["completion_tokens"].is_null());
    }

    #[test]
    fn response_translation_maps_text_tools_usage_and_finish() {
        let resp = json!({"id": "msg_1", "stop_reason": "tool_use",
            "content": [{"type": "thinking", "thinking": "x"},
                        {"type": "text", "text": "ok"},
                        {"type": "tool_use", "id": "tu_1", "name": "f", "input": {"a": 1}}],
            "usage": {"input_tokens": 10, "cache_read_input_tokens": 5, "output_tokens": 7}});
        let out = from_anthropic_response(&resp, "claude-x").unwrap();
        assert_eq!(out["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(out["choices"][0]["message"]["content"], "ok");
        let call = &out["choices"][0]["message"]["tool_calls"][0];
        assert_eq!(call["id"], "tu_1");
        assert_eq!(call["function"]["arguments"], "{\"a\":1}");
        assert_eq!(out["usage"]["prompt_tokens"], 15);
        assert_eq!(out["usage"]["total_tokens"], 22);
        let length = from_anthropic_response(
            &json!({"stop_reason": "max_tokens", "content": [{"type": "text", "text": "t"}]}),
            "m",
        )
        .unwrap();
        assert_eq!(length["choices"][0]["finish_reason"], "length");
        assert!(from_anthropic_response(&json!({"nope": 1}), "m").is_err());
    }

    #[test]
    fn upstream_error_bodies_are_not_surfaced() {
        let mut raw = Failure::new("HTTPError", Kind::Http, "boom sk-secret-body").with_status(Some(429));
        raw.retry_after = Some("30".into());
        let f = api_error(Api::Anthropic, raw);
        assert_eq!(f.status, Some(429));
        assert_eq!(f.retry_after.as_deref(), Some("30"));
        assert!(!f.message.contains("secret"));
        assert!(f.message.contains("429"));
    }
}

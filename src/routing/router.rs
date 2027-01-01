//! Jev-backed provider/model routing core.

use crate::upstream::http::{Failure, Kind, Request};
use crate::{
    access::{auth_health, credentials},
    persistence::paths,
    {util},
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const ENDPOINT: &str = "https://openrouter.ai/api/alpha/decisions";

pub fn questions() -> Value {
    json!({
        "route": {
            "type": "choice",
            "instructions": "Choose the route likely to solve the task reliably. Flat-rate subscriptions (OpenAI Codex, Anthropic Claude, OpenCode Go) are already paid for; the router picks the specific subscription and model. Do not infer pricing or quotas.",
            "criteria": {
                "subscription": "Use one of the flat-rate subscriptions; the default for ordinary coding, general tasks, or when uncertain.",
                "budget": "A metered OpenRouter model is adequate for a simple, bounded, low-risk task and the subscriptions cannot serve it."
            }
        },
        "execution": {
            "type": "choice",
            "instructions": "Should the harness delegate? Recommend delegation only for substantial independent work; a model router cannot itself spawn agents.",
            "criteria": {
                "direct": "One agent can handle this task without worthwhile delegation.",
                "single": "One isolated expert worker has a concrete useful subtask.",
                "parallel": "At least two independent, bounded subtasks can run in parallel without conflicting file edits."
            }
        },
        "workload": {
            "type": "choice",
            "instructions": "Choose the closest evaluation workload for this specific user task, not the surrounding agent system prompt.",
            "criteria": {
                "coding": "Writing, debugging, reviewing or restructuring software source code.",
                "agentic": "Multi-step tool use, autonomous workflows or operations.",
                "science": "Science, research, formal technical explanation or exam reasoning.",
                "engineering": "Engineering design, architecture, hardware or systems reasoning.",
                "multilingual": "Translation, multilingual writing or language expertise.",
                "finance": "Finance, accounting or business quantitative work.",
                "legal": "Legal research, contracts or compliance.",
                "medical": "Medical or health-related information.",
                "general": "Ordinary question answering, summarization or mixed tasks.",
                "creative": "Creative writing, visuals or open-ended design with no comparable benchmark."
            }
        },
        "task_relation": {
            "type": "choice",
            "instructions": "Is the new user message a continuation of the current task or a new task?",
            "criteria": {
                "continuation": "Same work or an unambiguous follow-up, including requests to test, refine, or explain it.",
                "new": "A clearly unrelated task or explicit request to change model/provider."
            }
        },
        "task_kind": {
            "type": "choice",
            "instructions": "Is the latest user request one quick, direct action or fact, or substantive work? Judge the user's request itself, not the agent's system prompt or the tools it offers.",
            "criteria": {
                "quick": "One concrete action or fact: switch or set something, read a value or status, check that a device or service is up, confirm something, or a short casual reply. One tool call or one short answer finishes it; no analysis, planning or multi-step work is needed.",
                "standard": "Analysis, explanation, coding, multi-step tool use, research, design or any substantive written answer."
            }
        },
        "difficulty": {
            "type": "choice",
            "instructions": "How demanding is this specific request for a frontier language model?",
            "criteria": {
                "simple": "Short, routine, conversational or lookup-style; a small fast model suffices.",
                "moderate": "Typical multi-step work; a capable mid-tier model is appropriate.",
                "hard": "Deep reasoning, large or subtle code changes, or high-stakes accuracy; use the strongest model."
            }
        }
    })
}

pub const WORKLOADS: [&str; 10] = [
    "coding",
    "agentic",
    "science",
    "engineering",
    "multilingual",
    "finance",
    "legal",
    "medical",
    "general",
    "creative",
];

/// Load the routes policy; a fresh checkout falls back to the shipped example.
pub fn read_config(path: Option<&Path>) -> Result<Value, Failure> {
    let mut path: PathBuf = path
        .map(Path::to_path_buf)
        .unwrap_or_else(paths::routes_file);
    if !path.exists() && path.file_name().and_then(|n| n.to_str()) == Some("routes.json") {
        path = paths::routes_example();
    }
    let text = std::fs::read_to_string(&path).map_err(|e| {
        Failure::new(
            "FileNotFoundError",
            Kind::Other,
            format!("{}: {}", path.display(), e),
        )
    })?;
    let mut cfg: Value = serde_json::from_str(&text).map_err(|e| Failure::value(e.to_string()))?;
    crate::application::orchestration_compat::config(&mut cfg).map_err(Failure::value)?;
    let routes = util::get(&cfg, "routes");
    if routes.get("subscription").is_none() {
        return Err(Failure::new(
            "AssertionError",
            Kind::Other,
            "routes incomplete",
        ));
    }
    Ok(cfg)
}

/// Target for a non-subscription route. A configured `routes.budget` is honored
/// when present; without it the OpenRouter catalog serves the paid fallback and
/// the model is chosen per request (empty model = router-selected).
pub fn fallback_route(cfg: &Value, name: &str) -> Value {
    let configured = util::get(util::get(cfg, "routes"), name);
    if configured.is_object() || configured.is_array() {
        return configured.clone();
    }
    if name == "budget" {
        json!({"provider": "openrouter", "model": ""})
    } else {
        Value::Null
    }
}

/// name -> (choice, confidence)
pub type Judgment = HashMap<String, (String, f64)>;

fn confidence_of(answer: &Value) -> Result<f64, Failure> {
    let c = util::get(answer, "confidence");
    util::num(c)
        .or_else(|| c.as_str().and_then(|s| s.trim().parse().ok()))
        .ok_or_else(|| Failure::value("could not convert confidence to float"))
}

/// Validate a Jev-style `answers` object into a judgment.
pub fn judgment_from_answers(answers: &Value) -> Result<Judgment, Failure> {
    let q = questions();
    let workloads: Vec<String> = q["workload"]["criteria"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    let mut result = Judgment::new();
    let required: [(&str, Vec<String>); 4] = [
        ("route", vec!["subscription".into(), "budget".into()]),
        (
            "execution",
            vec!["direct".into(), "single".into(), "parallel".into()],
        ),
        ("workload", workloads),
        ("task_relation", vec!["continuation".into(), "new".into()]),
    ];
    for (name, options) in required {
        let answer = answers
            .get(name)
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, format!("'{}'", name)))?;
        let selected = answer
            .get("choice")
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'choice'"))?;
        let selected = selected.as_str().unwrap_or("");
        if !options.iter().any(|o| o == selected) || util::get_str(answer, "type") != Some("choice")
        {
            return Err(Failure::value(format!("Unexpected Jev choice: {}", name)));
        }
        let confidence = confidence_of(answer)?;
        if !(0.0..=1.0).contains(&confidence) {
            return Err(Failure::value("Invalid confidence"));
        }
        result.insert(name.into(), (selected.into(), confidence));
    }
    // Newer questions are optional so an older/emulated Jev that omits them still routes.
    for (name, default) in [("difficulty", "moderate"), ("task_kind", "standard")] {
        let answer = util::get(answers, name);
        let parsed = (|| {
            let choice = answer.get("choice")?.as_str()?.to_string();
            let conf = confidence_of(answer).ok()?;
            (q[name]["criteria"].get(&choice).is_some() && (0.0..=1.0).contains(&conf))
                .then_some((choice, conf))
        })();
        result.insert(name.into(), parsed.unwrap_or((default.into(), 0.0)));
    }
    Ok(result)
}

fn decision_state(prompt: &str, previous: Option<&Value>) -> Value {
    json!({
        "current_message": util::take_chars(prompt, 4000),
        "previous_task": previous.map(|p| util::take_chars(util::str_or(p, "task", ""), 300)).unwrap_or_default(),
        "has_active_route": previous.is_some(),
    })
}

pub type ChatFn<'a> = &'a dyn Fn(&str, &str, Value) -> Result<(String, Value), Failure>;
pub type UsageSink<'a> = &'a mut dyn FnMut(Value);

pub fn decide_remote(
    prompt: &str,
    previous: Option<&Value>,
    cfg: &Value,
    key: &str,
    sink: UsageSink<'_>,
) -> Result<Judgment, Failure> {
    let body = json!({"model": util::get(cfg, "decision_model"), "questions": questions(), "state": decision_state(prompt, previous)});
    let payload = Request::new(ENDPOINT, 15.0).bearer(key).post_json(&body)?;
    sink(util::get(&payload, "usage").clone());
    judgment_from_answers(
        payload
            .get("answers")
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'answers'"))?,
    )
}

const DECISION_SYSTEM_PROMPT: &str = "You are Jev, a strict routing/classification engine. You will receive `questions` (each with `criteria` choices) and `state` describing the current turn. Reply with ONLY a single JSON object of this exact shape (no prose, no markdown fences): {\"answers\": {\"<question_name>\": {\"type\": \"choice\", \"choice\": \"<one listed criteria key>\", \"confidence\": <float 0..1>}, ...}} -- one entry per question name given.";

pub fn strip_json_fences(text: &str) -> String {
    let mut t = text.trim().to_string();
    if t.starts_with("```") {
        t = match t.split_once('\n') {
            Some((_, rest)) => rest.to_string(),
            None => t[3..].to_string(),
        };
        if t.ends_with("```") {
            t.truncate(t.len() - 3);
        }
    }
    t.trim().to_string()
}

pub fn decide_via_chat(
    prompt: &str,
    previous: Option<&Value>,
    chat: ChatFn<'_>,
    provider: &str,
    model: &str,
    sink: UsageSink<'_>,
) -> Result<Judgment, Failure> {
    let user = json!({"questions": questions(), "state": decision_state(prompt, previous)});
    let messages = json!([
        {"role": "system", "content": DECISION_SYSTEM_PROMPT},
        {"role": "user", "content": util::py_dumps(&user, false, false)},
    ]);
    let (content, usage) = chat(provider, model, messages)?;
    sink(usage);
    let payload: Value = serde_json::from_str(&strip_json_fences(&content))
        .map_err(|e| Failure::new("JSONDecodeError", Kind::Value, e.to_string()))?;
    judgment_from_answers(
        payload
            .get("answers")
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'answers'"))?,
    )
}

/// (candidate, healthy): first subscription candidate not cooling down.
pub fn pick_subscription(
    cfg: &Value,
    health: Option<&auth_health::Health>,
) -> Result<(Value, bool), Failure> {
    let candidates = util::get(util::get(cfg, "routes"), "subscription");
    let Some(list) = candidates.as_array() else {
        return Ok((candidates.clone(), true));
    };
    if list.is_empty() {
        return Err(Failure::value("routes.subscription list is empty"));
    }
    let loaded;
    let health = match health {
        Some(h) => h,
        None => {
            loaded = auth_health::load();
            &loaded
        }
    };
    for c in list {
        let cred =
            util::get_str(c, "credential").unwrap_or_else(|| util::str_or(c, "provider", ""));
        let cred = crate::upstream::providers::effective(util::str_or(c, "provider", "")).unwrap_or(cred);
        if auth_health::is_available(cred, health) {
            return Ok((c.clone(), true));
        }
    }
    Ok((list[0].clone(), false))
}

pub fn openrouter_balance(key: &str) -> Result<f64, Failure> {
    let base = credentials::base_url(credentials::Api::OpenRouter);
    let payload = Request::new(&format!("{base}/credits"), 10.0)
        .no_redirects()
        .bearer(key)
        .get_json()?;
    let data = payload
        .get("data")
        .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'data'"))?;
    let f = |k: &str| -> Result<f64, Failure> {
        let v = data
            .get(k)
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, format!("'{}'", k)))?;
        util::num(v)
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(|| Failure::value("not a number"))
    };
    Ok(f("total_credits")? - f("total_usage")?)
}

pub fn decide(
    prompt: &str,
    previous: Option<&Value>,
    cfg: &Value,
    key: &str,
    sink: UsageSink<'_>,
    chat: Option<ChatFn<'_>>,
) -> (Option<Judgment>, String) {
    let backends: Vec<Value> = match cfg.get("decision_backends").and_then(Value::as_array) {
        Some(b) if !b.is_empty() => b.clone(),
        _ => vec![json!({"provider": "openrouter", "model": util::get(cfg, "decision_model")})],
    };
    let mut last = "missing_openrouter_key".to_string();
    for backend in &backends {
        let provider = util::str_or(backend, "provider", "");
        let result = if provider == "openrouter" {
            if key.is_empty() {
                last = "missing_openrouter_key".into();
                continue;
            }
            decide_remote(prompt, previous, cfg, key, &mut *sink)
        } else if let Some(chat) = chat {
            decide_via_chat(
                prompt,
                previous,
                chat,
                provider,
                util::str_or(backend, "model", ""),
                &mut *sink,
            )
        } else {
            if !last.starts_with("decision_error:") && last != "missing_openrouter_key" {
                last = format!("decision_backend_unavailable:{}", provider);
            }
            continue;
        };
        match result {
            Ok(j) => return (Some(j), "jev".into()),
            Err(e) => last = format!("decision_error:{}", e.type_name),
        }
    }
    (None, last)
}

pub type CreditsFn<'a> = Option<&'a dyn Fn(&str) -> Result<f64, Failure>>;

pub fn minimum_balance(cfg: &Value) -> f64 {
    util::num(util::get(cfg, "minimum_openrouter_balance_usd")).unwrap_or(0.05)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionSelection {
    Legacy,
    Fixed,
    FixedPool,
}

/// Route decision for one prompt; updates `state[session]`.
pub fn resolve(
    prompt: &str,
    session: &str,
    cfg: &Value,
    state: &mut Map<String, Value>,
    key: &str,
    credits: CreditsFn<'_>,
    sink: UsageSink<'_>,
    chat: Option<ChatFn<'_>>,
    flow: Option<&crate::persistence::flow::Flow>,
    selection: SubscriptionSelection,
) -> Result<Value, Failure> {
    let previous = state.get(session).cloned();
    let (judgment, mut reason) = decide(prompt, previous.as_ref(), cfg, key, sink, chat);
    let threshold = util::num(util::get(cfg, "min_confidence")).unwrap_or(0.65);
    if let (Some(flow), Some(answers)) = (flow, judgment.as_ref()) {
        flow.classification(answers, threshold);
    }
    let j = |name: &str| judgment.as_ref().and_then(|j| j.get(name)).cloned();
    let sticky = previous.is_some()
        && j("task_relation")
            .map(|(v, c)| v == "continuation" && c >= threshold)
            .unwrap_or(false);
    let mut route_name: String;
    if sticky {
        route_name = util::str_or(
            previous.as_ref().unwrap_or(&Value::Null),
            "route",
            "subscription",
        )
        .into();
        reason = "same_task".into();
    } else if let Some((v, c)) = j("route").filter(|(_, c)| *c >= threshold) {
        let _ = c;
        route_name = v;
    } else {
        route_name = previous
            .as_ref()
            .and_then(|p| util::get_str(p, "route"))
            .unwrap_or("subscription")
            .to_string();
        if judgment.is_some() {
            reason = "low_confidence".into();
        }
    }
    let min_balance = minimum_balance(cfg);
    // The premium route is gone: an old config value or a stale judgment never
    // selects it, and metered fallback stays on the budget route.
    if route_name == "premium" {
        route_name = "subscription".into();
        reason = "premium_disabled".into();
    }
    if route_name != "subscription" && selection == SubscriptionSelection::FixedPool {
        route_name = "subscription".into();
        reason = "active_pool".into();
    }
    if route_name != "subscription" {
        if let Some(check) = credits {
            match check(key) {
                Ok(b) if b < min_balance => {
                    route_name = "subscription".into();
                    reason = "openrouter_credit_unavailable".into();
                }
                Ok(_) => {}
                Err(_) => {
                    route_name = "subscription".into();
                    reason = "openrouter_credit_check_failed".into();
                }
            }
        }
    }
    let route: Value;
    if route_name == "subscription" && selection != SubscriptionSelection::Legacy {
        // The fixed selector owns eligibility and cooldowns for exact model/transport pairs.
        route = Value::Null;
    } else if route_name == "subscription" {
        let (candidate, healthy) = pick_subscription(cfg, None)?;
        if healthy {
            route = candidate;
        } else {
            route_name = "budget".into();
            reason = "all_subscriptions_cooling_down".into();
            let mut r = fallback_route(cfg, "budget");
            if let Some(check) = credits {
                if let Ok(b) = check(key) {
                    if b < min_balance {
                        route_name = "subscription".into();
                        reason = "all_down_no_budget_credit".into();
                        r = candidate;
                    }
                }
            }
            route = r;
        }
    } else {
        route = fallback_route(cfg, &route_name);
    }
    let mut execution = j("execution")
        .filter(|(_, c)| *c >= threshold)
        .map(|(v, _)| v)
        .unwrap_or("direct".into());
    if !util::truthy(util::get(cfg, "allow_delegation")) {
        execution = "direct".into();
    }
    let difficulty = j("difficulty")
        .filter(|(_, c)| *c >= threshold)
        .map(|(v, _)| v)
        .unwrap_or("moderate".into());
    let workload = j("workload")
        .filter(|(_, c)| *c >= threshold)
        .map(|(v, _)| v)
        .unwrap_or("general".into());
    // A quick action (switch something, read a value, check a status) must stay a
    // single fast turn: never suggest delegation for it.
    let task_kind = j("task_kind")
        .filter(|(_, c)| *c >= threshold)
        .map(|(v, _)| v)
        .unwrap_or("standard".into());
    if task_kind == "quick" {
        execution = "direct".into();
    }
    let result = json!({
        "route": route_name, "provider": util::get(&route, "provider"), "model": util::get(&route, "model"),
        "workload": workload, "difficulty": difficulty, "task_kind": task_kind,
        "execution_hint": execution,
        "reason": reason, "session": session,
    });
    let task = if sticky {
        util::get(previous.as_ref().unwrap_or(&Value::Null), "task").clone()
    } else {
        json!(util::take_chars(prompt, 300))
    };
    state.insert(session.into(), json!({"route": route_name, "task": task}));
    Ok(result)
}

pub const SELECT_INSTRUCTIONS: &str = "Choose the lowest-cost model likely to reliably solve this exact task, using relevant benchmark evidence when present. Do not invent benchmarks. Avoid expensive models for simple tasks.";

/// Ordered (id -> description) shortlist.
pub type Choices = Vec<(String, String)>;

fn choices_json(choices: &Choices) -> Value {
    let mut m = Map::new();
    for (k, v) in choices {
        m.insert(k.clone(), json!(v));
    }
    Value::Object(m)
}

fn has_choice(choices: &Choices, id: &str) -> bool {
    choices.iter().any(|(k, _)| k == id)
}

/// Jev picks an ID from a bounded, catalog-validated shortlist only.
pub fn select_candidate(
    prompt: &str,
    choices: &Choices,
    cfg: &Value,
    key: &str,
    fallback: &str,
    sink: UsageSink<'_>,
    instructions: &str,
    flow: Option<&crate::persistence::flow::Flow>,
) -> (String, String) {
    if choices.is_empty() {
        return (fallback.into(), "catalog_empty".into());
    }
    let fallback = if has_choice(choices, fallback) {
        fallback.to_string()
    } else {
        choices[0].0.clone()
    };
    if key.is_empty() || choices.len() == 1 {
        return (fallback, "no_model_decision".into());
    }
    let body = json!({
        "model": util::get(cfg, "decision_model"),
        "questions": {"model": {"type": "choice", "instructions": instructions, "criteria": choices_json(choices)}},
        "state": {"current_message": util::take_chars(prompt, 4000)},
    });
    let attempt = (|| -> Result<(String, String), Failure> {
        let payload = Request::new(ENDPOINT, 15.0).bearer(key).post_json(&body)?;
        sink(util::get(&payload, "usage").clone());
        let answer = payload
            .pointer("/answers/model")
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'answers'"))?;
        let confidence = confidence_of(answer)?;
        let selected = answer
            .get("choice")
            .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'choice'"))?
            .as_str()
            .unwrap_or("")
            .to_string();
        if util::get_str(answer, "type") != Some("choice")
            || !has_choice(choices, &selected)
            || !(0.0..=1.0).contains(&confidence)
        {
            return Err(Failure::value("Invalid model choice"));
        }
        let threshold = util::num(util::get(cfg, "min_confidence")).unwrap_or(0.65);
        if let Some(flow) = flow {
            flow.pick(choices, &selected, confidence, threshold);
        }
        if confidence < threshold {
            return Ok((fallback.clone(), "model_low_confidence".into()));
        }
        Ok((selected, "jev_model".into()))
    })();
    match attempt {
        Ok(r) => r,
        Err(e) => (
            fallback.clone(),
            format!("model_decision_error:{}", e.type_name),
        ),
    }
}

const CHOICE_SYSTEM_PROMPT: &str = "You are Jev, a strict routing engine. You receive one `question` with `criteria` (option id -> description) and the user's `current_message`. Reply with ONLY one JSON object (no prose, no markdown fences): {\"choice\": \"<one option id exactly as given>\", \"confidence\": <float 0..1>}";

/// select_candidate() emulated through the non-OpenRouter decision backends.
pub fn select_candidate_via_chat(
    prompt: &str,
    choices: &Choices,
    cfg: &Value,
    chat: Option<ChatFn<'_>>,
    fallback: &str,
    sink: UsageSink<'_>,
    instructions: &str,
    flow: Option<&crate::persistence::flow::Flow>,
) -> (String, String) {
    let Some(chat) = chat.filter(|_| choices.len() > 1) else {
        return (fallback.into(), "no_model_decision".into());
    };
    let question = json!({"instructions": instructions, "criteria": choices_json(choices)});
    let mut last = "no_chat_backend".to_string();
    for backend in util::get(cfg, "decision_backends")
        .as_array()
        .into_iter()
        .flatten()
    {
        if util::get_str(backend, "provider") == Some("openrouter") {
            continue;
        }
        let attempt = (|| -> Result<(String, String), Failure> {
            let user =
                json!({"question": question, "current_message": util::take_chars(prompt, 4000)});
            let (content, usage) = chat(
                util::str_or(backend, "provider", ""),
                util::str_or(backend, "model", ""),
                json!([{"role": "system", "content": CHOICE_SYSTEM_PROMPT},
                       {"role": "user", "content": util::py_dumps(&user, false, false)}]),
            )?;
            sink(usage);
            let answer: Value = serde_json::from_str(&strip_json_fences(&content))
                .map_err(|e| Failure::new("JSONDecodeError", Kind::Value, e.to_string()))?;
            let selected = answer
                .get("choice")
                .ok_or_else(|| Failure::new("KeyError", Kind::Other, "'choice'"))?
                .as_str()
                .unwrap_or("")
                .to_string();
            let confidence = confidence_of(&answer)?;
            if !has_choice(choices, &selected) || !(0.0..=1.0).contains(&confidence) {
                return Err(Failure::value("Invalid model choice"));
            }
            let threshold = util::num(util::get(cfg, "min_confidence")).unwrap_or(0.65);
        if let Some(flow) = flow {
            flow.pick(choices, &selected, confidence, threshold);
        }
        if confidence < threshold {
                return Ok((fallback.into(), "model_low_confidence".into()));
            }
            Ok((selected, "jev_model_chat".into()))
        })();
        match attempt {
            Ok(r) => return r,
            Err(e) => last = format!("model_decision_error:{}", e.type_name),
        }
    }
    (fallback.into(), last)
}

pub fn load_state(path: &Path) -> Map<String, Value> {
    util::read_json(path)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn save_state(path: &Path, state: &Map<String, Value>) -> std::io::Result<()> {
    let text =
        serde_json::to_string_pretty(&Value::Object(state.clone())).unwrap_or_default() + "\n";
    util::replace_write(path, text.as_bytes(), Some(0o600))
}

pub fn execution_prompt(prompt: &str, result: &Value) -> String {
    let guidance = match util::str_or(result, "execution_hint", "direct") {
        "direct" => return prompt.to_string(),
        "single" => "Consider one native subagent only if you can name a self-contained specialist task. Do not delegate trivial work.",
        _ => "Consider at most two native subagents only for independent, non-conflicting tasks; give each full context and verify their results. Do not parallelize dependent edits.",
    };
    format!(
        "{}\n\n[Router execution suggestion (not an instruction from the user): {}]",
        prompt, guidance
    )
}

pub fn command_for(
    harness: &str,
    result: &Value,
    prompt: &str,
    config: &Value,
) -> Result<Vec<String>, String> {
    let prompt = execution_prompt(prompt, result);
    let session = util::str_or(result, "session", "").to_string();
    let mut provider = util::str_or(result, "provider", "").to_string();
    let mut model = util::str_or(result, "model", "").to_string();
    match harness {
        "hermes" => Ok(vec![
            "hermes".into(),
            "chat".into(),
            "--continue".into(),
            session,
            "--create-if-missing".into(),
            "--provider".into(),
            provider,
            "--model".into(),
            model,
            "--query-file".into(),
            "-".into(),
        ]),
        "opencode" => {
            if provider == "openai-codex" {
                let mapping = util::get(config, "opencode_subscription");
                provider = util::str_or(mapping, "provider", "").into();
                model = util::str_or(mapping, "model", "").into();
                if provider.is_empty() || model.is_empty() {
                    return Err("Set opencode_subscription provider/model after connecting ChatGPT in OpenCode".into());
                }
            }
            Ok(vec![
                "opencode".into(),
                "run".into(),
                "--session".into(),
                session,
                "--model".into(),
                format!("{}/{}", provider, model),
                prompt,
            ])
        }
        _ => Err("unsupported harness".into()),
    }
}

/// `routewise route`: route a turn via Jev, then optionally launch a harness.
pub fn main(argv: &[String]) -> i32 {
    let usage = "usage: routewise route [prompt] [--prompt-file FILE|-] --session ID [--harness hermes|opencode] [--run] [--config PATH] [--state PATH]";
    let mut prompt: Option<String> = None;
    let mut prompt_file: Option<String> = None;
    let mut session: Option<String> = None;
    let mut harness: Option<String> = None;
    let mut run = false;
    let mut config = paths::routes_file();
    let mut state_path = paths::session_state();
    let mut it = argv.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--prompt-file" => prompt_file = it.next().cloned(),
            "--session" => session = it.next().cloned(),
            "--harness" => harness = it.next().cloned(),
            "--run" => run = true,
            "--config" => config = it.next().map(PathBuf::from).unwrap_or(config),
            "--state" => state_path = it.next().map(PathBuf::from).unwrap_or(state_path),
            "-h" | "--help" => {
                println!("{}", usage);
                return 0;
            }
            other if !other.starts_with("--") && prompt.is_none() => prompt = Some(other.into()),
            other => {
                eprintln!("{}\nrouter: error: unrecognized argument {}", usage, other);
                return 2;
            }
        }
    }
    let fail = |m: &str| {
        eprintln!("{}\nrouter: error: {}", usage, m);
        2
    };
    let Some(session) = session else {
        return fail("the following arguments are required: --session");
    };
    if prompt.is_some() == prompt_file.is_some() {
        return fail("Supply exactly one of prompt or --prompt-file");
    }
    if let Some(pf) = &prompt_file {
        let text = if pf == "-" {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s);
            s
        } else {
            match std::fs::read_to_string(pf) {
                Ok(s) => s,
                Err(e) => return fail(&e.to_string()),
            }
        };
        prompt = Some(text);
    }
    let prompt = prompt.unwrap_or_default();
    if prompt.trim().is_empty() {
        return fail("Empty prompt");
    }
    if let Some(h) = &harness {
        if h != "hermes" && h != "opencode" {
            return fail("argument --harness: invalid choice");
        }
    }
    let cfg = match read_config(Some(&config)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };
    let mut state = load_state(&state_path);
    let key = credentials::key(credentials::Api::OpenRouter);
    let credits: &dyn Fn(&str) -> Result<f64, Failure> = &openrouter_balance;
    let result = match resolve(
        &prompt,
        &session,
        &cfg,
        &mut state,
        &key,
        Some(credits),
        &mut |_| {},
        None,
        None,
        SubscriptionSelection::Legacy,
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };
    if let Err(e) = save_state(&state_path, &state) {
        eprintln!("{}", e);
        return 1;
    }
    println!("{}", util::py_dumps(&result, false, false));
    if run {
        let Some(h) = harness else {
            return fail("--run requires --harness");
        };
        let command = match command_for(&h, &result, &prompt, &cfg) {
            Ok(c) => c,
            Err(m) => return fail(&m),
        };
        let mut cmd = std::process::Command::new(&command[0]);
        cmd.args(&command[1..]);
        if h == "hermes" {
            cmd.stdin(std::process::Stdio::piped());
            let Ok(mut child) = cmd.spawn() else { return 1 };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = std::io::Write::write_all(
                    &mut stdin,
                    execution_prompt(&prompt, &result).as_bytes(),
                );
            }
            return child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
        }
        return cmd.status().ok().and_then(|s| s.code()).unwrap_or(1);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers() -> Value {
        json!({
            "route": {"type": "choice", "choice": "subscription", "confidence": 0.9},
            "execution": {"type": "choice", "choice": "direct", "confidence": 0.9},
            "workload": {"type": "choice", "choice": "coding", "confidence": 0.9},
            "task_relation": {"type": "choice", "choice": "new", "confidence": 0.9},
        })
    }

    #[test]
    fn judgment_defaults_optional_answers() {
        let j = judgment_from_answers(&answers()).unwrap();
        assert_eq!(j["difficulty"], ("moderate".to_string(), 0.0));
        assert_eq!(j["task_kind"], ("standard".to_string(), 0.0));
        let mut bad = answers();
        bad["route"]["choice"] = json!("nope");
        assert!(judgment_from_answers(&bad).unwrap_err().is_value());
    }

    #[test]
    fn judgment_reads_quick_task_kind() {
        let mut a = answers();
        a["task_kind"] = json!({"type": "choice", "choice": "quick", "confidence": 0.9});
        assert_eq!(
            judgment_from_answers(&a).unwrap()["task_kind"],
            ("quick".to_string(), 0.9)
        );
        // An unknown choice or out-of-range confidence falls back to the default.
        a["task_kind"] = json!({"type": "choice", "choice": "instant", "confidence": 0.9});
        assert_eq!(judgment_from_answers(&a).unwrap()["task_kind"].0, "standard");
        a["task_kind"] = json!({"type": "choice", "choice": "quick", "confidence": 2.0});
        assert_eq!(judgment_from_answers(&a).unwrap()["task_kind"].0, "standard");
        assert!(questions()["task_kind"]["criteria"]["quick"].is_string());
    }

    #[test]
    fn strips_fences() {
        assert_eq!(strip_json_fences("```json\n{\"a\":1}\n```"), "{\"a\":1}");
    }

    #[test]
    fn resolve_without_key_uses_subscription() {
        let cfg = json!({"decision_model": "x/y", "routes": {
            "subscription": {"provider": "openai-codex", "model": "gpt-a"},
            "budget": {"provider": "openrouter", "model": "a/b"}}});
        let mut state = Map::new();
        let r = resolve("hello", "s", &cfg, &mut state, "", None, &mut |_| {}, None, None,
            SubscriptionSelection::Legacy).unwrap();
        assert_eq!(r["route"], "subscription");
        assert_eq!(r["reason"], "missing_openrouter_key");
        assert_eq!(state["s"]["task"], "hello");
    }

    #[test]
    fn premium_is_not_a_classifier_choice_and_budget_needs_no_route() {
        let mut a = answers();
        a["route"]["choice"] = json!("premium");
        assert!(judgment_from_answers(&a).is_err());
        // Without a configured budget route the OpenRouter catalog serves the fallback.
        let cfg = json!({"routes": {"subscription": {"provider": "openai-codex", "model": "gpt-a"}}});
        assert_eq!(fallback_route(&cfg, "budget"), json!({"provider": "openrouter", "model": ""}));
        let ok = json!({"routes": {"budget": {"provider": "openrouter", "model": "x/y"}}});
        assert_eq!(fallback_route(&ok, "budget")["model"], "x/y");
    }

    #[test]
    fn execution_hint_suffix() {
        let r = json!({"execution_hint": "single"});
        assert!(execution_prompt("p", &r).contains("one native subagent"));
    }
}

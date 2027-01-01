//! Bounded, process-local request traces. No prompts, headers, session or turn IDs.
use crate::util;
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Mutex};
const ROW_LIMIT: usize = 64;
const EVENT_LIMIT: usize = 64;
static RECENT: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());
use sha2::{Digest, Sha256};
const CALL_LIMIT: usize = 64;
const INDEX_LIMIT: usize = 4096;
type CallHash = [u8; 32];
// None is a tombstone: reuse by a different request must never pick the latest.
static CALLS: Mutex<VecDeque<(CallHash, Option<String>)>> = Mutex::new(VecDeque::new());
type Pending = std::collections::HashMap<(u64, u64), Sha256>;
pub struct Flow(String, String, Mutex<Pending>);

fn predecessor(session: &str, messages: &[Value]) -> Option<String> {
    let mut keys = Vec::new();
    for m in messages.iter().rev().take_while(|m| m["role"] == "tool") {
        let id = m["tool_call_id"].as_str()?;
        if id.trim().is_empty() || keys.len() == CALL_LIMIT { return None; }
        let key: CallHash = Sha256::new().chain_update(session).chain_update(id).finalize().into();
        if keys.contains(&key) { return None; }
        keys.push(key);
    }
    if keys.is_empty() { return None; }
    let calls = CALLS.lock().ok()?;
    let mut previous = None;
    for key in keys {
        let request = calls.iter().find(|(k, _)| *k == key)?.1.as_ref()?;
        if previous.is_some_and(|p| p != request) { return None; }
        previous = Some(request);
    }
    previous.cloned()
}

// Notify viewers without serializing traces or holding the trace lock during I/O.
static REVISION: Mutex<u64> = Mutex::new(0);
static CHANGED: std::sync::Condvar = std::sync::Condvar::new();

fn changed() {
    if let Ok(mut revision) = REVISION.lock() {
        *revision = revision.wrapping_add(1);
        CHANGED.notify_all();
    }
}

pub fn wait_for_change(previous: u64) -> Option<u64> {
    let (revision, _) = CHANGED.wait_timeout_while(
        REVISION.lock().ok()?, std::time::Duration::from_secs(5), |n| *n == previous,
    ).ok()?;
    Some(*revision)
}

fn insert(q: &mut VecDeque<Value>, row: Value) {
    q.push_front(row);
    trim(q);
}
fn trim(q: &mut VecDeque<Value>) {
    while q.len() > ROW_LIMIT {
        let Some(index) = q.iter().rposition(|r| !r["finished"].is_null()) else {
            return;
        };
        q.remove(index);
    }
}

// Only fixed operator-facing descriptions leave the routing subsystem.
fn public_reason(code: &str) -> Option<&'static str> {
    Some(match code {
        "explicit_model" => "Requested model matched an eligible direct route",
        "profile_rank" => "Ranked eligible models for the requested profile",
        "named_pool_rank" => "Ranked eligible models in the active profile pool",
        "jev" => "The decision backend classified the request",
        "low_confidence" => "Decision confidence was too low for the preferred route",
        "premium_disabled" => "The premium route is no longer selected",
        "missing_openrouter_key" => "The configured decision backend was unavailable",
        "all_subscriptions_cooling_down" => "All subscription routes were cooling down",
        "jev_model" | "jev_model_chat" => {
            "The decision backend selected a model from the shortlist"
        }
        "simple_economy" => "Selected a lower quota option for a simple reply",
        "quick_action" => "Selected the fastest eligible model in the quick-action pool for a direct request",
        "simple_low_confidence" => "Preferred lower quota use for a simple task after an uncertain choice",
        "model_low_confidence" => "Backend choice fell below the confidence threshold",
        "no_model_decision" => "Used the default candidate without a model decision",
        "no_text" => "No new user text; used the subscription route",
        "same_task" => "Reused the model for the same task",
        "same_task_sticky" => "Kept the previous model because it was still eligible",
        "failure_signal" | "failure_redecision" => "Reconsidered routing after a failure signal",
        "fixed_subscription_model" => "Used the configured subscription model",
        "fixed_priority" => "Selected the first eligible model in fixed priority order",
        "all_subscriptions_unavailable" => "No eligible subscription was available",
        "all_subscriptions_exhausted" => "No subscription retry remained",
        "quota_exhausted_failover" => "Tried the next eligible subscription after a failed attempt",
        "free_fallback" => "Restricted fallback to a verified free model",
        "next_free_model" => "Tried the next verified free model after a failed attempt",
        "vision_subscription" => "Selected a subscription that accepts images",
        "claude_worker_delegate" => "Selected the configured Claude Code worker",
        "catalog_unavailable" => "Used the configured model because the catalog was unavailable",
        "subscription_api_adapter" => "Used the available API adapter for the selected provider",
        _ => return None,
    })
}

fn event(row: &mut Value, kind: &str, status: &str, ids: [&str; 3], reason: &str) -> f64 {
    let events = row["events"].as_array_mut().unwrap();
    let previous = events.last().and_then(|e| e["at"].as_f64()).unwrap_or(0.);
    let at = util::now().max(previous);
    let mut entry = json!({"kind":kind,"at":at,"status":status});
    for (key, id) in ["provider", "model", "route"].into_iter().zip(ids) {
        if let Some(id) = model_id(id) {
            entry[key] = json!(id);
        }
    }
    let code = reason
        .split_once("; vision images=")
        .map_or(reason, |(code, _)| code);
    if let Some(reason) = public_reason(code) {
        entry["reason"] = json!(reason);
    }
    let evicted = events.len() == EVENT_LIMIT;
    if evicted {
        events.remove(1);
    } // Keep receipt and newest transitions.
    events.push(entry);
    if evicted {
        row["event_evictions"] = json!(row["event_evictions"].as_u64().unwrap_or(0) + 1);
    }
    at
}

fn execution(row: &mut Value, kind: &str, status: &str, model: &str) -> f64 {
    let provider = row["provider"].as_str().unwrap_or_default().to_owned();
    let route = row["route"].as_str().unwrap_or_default().to_owned();
    event(row, kind, status, [&provider, model, &route], "")
}
fn short(s: &str) -> String {
    util::take_chars(s, 256)
}
// Rejected request bodies and upstream responses may contain arbitrary text.
fn model_id(s: &str) -> Option<&str> {
    (!s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:+@-/".contains(&b)))
    .then_some(s)
}
impl Flow {
    #[cfg(test)]
    pub fn start(
        client: &Value,
        requested: &str,
        scope: Option<&crate::application::orchestration_runtime::Scope>,
    ) -> Self {
        Self::begin(client, requested, scope, util::uuid_hex(), "unknown", None, None)
    }
    pub fn chat(client: &Value, requested: &str, scope: Option<&crate::application::orchestration_runtime::Scope>,
                principal: &str, explicit: &str, messages: &[Value]) -> Self {
        let session = if explicit.trim().is_empty() || principal.is_empty() {
            util::uuid_hex()
        } else {
            util::sha256_hex(format!("flow:v1:{}:{principal}:{explicit}",principal.len()).as_bytes())
        };
        let kind = match messages.last().and_then(|m| m["role"].as_str()) {
            Some("user") => "user",
            Some("tool" | "function") => "tool",
            _ => "unknown",
        };
        let previous = predecessor(&session, messages);
        Self::begin(client, requested, scope, session, kind, None, previous)
    }
    fn dag_session(owner: &str, client: &str, run: &str) -> String {
        util::sha256_hex(json!(["flow:dag:v1", owner, client, run]).to_string().as_bytes())
    }
    pub fn dag(client: &Value, requested: &str, scope: &crate::application::orchestration_runtime::Scope, run: &str, parent: Option<&str>) -> Self {
        Self::begin(client, requested, Some(scope), Self::dag_session(&scope.owner, &scope.client, run),
            if parent.is_some() { "continuation" } else { "unknown" }, parent, None)
    }
    pub fn id(&self) -> &str { &self.0 }
    fn begin(client: &Value, requested: &str, scope: Option<&crate::application::orchestration_runtime::Scope>,
             session: String, kind: &str, parent: Option<&str>, previous: Option<String>) -> Self {
        let id = util::uuid_hex();
        let mut row = json!({
            "id": id, "status": "routing", "phase":"running",
            "session_ref":session, "cycle_kind":kind,
            "requested": model_id(requested).unwrap_or("(invalid)"),
            "machine": client["machine"], "harness": client["harness"],
            "agent": scope.map(|s| short(&s.id)), "source": scope.map(|s| short(&s.client)),
            "role": scope.map(|s| short(&s.role)), "attempts": [], "decisions": [], "events": [], "event_evictions": 0
        });
        if let Some(parent) = parent { row["parent_request"] = json!(parent); }
        if let Some(previous) = previous { row["previous_request"] = json!(previous); }
        row["started"] = json!(event(&mut row, "received", "routing", [""; 3], ""));
        if let Ok(mut q) = RECENT.lock() {
            insert(&mut q, row);
            changed();
        }
        Self(id, session, Mutex::default())
    }
    fn update(&self, f: impl FnOnce(&mut Value)) {
        if let Ok(mut q) = RECENT.lock() {
            if let Some(row) = q.iter_mut().find(|v| v["id"] == self.0) {
                f(row);
                changed();
            }
        }
    }
    pub fn request(&self, messages: usize, tools: usize, stream: bool) {
        self.update(|r| r["input"] = json!({"messages":messages,"tools":tools,"stream":stream}));
    }
    pub fn classification(&self, answers: &crate::routing::router::Judgment, threshold: f64) {
        self.update(|r| {
            r["threshold"] = json!(threshold);
            // Only validated classifier enums; optional difficulty/task_kind may carry a synthetic default.
            for key in ["route", "workload", "execution", "task_relation", "difficulty", "task_kind"] {
                if let Some((choice, confidence)) = answers.get(key) {
                    if !matches!(key, "difficulty" | "task_kind") || *confidence > 0.0 {
                        r["classification"][key] = json!({"choice":choice,"confidence":confidence});
                    }
                }
            }
        });
    }
    pub fn economy(&self, pick: &crate::routing::pool::Candidate, floor: f64, count: usize) {
        self.update(|r| r["economy"] = json!({
            "id":model_id(&pick.ident()), "floor":floor, "count":count,
            "quality":pick.quality, "quota":pick.quota_cost
        }));
    }
    pub fn ranking(&self, candidates: &[crate::routing::pool::Candidate]) {
        let ranked: Vec<_> = candidates.iter().take(20).map(|c| json!({
            "id":model_id(&c.ident()), "score":c.score, "quality":c.quality, "quota":c.quota_cost
        })).collect();
        self.update(|r| r["ranking"] = json!(ranked));
    }
    pub fn pick(&self, choices: &crate::routing::router::Choices, choice: &str, confidence: f64, threshold: f64) {
        let ids: Vec<_> = choices.iter().take(20).filter_map(|(id, _)| model_id(id)).collect();
        self.update(|r| {
            let pick = json!({"choice":model_id(choice),"confidence":confidence,
                "threshold":threshold,"options":ids,"total":choices.len()});
            event(r, "decision", "complete", ["";3], if confidence < threshold { "model_low_confidence" } else { "jev_model" });
            r["events"].as_array_mut().unwrap().last_mut().unwrap()["pick"] = pick;
        });
    }
    pub fn decision(&self, provider: &str, model: &str) {
        self.update(|r| {
            if let Some(a) = r["decisions"].as_array_mut() {
                if a.len() < 8 {
                    a.push(json!(format!("{}/{}", short(provider), short(model))))
                }
            }
            event(r, "decision", "complete", [provider, model, ""], "");
        })
    }
    pub fn routed(&self, provider: &str, model: &str, route: &str, reason: &str) {
        self.update(|r| {
            event(r, "decision", "complete", [provider, model, route], reason);
        });
    }
    pub fn select(&self, provider: &str, model: &str, route: &str, reason: &str) {
        self.update(|r| {
            r["status"] = json!("running");
            r["provider"] = json!(short(provider));
            r["selected"] = json!(short(model));
            r["route"] = json!(short(route));
            r["actual"] = Value::Null;
            event(r, "selected", "running", [provider, model, route], reason);
        })
    }
    fn observe_calls(&self, payload: &Value) {
        let Some(choices) = payload["choices"].as_array() else { return };
        for (i, choice) in choices.iter().enumerate() {
            let message = choice.get("delta").unwrap_or(&choice["message"]);
            let Some(calls) = message["tool_calls"].as_array() else { continue };
            let Ok(mut pending) = self.2.lock() else { return };
            for (j, call) in calls.iter().enumerate() {
                let Some(id) = call["id"].as_str().filter(|s| !s.is_empty()) else { continue };
                let slot = (choice["index"].as_u64().unwrap_or(i as u64), call["index"].as_u64().unwrap_or(j as u64));
                if pending.len() == CALL_LIMIT && !pending.contains_key(&slot) { continue; }
                pending.entry(slot).or_insert_with(|| Sha256::new().chain_update(&self.1)).update(id);
            }
        }
    }
    fn finish_calls(&self, complete: bool) {
        let Ok(mut pending) = self.2.lock() else { return };
        if !complete || pending.is_empty() { pending.clear(); return; }
        let Ok(mut calls) = CALLS.lock() else { return };
        for (_, hash) in pending.drain() {
            let key: CallHash = hash.finalize().into();
            if let Some((_, owner)) = calls.iter_mut().find(|(k, _)| *k == key) {
                *owner = None;
            } else {
                if calls.len() == INDEX_LIMIT { calls.pop_front(); }
                calls.push_back((key, Some(self.0.clone())));
            }
        }
    }
    pub fn observe(&self, payload: &Value) {
        self.observe_calls(payload);
        let usage = payload.get("_provider_usage").unwrap_or(&payload["usage"]);
        let tools = matches!(payload["choices"][0]["finish_reason"].as_str(), Some("tool_calls" | "function_call"));
        if !tools && !usage.is_object() { return; }
        self.update(|r| {
            for (key, alias) in [("input_tokens","prompt_tokens"),("output_tokens","completion_tokens")] {
                if let Some(n) = usage[key].as_u64().or_else(|| usage[alias].as_u64()) {
                    r[key] = json!(n);
                }
            }
            if tools { r["phase"] = json!("waiting_for_tools"); }
        });
    }
    pub fn streaming(&self) {
        self.update(|r| r["phase"] = json!("streaming"));
    }
    pub fn attempt(&self, model: &str) {
        self.finish_calls(false);
        self.update(|r| {
            if r["attempts"].as_array().is_some_and(|a| !a.is_empty()) {
                r["phase"] = json!("retrying");
                for key in ["input_tokens", "output_tokens"] { r.as_object_mut().unwrap().remove(key); }
            }
            execution(r, "attempt", "running", model);
        });
    }
    pub fn fallback(&self, provider: &str, model: &str, route: &str, reason: &str) {
        self.update(|r| {
            r["status"] = json!("routing");
            r["phase"] = json!("fallback");
            event(r, "fallback", "routing", [provider, model, route], reason);
        });
    }
    pub fn end(&self, status: &str) {
        self.update(|r| r["status"] = json!(status));
    }
    pub fn result(&self, provider: &str, model: &str, status: &str) {
        self.finish_calls(status == "complete");
        self.update(|r| {
            r["provider"] = json!(short(provider));
            r["status"] = json!(status);
            let observed = model_id(model).filter(|m| *m != "auto");
            execution(r, "attempt", status, observed.unwrap_or_default());
            if matches!(status, "replayed" | "local") {
                return;
            }
            if status == "complete" {
                r["actual"] = json!(observed);
            }
            let attempt = json!({"provider":short(provider), "status":status,
                "selected":r["selected"], "model":observed.unwrap_or("(not reported)")});
            if let Some(a) = r["attempts"].as_array_mut() {
                if a.len() == 12 {
                    a.remove(0);
                }
                a.push(attempt);
            }
        })
    }
}
impl Drop for Flow {
    fn drop(&mut self) {
        let row = {
            let Ok(mut q) = RECENT.lock() else { return };
            let Some(r) = q.iter_mut().find(|r| r["id"] == self.0) else { return };
            if matches!(r["status"].as_str(), Some("running" | "routing")) {
                r["status"] = json!("stopped")
            };
            let status = r["status"].as_str().unwrap_or("stopped").to_owned();
            let actual = r["actual"].as_str().unwrap_or_default().to_owned();
            r["phase"] = json!("closed");
            r["finished"] = json!(execution(r, "terminal", &status, &actual));
            let row = r.clone();
            trim(&mut q);
            row
        };
        changed();
        crate::persistence::flow_history::record(&row);
    }
}
pub fn snapshot() -> Value {
    let now = util::now();
    RECENT
        .lock()
        .map(|mut q| {
            q.retain(|r| r["finished"].as_f64().map_or(true, |t| now - t < 1800.));
            Value::Array(
                q.iter()
                    .filter(|r| r["finished"].is_null())
                    .chain(q.iter().filter(|r| !r["finished"].is_null()))
                    .cloned()
                    .collect(),
            )
        })
        .unwrap_or_else(|_| json!([]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_dag_session() {
        let session = Flow::dag_session("owner", "client", "secret-run");
        assert_eq!(session, Flow::dag_session("owner", "client", "secret-run"));
        assert_ne!(session, Flow::dag_session("owner", "client", "other"));
        assert_ne!(session, Flow::dag_session("owner", "other", "secret-run"));
        assert_ne!(session, Flow::dag_session("other", "client", "secret-run"));
        assert!(!session.contains("secret-run"));
    }

    #[test]
    fn verified_interleaved_tools() {
        let start = |who, sid, msgs: &[Value]| Flow::chat(&Value::Null,"auto",None,who,sid,msgs);
        let a = start("alpha","secret-session",&[]);
        let b = start("alpha","secret-session",&[]);
        a.observe(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"secret-a"}]}}]}));
        a.observe(&json!({"choices":[{"finish_reason":"tool_calls"}]}));
        a.result("p","m","complete");
        b.observe(&json!({"choices":[{"message":{"tool_calls":[{"id":"secret-b"}]}}]}));
        b.result("p","m","complete");
        let failed = start("alpha","secret-session",&[]);
        failed.observe(&json!({"choices":[{"delta":{"tool_calls":[{"id":"secret-failed"}]}}]}));
        failed.attempt("retry");
        failed.result("p","m","complete");
        let tool = |id: &str| json!({"role":"tool","tool_call_id":id,"content":"secret-data"});
        let prev = |who,sid,msgs: &[Value]| {
            let f = start(who,sid,msgs);
            let rows = snapshot();
            assert!(!rows.to_string().contains("secret-"));
            rows.as_array().unwrap().iter().find(|r| r["id"] == f.id()).unwrap()["previous_request"].clone()
        };
        assert!(prev("alpha","secret-session",&[tool("secret-failed")]).is_null());
        assert!(prev("beta","secret-session",&[tool("secret-a")]).is_null());
        assert!(prev("alpha","other",&[tool("secret-a")]).is_null());
        assert!(prev("alpha","secret-session",&[tool("secret-a"),tool("secret-b")]).is_null());
        assert_eq!(prev("alpha","secret-session",&[tool("secret-a")]),a.id());
        assert_eq!(prev("alpha","secret-session",&[tool("secret-b")]),b.id());
        let c = start("alpha","secret-session",&[]);
        c.observe(&json!({"choices":[{"message":{"tool_calls":[{"id":"secret-b"}]}}]}));
        c.result("p","m","complete");
        assert!(prev("alpha","secret-session",&[tool("secret-b")]).is_null());
    }

    #[test]
    fn verified_cycle_metadata() {
        let start = |principal| Flow::chat(&Value::Null,"auto",None,principal,"PRIVATE",&[json!({"role":"tool","content":"PRIVATE"})]);
        let a = start("one");
        let b = start("one");
        let c = start("two");
        a.fallback("p","m","route","");
        a.attempt("m");
        a.observe(&json!({"choices":[{"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":0,"completion_tokens":4}}));
        let rows = snapshot();
        let row = |f: &Flow| rows.as_array().unwrap().iter().find(|v| v["id"] == f.0).unwrap();
        assert_eq!(row(&a)["session_ref"],row(&b)["session_ref"]);
        assert_ne!(row(&a)["session_ref"],row(&c)["session_ref"]);
        assert_eq!(row(&a)["phase"],"waiting_for_tools");
        assert_eq!(row(&a)["cycle_kind"],"tool");
        assert_eq!(row(&a)["input_tokens"],0);
        assert_eq!(row(&a)["output_tokens"],4);
        assert!(!row(&a).to_string().contains("PRIVATE"));
    }
    #[test]
    fn independent_closed_requests() {
        let a = Flow::start(&Value::Null,"auto",None);
        let b = Flow::start(&Value::Null,"auto",None);
        let id = a.0.clone();
        a.result("p","m","complete");
        drop(a);
        let rows = snapshot();
        let row = |id: &str| rows.as_array().unwrap().iter().find(|v| v["id"] == id).unwrap();
        assert_ne!(row(&id)["session_ref"], row(&b.0)["session_ref"]);
        assert_eq!(row(&id)["phase"], "closed");
        assert_eq!(row(&id)["events"][2]["status"], "complete");
        assert!(row(&id).get("turn_ref").is_none());
    }
    #[test]
    fn economy_records_full_pool_choice() {
        let flow = Flow::start(&Value::Null, "auto", None);
        let pick = crate::routing::pool::Candidate { provider:"p".into(), model:"terra".into(), score:0.4, quality:0.8, quota_cost:0.2, breakdown:vec![] };
        flow.economy(&pick, 0.757, 9);
        let rows = snapshot();
        let row = rows.as_array().unwrap().iter().find(|v| v["id"] == flow.0).unwrap();
        assert_eq!(row["economy"], json!({"id":"p::terra","quality":0.8,"quota":0.2,"floor":0.757,"count":9}));
    }
    #[test]
    fn inspect_validated_pick_before_policy_override() {
        let flow = Flow::start(&Value::Null, "auto", None);
        let choices = vec![("a".into(), "PRIVATE".into()), ("b".into(), "PRIVATE".into())];
        let chat = |_: &str, _: &str, _: Value| Ok((r#"{"choice":"b","confidence":0.4,"reason":"PRIVATE"}"#.into(), Value::Null));
        let cfg = json!({"decision_backends":[{"provider":"fixture"}]});
        let result = crate::routing::router::select_candidate_via_chat("PRIVATE", &choices, &cfg, Some(&chat), "a", &mut |_| flow.decision("fixture", "classifier"), "test", Some(&flow));
        assert_eq!(result.0, "a");
        let rows = snapshot();
        let row = rows.as_array().unwrap().iter().find(|v| v["id"] == flow.0).unwrap();
        assert_eq!(row["events"][2]["pick"]["choice"], "b");
        assert_eq!(row["events"][2]["reason"], "Backend choice fell below the confidence threshold");
        assert_eq!(row["events"][2]["pick"]["confidence"], 0.4);
        assert!(!row.to_string().contains("PRIVATE"));
    }

    #[test]
    fn active_trace_survives_history_churn_and_full_active_capacity() {
        let mut q = VecDeque::new();
        insert(&mut q, json!({"id":"active"}));
        for _ in 0..ROW_LIMIT * 2 {
            insert(&mut q, json!({"finished":1.}));
        }
        assert_eq!(q.len(), ROW_LIMIT);
        for _ in 1..ROW_LIMIT {
            insert(&mut q, json!({}));
        }
        insert(&mut q, json!({"id":"overflow"}));
        assert_eq!(q.len(), ROW_LIMIT + 1);
        assert_eq!(q.back().unwrap()["id"], "active");
        assert_eq!(q.front().unwrap()["id"], "overflow");
    }

    #[test]
    fn capped_events_keep_receipt_and_terminal_and_omit_raw_reasons() {
        let mut row = json!({"events":[]});
        let start = event(&mut row, "received", "routing", [""; 3], "");
        for _ in 0..EVENT_LIMIT * 2 {
            event(
                &mut row,
                "decision",
                "complete",
                ["", "private payload", ""],
                "private-provider-error",
            );
        }
        let finish = event(&mut row, "terminal", "stopped", [""; 3], "");
        let events = row["events"].as_array().unwrap();
        assert_eq!(events.len(), EVENT_LIMIT);
        assert_eq!(row["event_evictions"], EVENT_LIMIT + 2);
        assert_eq!(events[0]["at"], start);
        assert_eq!(events.last().unwrap()["at"], finish);
        assert_eq!(events.last().unwrap()["kind"], "terminal");
        assert!(events
            .iter()
            .all(|e| e["reason"].is_null() && e["model"].is_null()));
        assert!(events
            .windows(2)
            .all(|pair| pair[0]["at"].as_f64() <= pair[1]["at"].as_f64()));
    }
}

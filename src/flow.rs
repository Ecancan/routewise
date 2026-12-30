//! Bounded, process-local request traces. No prompts, headers, session or turn IDs.
use crate::util;
use serde_json::{json, Value};
use std::{collections::VecDeque, sync::Mutex};
const ROW_LIMIT: usize = 64;
const EVENT_LIMIT: usize = 64;
static RECENT: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());
pub struct Flow(String);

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
    if q.len() == ROW_LIMIT {
        let Some(index) = q.iter().rposition(|r| !r["finished"].is_null()) else {
            return;
        };
        q.remove(index);
    }
    q.push_front(row);
}

// Only fixed operator-facing descriptions leave the routing subsystem.
fn public_reason(code: &str) -> Option<&'static str> {
    Some(match code {
        "explicit_model" => "Requested model matched an eligible direct route",
        "profile_rank" => "Ranked eligible models for the requested profile",
        "named_pool_rank" => "Ranked eligible models in the active profile pool",
        "jev" => "The decision backend classified the request",
        "low_confidence" => "Decision confidence was too low for the preferred route",
        "premium_disabled" => "Premium routing is disabled",
        "missing_openrouter_key" => "The configured decision backend was unavailable",
        "all_subscriptions_cooling_down" => "All subscription routes were cooling down",
        "jev_model" | "jev_model_chat" => {
            "The decision backend selected a model from the shortlist"
        }
        "simple_economy" => "Selected a lower quota option for a simple reply",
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
    pub fn start(
        client: &Value,
        requested: &str,
        scope: Option<&crate::orchestration_runtime::Scope>,
    ) -> Self {
        let id = util::uuid_hex();
        let mut row = json!({
            "id": id, "status": "routing",
            "requested": model_id(requested).unwrap_or("(invalid)"),
            "machine": client["machine"], "harness": client["harness"],
            "agent": scope.map(|s| short(&s.id)), "source": scope.map(|s| short(&s.client)),
            "role": scope.map(|s| short(&s.role)), "attempts": [], "decisions": [], "events": [], "event_evictions": 0
        });
        row["started"] = json!(event(&mut row, "received", "routing", [""; 3], ""));
        if let Ok(mut q) = RECENT.lock() {
            insert(&mut q, row);
            changed();
        }
        Self(id)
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
    pub fn classification(&self, answers: &crate::router::Judgment, threshold: f64) {
        self.update(|r| {
            r["threshold"] = json!(threshold);
            // Only validated classifier enums; optional difficulty may have a synthetic default.
            for key in ["route", "workload", "execution", "task_relation", "difficulty"] {
                if let Some((choice, confidence)) = answers.get(key) {
                    if key != "difficulty" || *confidence > 0.0 {
                        r["classification"][key] = json!({"choice":choice,"confidence":confidence});
                    }
                }
            }
        });
    }
    pub fn economy(&self, pick: &crate::pool::Candidate, floor: f64, count: usize) {
        self.update(|r| r["economy"] = json!({
            "id":model_id(&pick.ident()), "floor":floor, "count":count,
            "quality":pick.quality, "quota":pick.quota_cost
        }));
    }
    pub fn ranking(&self, candidates: &[crate::pool::Candidate]) {
        let ranked: Vec<_> = candidates.iter().take(20).map(|c| json!({
            "id":model_id(&c.ident()), "score":c.score, "quality":c.quality, "quota":c.quota_cost
        })).collect();
        self.update(|r| r["ranking"] = json!(ranked));
    }
    pub fn pick(&self, choices: &crate::router::Choices, choice: &str, confidence: f64, threshold: f64) {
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
    pub fn attempt(&self, model: &str) {
        self.update(|r| {
            execution(r, "attempt", "running", model);
        });
    }
    pub fn fallback(&self, provider: &str, model: &str, route: &str, reason: &str) {
        self.update(|r| {
            r["status"] = json!("routing");
            event(r, "fallback", "routing", [provider, model, route], reason);
        });
    }
    pub fn end(&self, status: &str) {
        self.update(|r| r["status"] = json!(status));
    }
    pub fn result(&self, provider: &str, model: &str, status: &str) {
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
        self.update(|r| {
            if matches!(r["status"].as_str(), Some("running" | "routing")) {
                r["status"] = json!("stopped")
            };
            let status = r["status"].as_str().unwrap_or("stopped").to_owned();
            let actual = r["actual"].as_str().unwrap_or_default().to_owned();
            r["finished"] = json!(execution(r, "terminal", &status, &actual));
        })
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
    fn economy_records_full_pool_choice() {
        let flow = Flow::start(&Value::Null, "auto", None);
        let pick = crate::pool::Candidate { provider:"p".into(), model:"terra".into(), score:0.4, quality:0.8, quota_cost:0.2, breakdown:vec![] };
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
        let result = crate::router::select_candidate_via_chat("PRIVATE", &choices, &cfg, Some(&chat), "a", &mut |_| flow.decision("fixture", "classifier"), "test", Some(&flow));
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
        assert_eq!(q.len(), ROW_LIMIT);
        assert_eq!(q.back().unwrap()["id"], "active");
        assert!(q.iter().all(|r| r["id"] != "overflow"));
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

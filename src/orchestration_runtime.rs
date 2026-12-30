//! Server-only authority and lifetime of a run. The registry never stores prompts.
use crate::{
    custom, dashboard_users, ledger, management,
    server::{App, Req, Sink},
    orchestration_scheduler::{Agent, Scheduler, SchedulerConfig},
    util,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Mutex, time::Instant};

pub struct Runtime {
    pub scheduler: Scheduler,
    bindings: Value,
    runs: Mutex<HashMap<(String, String), Run>>,
}
struct Run {
    agent: Agent,
    created: Instant,
    owner: String,
    client: String,
    role: String,
    depth: u64,
    complete: Option<(i64, String)>,
    subscription: bool,
}
pub struct Scope {
    pub orchestration: String,
    pub id: String,
    pub owner: String,
    pub client: String,
    pub role: String,
    pub version: u64,
    pub depth: u64,
    pub parent: Option<i64>,
    pub exclude: Option<String>,
    pub subscription: bool,
    pub agent: Agent,
}
fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().filter(|s| !s.is_empty())
}
fn granted<'a>(cfg: &'a Value, b: &Value, id: &str) -> Option<&'a Value> {
    let owner = text(b, "owner")?;
    let client = &cfg["orchestration"]["clients"][text(b, "client")?];
    let a = &cfg["orchestration"]["agents"][id];
    (client["enabled"] == true
        && client["owner"] == owner
        && a["owner"] == owner
        && client["agents"].as_array()?.iter().any(|v| v == id))
    .then_some(a)
}
pub fn providers(cfg: &Value) -> Vec<String> {
    let mut p = [
        "openai-api",
        "anthropic-api",
        "openai-codex",
        "anthropic",
        "claude-code",
        "opencode-go",
        "openrouter",
    ]
    .map(String::from)
    .to_vec();
    p.extend(
        custom::entries(cfg)
            .iter()
            .filter_map(|v| text(v, "id").map(String::from)),
    );
    p
}
impl Runtime {
    pub fn new(cfg: &Value, shared: &str) -> Result<Self, String> {
        let policy = cfg["orchestration"]
            .get("scheduler")
            .map(SchedulerConfig::parse)
            .transpose()?
            .unwrap_or_default();
        let scheduler =
            Scheduler::new(policy, providers(cfg)).map_err(|_| "Unknown scheduler provider")?;
        let bindings: Value = serde_json::from_str(
            &crate::orchestration_compat::bindings()?,
        )
        .map_err(|_| "Invalid Orchestration bindings")?;
        for (digest, b) in bindings.as_object().ok_or("Invalid Orchestration bindings")? {
            if digest.len() != 64
                || !digest.bytes().all(|v| v.is_ascii_hexdigit())
                || digest.eq_ignore_ascii_case(&util::sha256_hex(shared.as_bytes()))
                || text(b, "owner").is_none()
                || text(b, "client").is_none()
            {
                return Err("Invalid Orchestration binding".into());
            }
        }
        Ok(Self {
            scheduler,
            bindings,
            runs: Mutex::default(),
        })
    }
    pub fn binding(&self, req: &Req) -> Option<&Value> {
        if req.headers.get_all("authorization").iter().count() != 1 {
            return None;
        }
        let token = req.header("Authorization").strip_prefix("Bearer ")?;
        if token.len() < 32 {
            return None;
        }
        self.bindings.get(util::sha256_hex(token.as_bytes()))
    }
    pub fn scope(&self, req: &Req, cfg: &Value, body: &mut Value) -> Option<Scope> {
        let b = self.binding(req)?;
        self.scope_with(b,cfg,body,None)
    }
    fn scope_with(&self, b: &Value, cfg: &Value, body: &mut Value, managed: Option<&crate::client_tokens::Client>) -> Option<Scope> {
        let owner = text(b, "owner")?;
        let client = text(b, "client")?;
        dashboard_users::public_view(owner)?;
        // Scoped callers cannot supersede the server's system rule.
        let messages = body["messages"].as_array()?;
        if messages.is_empty()
            || messages.iter().any(|v| {
                !matches!(
                    v["role"].as_str(),
                    Some("user" | "assistant" | "tool" | "function")
                )
            })
        {
            return None;
        }
        let m = &body["metadata"];
        let id = text(m, "agent_id")?.to_owned();
        let grant = |id: &str| {
            if let Some(key) = managed {
                let a = &cfg["orchestration"]["agents"][id];
                (key.agents.iter().any(|v|v==id) && a["owner"] == key.owner && a["model"].as_str().is_some_and(|m|key.allows(m))).then_some(a)
            } else { granted(cfg,b,id) }
        };
        let a = grant(&id)?;
        let role = text(a, "role")?;
        let rule = a["rules"].as_array()?.last()?;
        if body["model"] != a["model"]
            || m.get("role").is_some_and(|v| v != role)
            || m.get("rule_version").is_some_and(|v| v != &rule["version"])
            || m.get("priority").is_some()
            || ["owner", "client_id", "client"]
                .iter()
                .any(|k| m.get(k).is_some())
        {
            return None;
        }
        let mut runs = self.runs.lock().ok()?;
        runs.retain(|_, v| v.created.elapsed().as_secs() < 3600);
        if runs.len() >= 4096 {
            return None;
        }
        let mut subscription = m["subscription_only"] == true;
        let review = role == "reviewer" || m["independent_review"] == true;
        let (orchestration, agent, depth, parent, exclude) = if let Some(parent) = m.get("parent_agent_id")
        {
            let orchestration = text(m, "orchestration_id")?;
            let pid = parent.as_str()?;
            let p = runs.get(&(orchestration.into(), pid.into()))?;
            if p.owner != owner
                || p.client != client
                || grant(pid)?["role"] != p.role
                || !matches!(
                    (p.role.as_str(), role),
                    ("orchestrator", "worker" | "reviewer") | ("worker", "reviewer")
                )
                || runs.contains_key(&(orchestration.into(), id.clone()))
            {
                return None;
            }
            let (event, model) = p.complete.as_ref()?;
            subscription |= p.subscription;
            (
                orchestration.to_owned(),
                p.agent.child().ok()?,
                p.depth + 1,
                Some(*event),
                review.then(|| model.clone()),
            )
        } else {
            if m.get("orchestration_id").is_some() || review || role != "orchestrator" {
                return None;
            }
            (
                util::uuid_hex(),
                self.scheduler.new_orchestration().ok()?,
                0,
                None,
                None,
            )
        };
        if m.get("depth").is_some_and(|v| v.as_u64() != Some(depth)) {
            return None;
        }
        let scope = Scope {
            orchestration: orchestration.clone(),
            id: id.clone(),
            owner: owner.into(),
            client: client.into(),
            role: role.into(),
            version: rule["version"].as_u64()?,
            depth,
            parent,
            exclude,
            subscription,
            agent: agent.clone(),
        };
        body["messages"]
            .as_array_mut()?
            .insert(0, json!({"role":"system","content":rule["content"]}));
        runs.insert(
            (orchestration, id),
            Run {
                created: Instant::now(),
                owner: owner.into(),
                client: client.into(),
                agent,
                role: role.into(),
                depth,
                complete: None,
                subscription,
            },
        );
        Some(scope)
    }
    pub fn abandon(&self, scope: &Scope) {
        if let Ok(mut runs) = self.runs.lock() {
            runs.remove(&(scope.orchestration.clone(), scope.id.clone()));
        }
    }
    pub fn complete(&self, scope: &Scope, event: i64, model: &str) {
        if let Some(run) = self
            .runs
            .lock()
            .unwrap()
            .get_mut(&(scope.orchestration.clone(), scope.id.clone()))
        {
            run.complete = Some((event, model.into()));
        }
    }
    pub fn monitor(&self, user: &str, sink: &Sink, legacy: bool) {
        // Scoped direct inference stores the validated request alias (not client metadata) in model_reason.
        let Ok(rows)=ledger::connect().and_then(|db|ledger::query_dicts(&db,"SELECT r.event_id,r.parent_event_id,r.orchestration_id,r.agent_id,r.client_id,r.role,r.depth,r.rule_version,e.ts,e.status,e.provider,e.model,e.total_tokens,e.cost_usd,e.cost_basis,e.latency_ms,e.error_class,CASE WHEN e.route='direct' AND e.reason='explicit_model' THEN NULLIF(e.model_reason,'') END AS requested_model FROM orchestration_runs r JOIN events e ON r.event_id=e.id WHERE r.owner=? AND e.kind='inference' ORDER BY r.event_id DESC LIMIT 200", &[user.to_owned().into()])) else{return sink.error(503,"Monitor unavailable")};
        let mut result = json!({"runs":rows});
        if user == dashboard_users::administrator_email() {
            let s = self.scheduler.snapshot();
            let mut providers = json!({});
            for (id, p) in s.providers {
                providers[id] = json!({"active":p.active,"recent_requests":p.recent_requests,"reserved_requests":p.reserved_requests,"cooldown_remaining_ms":p.cooldown_remaining_ms});
            }
            result["scheduler"] = json!({"active":s.active,"active_children":s.active_children,"queued":s.queued,"providers":providers});
        }
        if legacy { crate::orchestration_compat::response(Some("monitor"), false, &mut result); }
        sink.send_json(200, &result)
    }
}

// Accept one spelling per restriction; never forward routing metadata upstream.
pub fn prepare(app: &App, req: &Req, cfg: &Value, body: &mut Value, scoped_client: Option<&crate::client_tokens::Client>) -> Result<Option<Scope>, ()> {
    let mut meta = body.get("metadata").cloned().unwrap_or(json!({}));
    if !meta.is_object() {
        return Err(());
    }
    crate::orchestration_compat::metadata(body, &mut meta).map_err(|_| ())?;
    for k in [
        "agent_id",
        "orchestration_id",
        "parent_agent_id",
        "role",
        "depth",
        "priority",
        "task_type",
        "subscription_only",
        "independent_review",
        "rule_version",
        "owner",
        "client_id",
        "client",
    ] {
        if let Some(v) = body.as_object_mut().ok_or(())?.remove(k) {
            if meta.get(k).is_some() {
                return Err(());
            }
            meta[k] = v;
        }
    }
    for k in ["subscription_only", "independent_review"] {
        if meta.get(k).is_some_and(|v| !v.is_boolean()) {
            return Err(());
        }
    }
    if let Some(key) = scoped_client.filter(|_| meta.get("agent_id").is_some()) {
        body["metadata"] = meta;
        return app.runtime.scope_with(&json!({"owner":key.owner,"client":key.principal}),cfg,body,Some(key)).map(Some).ok_or(());
    }
    if management::bearer(app, req) || scoped_client.is_some() {
        if [
            "agent_id",
            "parent_agent_id",
            "role",
            "orchestration_id",
            "depth",
            "rule_version",
        ]
        .iter()
        .any(|k| meta.get(k).is_some())
            || meta["independent_review"] == true
            || (scoped_client.is_some() && ["owner", "client_id", "client"].iter().any(|k| meta.get(k).is_some()))
        {
            return Err(());
        }
        body["metadata"] = meta;
        return Ok(None);
    }
    body["metadata"] = meta;
    app.runtime.scope(req, cfg, body).map(Some).ok_or(())
}

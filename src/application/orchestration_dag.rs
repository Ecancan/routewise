//! Private, opt-in DAGs. One SQLite writer holds an exclusive lock for its
//! lifetime. Never hold the DB mutex across scheduler waits or network I/O.
use crate::{
    api::{management, server::{App, Msg, Sink}},
    application::{orchestration_runtime::Scope, orchestration_scheduler::Agent, proxy},
    persistence::paths,
    {util},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock, Weak};

type Result<T> = std::result::Result<T, Fault>;
struct Fault(u16, &'static str);
const BAD: Fault = Fault(400, "Invalid run request");
const MISSING: Fault = Fault(404, "Run or assignment unavailable");
const CONFLICT: Fault = Fault(409, "Run state conflict");
const STORE: Fault = Fault(503, "Run store unavailable");
const DENIED: Fault = Fault(403, "Client workflow scope denied");
impl From<rusqlite::Error> for Fault {
    fn from(_: rusqlite::Error) -> Self {
        STORE
    }
}

#[derive(Default)]
pub struct Engine {
    app: OnceLock<Weak<App>>,
    db: Mutex<Option<Connection>>,
}

fn open() -> Result<Connection> {
    let path = paths::orchestration_runs_file();
    let mut opts = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.create(true)
        .append(true)
        .open(&path)
        .map_err(|_| STORE)?;
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_millis(200))?;
    db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL;
        BEGIN EXCLUSIVE;
        CREATE TABLE IF NOT EXISTS runs(owner TEXT NOT NULL,id TEXT NOT NULL,state TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(owner,id));
        COMMIT;")?;
    recover(&db)?;
    Ok(db)
}
fn load(db: &Connection, user: &str, id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT data FROM runs WHERE owner=? AND id=?",
            [user, id],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|s| {
        let mut run = serde_json::from_str(&s).map_err(|_| STORE)?;
        crate::application::orchestration_compat::stored_run(&mut run).map_err(|_| STORE)?;
        Ok(run)
    })
    .transpose()
}
fn save(db: &Connection, user: &str, run: &Value) -> Result<()> {
    db.execute("INSERT INTO runs(owner,id,state,data) VALUES(?,?,?,?) ON CONFLICT(owner,id) DO UPDATE SET state=excluded.state,data=excluded.data",params![user,run["id"].as_str(),run["status"].as_str(),run.to_string()])?;
    Ok(())
}
fn stop(run: &mut Value, state: &str) {
    run["status"] = json!(state);
    run["finished_at"] = json!(util::now());
    for n in run["nodes"].as_object_mut().unwrap().values_mut() {
        match n["status"].as_str() {
            Some("queued" | "admitting") => n["status"] = json!("cancelled"),
            Some("running") => {
                n["status"] = json!(if state == "interrupted" {
                    "interrupted"
                } else {
                    "cancelled"
                })
            }
            _ => {}
        }
    }
}
fn fields(body: &Value, keys: &[&str]) -> Result<()> {
    if body
        .as_object()
        .is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
    {
        Ok(())
    } else {
        Err(BAD)
    }
}
fn assign(orchestration: &Value, user: &str, node: &mut Value, id: &str) -> Result<()> {
    let a = &orchestration["agents"][id];
    if a["owner"] != user {
        return Err(MISSING);
    }
    let rule = a["rules"].as_array().and_then(|v| v.last()).ok_or(BAD)?;
    node["agent_id"] = json!(id);
    node["role"] = a["role"].clone();
    node["requested_model"] = a["model"].clone();
    node["rule_version"] = rule["version"].clone();
    node["rule"] = rule["content"].clone();
    Ok(())
}
fn plan(orchestration: &Value, user: &str, id: &str, body: &Value) -> Result<Value> {
    fields(
        body,
        &["workflow", "input", "parallelism", "subscription_only"],
    )?;
    let name = body["workflow"].as_str().ok_or(BAD)?;
    let graph = &orchestration["workflows"][name];
    if graph["owner"] != user {
        return Err(MISSING);
    }
    let limit = body
        .get("parallelism")
        .unwrap_or(&json!(2))
        .as_u64()
        .filter(|v| (1..=8).contains(v))
        .ok_or(BAD)?;
    if !body["input"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 16384)
        || body
            .get("subscription_only")
            .is_some_and(|v| !v.is_boolean())
    {
        return Err(BAD);
    }
    let mut nodes = json!({});
    for (key, agent) in graph["nodes"].as_object().ok_or(BAD)? {
        let mut n = json!({"status":"queued","priority":0,"dependencies":[],"leaf":true});
        assign(orchestration, user, &mut n, agent.as_str().ok_or(BAD)?)?;
        nodes[key] = n;
    }
    for edge in graph["edges"].as_array().ok_or(BAD)? {
        nodes[edge[0].as_str().ok_or(BAD)?]["leaf"] = json!(false);
        nodes[edge[1].as_str().ok_or(BAD)?]["dependencies"]
            .as_array_mut()
            .ok_or(BAD)?
            .push(edge[0].clone());
    }
    Ok(
        json!({"id":id,"orchestration_id":util::uuid_hex(),"request":body,"parallelism":limit,"status":"active","created_at":util::now(),"nodes":nodes}),
    )
}
impl Engine {
    fn store<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut lock = self.db.lock().map_err(|_| STORE)?;
        if lock.is_none() {
            *lock = Some(open()?);
        }
        f(lock.as_ref().unwrap())
    }
    pub fn attach(&self, app: &Arc<App>) {
        let _ = self.app.set(Arc::downgrade(app));
        if !paths::orchestration_runs_file().exists() {
            return;
        }
        // The scheduler's budgets are process-local. Don't replay any part of
        // an unfinished run after losing its reservations or send acknowledgments.
        // A locked store is retried on first access; never serve stale active rows.
        let _ = self.store(|_| Ok(()));
    }
}
fn recover(db: &Connection) -> Result<()> {
    let mut q = db.prepare("SELECT owner,id FROM runs WHERE state='active'")?;
    let rows = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (user, id) in rows {
        let mut run = load(db, &user, &id)?.ok_or(STORE)?;
        stop(&mut run, "interrupted");
        save(db, &user, &run)?;
    }
    Ok(())
}
// A newly provisioned account must not inherit private inputs for a reused email.
fn namespace(user: &str) -> Option<String> {
    let created = crate::access::dashboard_users::public_view(user)?["created_at"].as_i64()?;
    Some(format!("{created}:{user}"))
}
impl Engine {
    pub fn panel(
        &self,
        orchestration: &Value,
        user: &str,
        path: Option<&str>,
        method: &str,
        body: Value,
        sink: &Sink,
        legacy: bool,
        managed: Option<&crate::access::client_tokens::Client>,
    ) {
        let Some(owner_namespace) = namespace(user) else {
            return sink.error(403, "Account unavailable");
        };
        let owner = managed.map_or_else(
            || owner_namespace.clone(),
            |c| format!("{}:{}", owner_namespace, c.principal),
        );
        let reply = self.store(|db| {
            let Some(path) = path else {
                if method != "GET" {
                    return Err(BAD);
                }
                let mut q = db.prepare(
                    "SELECT id,state FROM runs WHERE owner=? ORDER BY rowid DESC LIMIT 200",
                )?;
                let rows = q
                    .query_map([&owner], |r| {
                        Ok(json!({"id":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?}))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                return Ok((200, json!(rows)));
            };
            let (id, control) = path
                .split_once('/')
                .map_or((path, None), |(id, c)| (id, Some(c)));
            let old = load(db, &owner, id)?;
            if method == "GET" && control.is_none() {
                let mut run = old.ok_or(MISSING)?;
                if let Some(key) = managed {
                    check_grants(orchestration, key, &run)?;
                    redact_rules(&mut run);
                }
                return Ok((200, run));
            }
            if method != "PUT" {
                return Err(BAD);
            }
            if let Some(action) = control {
                let mut run = old.ok_or(MISSING)?;
                if action == "cancel" && run["status"] == "cancelled" && body == json!({}) {
                    return Ok((200, run));
                }
                if run["status"] != "active" {
                    return Err(CONFLICT);
                }
                match action {
                    "cancel" => {
                        fields(&body, &[])?;
                        stop(&mut run, "cancelled");
                    }
                    "priority" | "reassign" => {
                        let node = body["node"].as_str().ok_or(BAD)?;
                        let n = run["nodes"].get_mut(node).ok_or(MISSING)?;
                        if n["status"] != "queued" {
                            return Err(CONFLICT);
                        }
                        if action == "priority" {
                            fields(&body, &["node", "priority"])?;
                            n["priority"] = json!(body["priority"]
                                .as_u64()
                                .filter(|v| *v <= 100)
                                .ok_or(BAD)?);
                        } else {
                            fields(&body, &["node", "agent_id"])?;
                            assign(
                                orchestration,
                                user,
                                n,
                                body["agent_id"].as_str().ok_or(BAD)?,
                            )?;
                        }
                    }
                    _ => return Err(MISSING),
                }
                save(db, &owner, &run)?;
                return Ok((200, run));
            }
            if let Some(run) = old {
                if let Some(key) = managed {
                    check_grants(orchestration, key, &run)?;
                }
                return if run["request"] == body {
                    let mut run = run;
                    if managed.is_some() {
                        redact_rules(&mut run);
                    }
                    Ok((200, run))
                } else {
                    Err(CONFLICT)
                };
            }
            let mut run = plan(orchestration, user, id, &body)?;
            if let Some(key) = managed {
                check_grants(orchestration, key, &run)?;
            }
            if db.query_row("SELECT count(*) FROM runs WHERE state='active'", [], |r| {
                r.get::<_, usize>(0)
            })? >= 8
            {
                return Err(Fault(429, "Run capacity reached"));
            }
            let app = self.app.get().and_then(Weak::upgrade).ok_or(STORE)?;
            let root = app
                .runtime
                .scheduler
                .new_orchestration()
                .map_err(|_| STORE)?;
            save(db, &owner, &run)?;
            let key = Key {
                owner,
                owner_namespace,
                user: user.to_owned(),
                id: id.to_owned(),
                managed: managed.map(|c| c.principal.clone()),
            };
            tokio::spawn(drive(app, key, root));
            if managed.is_some() {
                redact_rules(&mut run);
            }
            Ok((201, run))
        });
        match reply {
            Ok((status, mut run)) => {
                if legacy {
                    crate::application::orchestration_compat::response(Some("runs"), path.is_some(), &mut run);
                }
                sink.send_json(status, &run)
            }
            Err(Fault(code, msg)) => sink.error(code, msg),
        }
    }
    fn update<T>(&self, key: &Key, f: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
        self.store(|db| {
            let mut run = load(db, &key.owner, &key.id)?.ok_or(STORE)?;
            if run["status"] != "active" {
                return Err(CONFLICT);
            }
            let result = f(&mut run)?;
            save(db, &key.owner, &run)?;
            Ok(result)
        })
    }
    // Durable point of no return. Serialize against cancellation before sending.
    pub fn authorize(&self, c: &Child, provider: &str, model: &str, safe_retry: bool) -> bool {
        self.update(&c.key, |run| {
            let n = &mut run["nodes"][&c.node];
            if n["status"] != if safe_retry { "running" } else { "admitting" } {
                return Err(CONFLICT);
            }
            n["status"] = json!("running");
            n["provider"] = json!(provider);
            n["selected_model"] = json!(model);
            n["sent_at"] = json!(util::now());
            Ok(())
        })
        .is_ok()
    }
}

#[derive(Clone)]
struct Key {
    owner: String,
    owner_namespace: String,
    user: String,
    id: String,
    managed: Option<String>,
}

fn check_grants(
    orchestration: &Value,
    key: &crate::access::client_tokens::Client,
    run: &Value,
) -> Result<()> {
    let id = run["request"]["workflow"].as_str().ok_or(DENIED)?;
    let graph = &orchestration["workflows"][id];
    if graph["owner"] != key.owner || !key.workflows.iter().any(|v| v == id) {
        return Err(DENIED);
    }
    let nodes = run["nodes"].as_object().ok_or(DENIED)?;
    if graph["nodes"]
        .as_object()
        .map_or(true, |g| g.len() != nodes.len())
    {
        return Err(DENIED);
    }
    for (name, node) in nodes {
        let id = node["agent_id"].as_str().ok_or(DENIED)?;
        let agent = &orchestration["agents"][id];
        let model = node["requested_model"].as_str().ok_or(DENIED)?;
        if graph["nodes"][name] != id
            || agent["owner"] != key.owner
            || agent["model"] != model
            || !key.agents.iter().any(|v| v == id)
            || !key.allows(model)
        {
            return Err(DENIED);
        }
    }
    Ok(())
}

fn redact_rules(run: &mut Value) {
    if let Some(nodes) = run["nodes"].as_object_mut() {
        for node in nodes.values_mut().filter_map(Value::as_object_mut) {
            node.remove("rule");
        }
    }
}
pub struct Child {
    key: Key,
    node: String,
    flow: Option<crate::persistence::flow::Flow>,
    pub excluded: Vec<String>,
    pub actual: String,
    pub event: Option<i64>,
    pub error: Option<&'static str>,
}
fn infer(app: &App, root: &Agent, c: &mut Child, run: &Value) -> Option<String> {
    let cfg = app.cfg();
    let managed = match c.key.managed.as_deref() {
        Some(id) => {
            let key = crate::access::client_tokens::by_principal(id)?;
            check_grants(&cfg["orchestration"], &key, run).ok()?;
            Some(key)
        }
        None => None,
    };
    let nodes = &run["nodes"];
    let n = &nodes[&c.node];
    let agent_id = n["agent_id"].as_str()?;
    let a = &cfg["orchestration"]["agents"][agent_id];
    let version = n["rule_version"].as_u64()?;
    if !management::ready_account(&c.key.user)
        || namespace(&c.key.user)? != c.key.owner_namespace
        || a["owner"] != c.key.user
        || a["role"] != n["role"]
        || a["model"] != n["requested_model"]
        || a["rules"][version as usize - 1]["content"] != n["rule"]
    {
        return None;
    }
    let requested = n["requested_model"].as_str()?;
    let mut deps = json!({});
    let mut parent = None;
    let mut parent_request = None;
    let mut depth = 1;
    for id in n["dependencies"].as_array()? {
        let id = id.as_str()?;
        let p = &nodes[id];
        let next = p["depth"].as_u64()? + 1;
        if next > depth {
            depth = next;
            parent_request = p["trace_request"].as_str();
            parent = Some(p["event_id"].as_i64()?)
        }
        deps[id] = p["output"].clone();
        if n["role"] == "reviewer" {
            c.excluded.push(p["actual_model"].as_str()?.into())
        }
    }
    let mut agent = root.clone();
    for _ in 0..depth {
        agent = agent.child().ok()?;
    }
    let scope = Scope {
        agent,
        orchestration: run["orchestration_id"].as_str()?.into(),
        id: c.node.clone(),
        owner: c.key.user.clone(),
        client: managed
            .as_ref()
            .map_or_else(|| "panel".into(), |c| c.principal.clone()),
        role: n["role"].as_str()?.into(),
        version,
        depth,
        parent,
        exclude: None,
        subscription: run["request"]["subscription_only"] == true,
    };
    let client = managed.as_ref().map_or(Value::Null, |c| c.identity(""));
    let turn = proxy::Turn {
        flow: crate::persistence::flow::Flow::dag(&client, requested, &scope, &c.key.id, parent_request),
        sid: util::uuid_hex(),
        turn_id: util::uuid_hex(),
        client,
        eval_ctx: None,
    };
    let output = infer_request(
        app,
        c,
        run,
        &cfg,
        &scope,
        &turn,
        requested,
        &deps,
        n,
        managed.as_ref(),
    );
    c.flow = Some(turn.flow);
    output
}

#[allow(clippy::too_many_arguments)]
fn infer_request(
    app: &App,
    c: &mut Child,
    run: &Value,
    cfg: &Value,
    scope: &Scope,
    turn: &proxy::Turn,
    requested: &str,
    deps: &Value,
    n: &Value,
    managed: Option<&crate::access::client_tokens::Client>,
) -> Option<String> {
    if requested.starts_with("auto-")
        && !requested.contains('/')
        && cfg["orchestration"]["profiles"][requested]["enabled"] != true
    {
        c.error = Some("Auto profile is disabled or unavailable");
        turn.flow.end("error");
        return None;
    }
    let input =
        json!({"input":run["request"]["input"],"node":c.node,"dependencies":deps}).to_string();
    if input.len() > 128 * 1024 {
        turn.flow.end("error");
        return None;
    }
    let body = json!({"max_tokens":4096,"messages":[{"role":"system","content":n["rule"]},{"role":"user","content":input}]});
    let (sink, mut rx) = Sink::new();
    proxy::orchestration_direct::chat(
        app,
        cfg,
        turn,
        &body,
        requested,
        true,
        &sink,
        Some(scope),
        scope.subscription,
        Some(c),
        managed.map(|c| (c, None)),
        None,
    )
    .inspect_err(|_| turn.flow.end("error"))
    .ok()?;
    let Msg::Full {
        status: 200, body, ..
    } = rx.try_recv().ok()?
    else {
        return None;
    };
    let reply: Value = serde_json::from_slice(&body)
        .inspect_err(|_| turn.flow.end("error"))
        .ok()?;
    let choice = &reply["choices"][0];
    let msg = &choice["message"];
    if choice["finish_reason"] != "stop"
        || !msg["tool_calls"].is_null()
        || !msg["function_call"].is_null()
    {
        turn.flow.end("error");
        return None;
    }
    let output = msg["content"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 32768)
        .map(str::to_owned);
    if output.is_none() {
        turn.flow.end("error");
    }
    output
}
fn claim(run: &mut Value) -> Result<Option<(String, Value)>> {
    let nodes = run["nodes"].as_object().ok_or(STORE)?;
    if nodes.values().all(|n| n["status"] == "complete") {
        let mut result = json!({});
        for (id, n) in nodes {
            if n["leaf"] == true {
                result[id] = n["output"].clone()
            }
        }
        run["result"] = result;
        stop(run, "complete");
        return Ok(None);
    }
    if nodes
        .values()
        .filter(|n| matches!(n["status"].as_str(), Some("running" | "admitting")))
        .count()
        >= run["parallelism"].as_u64().ok_or(STORE)? as usize
    {
        return Ok(None);
    }
    let ready = nodes
        .iter()
        .filter(|(_, n)| {
            n["status"] == "queued"
                && n["dependencies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|d| nodes[d.as_str().unwrap()]["status"] == "complete")
        })
        .min_by_key(|(_, n)| std::cmp::Reverse(n["priority"].as_u64()));
    let Some((id, n)) = ready else {
        return Ok(None);
    };
    let depth = n["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| nodes[d.as_str()?]["depth"].as_u64())
        .max()
        .unwrap_or(0)
        + 1;
    let id = id.clone();
    let n = &mut run["nodes"][&id];
    n["status"] = json!("admitting");
    n["depth"] = json!(depth);
    n["started_at"] = json!(util::now());
    Ok(Some((id, run.clone())))
}
async fn drive(app: Arc<App>, key: Key, root: Agent) {
    let mut children = tokio::task::JoinSet::new();
    loop {
        let a = app.clone();
        let k = key.clone();
        let Ok(Ok(job)) = tokio::task::spawn_blocking(move || a.dag.update(&k, claim)).await else {
            return;
        };
        if let Some((node, run)) = job {
            let app = app.clone();
            let key = key.clone();
            let root = root.clone();
            children.spawn_blocking(move || {
                let mut c = Child {
                    key,
                    node,
                    flow: None,
                    excluded: vec![],
                    actual: String::new(),
                    event: None,
                    error: None,
                };
                let output = infer(&app, &root, &mut c, &run);
                let outcome = app.dag.update(&c.key, |run| {
                    let n = &mut run["nodes"][&c.node];
                    n["trace_request"] = json!(c.flow.as_ref().map(crate::persistence::flow::Flow::id));
                    n["event_id"] = json!(c.event);
                    n["actual_model"] = json!(c.actual);
                    n["finished_at"] = json!(util::now());
                    if let Some(text) = output {
                        n["status"] = json!("complete");
                        n["output"] = json!(text)
                    } else {
                        n["status"] = json!("failed");
                        if let Some(error) = c.error {
                            n["error"] = json!(error);
                        }
                        stop(run, "failed")
                    }
                    Ok(())
                });
                if let (Some(flow), Err(Fault(code, _))) = (&c.flow, &outcome) {
                    // A late upstream result must not turn a cancelled run into a completion.
                    flow.end(if *code == 409 { "stopped" } else { "error" });
                }
                outcome
            });
        } else {
            match children.join_next().await {
                Some(Ok(Ok(()))) => {}
                _ => return,
            }
        }
    }
}

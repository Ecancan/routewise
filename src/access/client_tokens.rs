//! Managed bearer credentials; unrelated to the master and panel session.
use crate::{
    persistence::{ledger, paths},
    api::{management, server::{App, Req, Sink}},
    application::proxy,
    {util},
};
use serde_json::{json, Value};
use std::{fs, io};
type Error = (u16, &'static str);
const STORE: Error = (500, "Client credential store unavailable");
const INVALID: Error = (400, "Invalid client request");
const PREFIX: &str = "rw_client_";
const KINDS: &[&str] = &[
    "openidea",
    "zed",
    "jetbrains",
    "vscode",
    "hermes",
    "opencode",
    "acp",
    "openai",
];

pub struct Client {
    pub id: String,
    pub principal: String,
    pub owner: String,
    pub agents: Vec<String>,
    pub workflows: Vec<String>,
    kind: String,
    scope: String,
    label: String,
    models: Option<Vec<String>>,
    revoked: bool,
}
impl Client {
    pub fn unrestricted_models(&self) -> bool {
        !self.revoked && self.models.is_none()
    }

    pub fn allows(&self, id: &str) -> bool {
        !self.revoked
            && self
                .models
                .as_ref()
                .map_or(true, |ids| ids.iter().any(|v| v == id))
    }

    pub fn identity(&self, peer: &str) -> Value {
        json!({"managed_key":self.principal,"machine":self.id,"harness":self.kind,"address":peer})
    }
    fn public(&self) -> Value {
        json!({"id":self.id,"kind":self.kind,"scope":self.scope,"label":self.label,"models":self.models,
            "agents":self.agents,"workflows":self.workflows,"revoked":self.revoked})
    }
}
struct Entry {
    client: Client,
    digest: String,
}
impl Entry {
    fn parse(v: Value) -> Option<Self> {
        let text = |k| v[k].as_str().map(str::to_owned);
        let models = match v.get("models")? {
            Value::Null => None,
            list => Some(strings(list)?),
        };
        Some(Self {
            digest: text("digest")?,
            client: Client {
                id: text("id")?,
                principal: text("principal")?,
                owner: text("owner")?,
                agents: strings(&v["agents"])?,
                workflows: strings(&v["workflows"])?,
                kind: text("kind")?,
                scope: text("scope")?,
                label: text("label")?,
                models,
                revoked: v["revoked"].as_bool()?,
            },
        })
    }
    fn stored(&self) -> Value {
        let mut v = self.client.public();
        v["owner"] = json!(self.client.owner);
        v["principal"] = json!(self.client.principal);
        v["digest"] = json!(self.digest);
        v
    }
    fn issue(&mut self) -> String {
        let token = format!("{PREFIX}{}", util::token_urlsafe(32));
        self.digest = util::sha256_hex(token.as_bytes());
        token
    }
}
fn strings(v: &Value) -> Option<Vec<String>> {
    v.as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}
fn load() -> Result<Vec<Entry>, Error> {
    match fs::read(paths::client_tokens_file()) {
        Ok(bytes) => serde_json::from_slice::<Vec<Value>>(&bytes)
            .map_err(|_| STORE)?
            .into_iter()
            .map(Entry::parse)
            .collect::<Option<_>>()
            .ok_or(STORE),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(STORE),
    }
}
fn active(entry: &Entry) -> bool {
    !entry.client.revoked && management::ready_account(&entry.client.owner)
}
pub fn by_principal(id: &str) -> Option<Client> {
    load()
        .ok()?
        .into_iter()
        .find(|e| e.client.principal == id && active(e))
        .map(|e| e.client)
}
pub fn authenticate(req: &Req) -> Option<Client> {
    if req.headers.get_all("authorization").iter().count() != 1 {
        return None;
    }
    let token = req.header("Authorization").strip_prefix("Bearer ")?;
    if token.strip_prefix(PREFIX)?.len() != 43 {
        return None;
    }
    let digest = util::sha256_hex(token.as_bytes());
    load()
        .ok()?
        .into_iter()
        .find(|e| util::ct_eq(digest.as_bytes(), e.digest.as_bytes()) && active(e))
        .map(|e| e.client)
}
fn owned_ids(cfg: &Value, section: &str, owner: &str) -> Vec<String> {
    cfg["orchestration"][section]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| v["owner"] == owner)
        .map(|(id, _)| id.clone())
        .collect()
}
fn model_ids(list: &Value) -> impl Iterator<Item = &str> {
    list["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["id"].as_str())
}
fn permission(v: &Value, choices: impl FnOnce() -> Vec<String>) -> Result<Vec<String>, Error> {
    let mut ids = strings(v).ok_or(INVALID)?;
    if !ids.is_empty() && {
        let choices = choices();
        ids.iter().any(|id| !choices.contains(id))
    } {
        return Err((400, "Permission is not available"));
    }
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    Ok(ids)
}
fn label(v: &Value) -> Result<String, Error> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or(INVALID)
}
fn post(app: &App, owner: &str, req: &Req) -> Result<Value, Error> {
    if req.header("Origin").is_empty() {
        return Err((403, "Origin required"));
    }
    if req.body.len() > 64 * 1024 {
        return Err((413, "Client request too large"));
    }
    let body: Value = serde_json::from_slice(&req.body).map_err(|_| INVALID)?;
    let action = body["action"].as_str().ok_or(INVALID)?;
    let fields: &[&str] = match action {
        "create" => &[
            "id",
            "kind",
            "scope",
            "label",
            "models",
            "agents",
            "workflows",
        ],
        "update" => &["id", "label", "models", "agents", "workflows"],
        "rotate" | "revoke" | "test" => &["id"],
        _ => return Err(INVALID),
    };
    if body
        .as_object()
        .ok_or(INVALID)?
        .keys()
        .any(|k| k != "action" && !fields.contains(&k.as_str()))
    {
        return Err(INVALID);
    }
    let cfg = app.cfg();
    let agents = body
        .get("agents")
        .map(|v| permission(v, || owned_ids(&cfg, "agents", owner)))
        .transpose()?;
    let workflows = body
        .get("workflows")
        .map(|v| permission(v, || owned_ids(&cfg, "workflows", owner)))
        .transpose()?;
    let models = body
        .get("models")
        .map(|v| {
            if v.is_null() {
                Ok(None)
            } else {
                permission(v, || {
                    model_ids(&proxy::grantable_model_listing(&cfg, &app.key()))
                        .map(str::to_owned)
                        .collect()
                })
                .map(Some)
            }
        })
        .transpose()?;
    let guard = app.client_tokens_write.lock().map_err(|_| STORE)?;
    let mut entries = load()?;
    let mut response = json!({"ok":true});
    if action == "create" {
        if entries.len() >= 1024 {
            return Err((409, "Client credential limit reached"));
        }
        let scope = body
            .get("scope")
            .map_or(Some("client"), Value::as_str)
            .filter(|s| matches!(*s, "client" | "shared"))
            .ok_or(INVALID)?;
        let id = match body.get("id") {
            None => util::uuid_hex(),
            Some(v) if scope == "client" => v
                .as_str()
                .filter(|s| crate::api::orchestration_control::identifier(s))
                .ok_or(INVALID)?
                .to_owned(),
            _ => return Err(INVALID),
        };
        if entries.iter().any(|e| e.client.id == id) {
            return Err((409, "Client ID already exists"));
        }
        let kind = body
            .get("kind")
            .map_or(Some("openai"), Value::as_str)
            .filter(|s| KINDS.contains(s))
            .ok_or(INVALID)?;
        let mut e = Entry {
            digest: String::new(),
            client: Client {
                id,
                kind: kind.into(),
                scope: scope.into(),
                label: label(&body["label"])?,
                owner: owner.into(),
                principal: util::uuid_hex(),
                models: models.unwrap_or(Some(Vec::new())),
                agents: agents.unwrap_or_default(),
                workflows: workflows.unwrap_or_default(),
                revoked: false,
            },
        };
        response["token"] = json!(e.issue());
        entries.push(e);
    } else {
        let id = body["id"].as_str().ok_or(INVALID)?;
        let e = entries
            .iter_mut()
            .find(|e| e.client.id == id && e.client.owner == owner)
            .ok_or((404, "Client not found"))?;
        match action {
            "test" => {
                drop(guard);
                let list = proxy::managed_model_listing(&cfg, &app.key(), &e.client);
                return Ok(
                    json!({"ok":true,"models":model_ids(&list).collect::<Vec<_>>()}),
                );
            }
            "revoke" => {
                e.client.revoked = true;
                e.digest.clear();
            }
            _ if e.client.revoked => return Err((409, "Client is revoked")),
            "rotate" => response["token"] = json!(e.issue()),
            "update" => {
                if let Some(v) = body.get("label") {
                    e.client.label = label(v)?;
                }
                if let Some(v) = models {
                    e.client.models = v;
                }
                if let Some(v) = agents {
                    e.client.agents = v;
                }
                if let Some(v) = workflows {
                    e.client.workflows = v;
                }
            }
            _ => return Err(INVALID),
        }
    }
    util::atomic_json(
        &paths::client_tokens_file(),
        &json!(entries.iter().map(Entry::stored).collect::<Vec<_>>()),
    )
    .map_err(|_| STORE)?;
    Ok(response)
}
fn list(app: &App, owner: &str) -> Result<Value, Error> {
    let entries = load()?;
    let usage = ledger::managed_key_usage().map_err(|_| (503, "Client usage unavailable"))?;
    let clients: Vec<_> = entries
        .iter()
        .filter(|e| e.client.owner == owner)
        .map(|e| {
            let mut row = e.client.public();
            let (requests, tokens, last) =
                usage.get(&e.client.principal).copied().unwrap_or_default();
            row["requests"] = json!(requests);
            row["tokens"] = json!(tokens);
            row["last_used"] = json!(last
                .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
                .map(|ts| ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
            row
        })
        .collect();
    let cfg = app.cfg();
    Ok(
        json!({"clients":clients,"models":model_ids(&proxy::grantable_model_listing(&cfg,&app.key())).collect::<Vec<_>>(),
        "agents":owned_ids(&cfg,"agents",owner),"workflows":owned_ids(&cfg,"workflows",owner)}),
    )
}
pub fn handle(app: &App, req: &Req, sink: &Sink) {
    if !management::local_request(app, req) {
        return sink.error(403, "same-origin request required");
    }
    let Some(owner) = management::session_user(app, req).filter(|u| management::ready_account(u))
    else {
        return sink.error(401, "Sign in to continue");
    };
    if owner != crate::access::dashboard_users::administrator_email() {
        return sink.error(403, "Administrator required");
    }
    let result = match req.method.as_str() {
        "GET" => list(app, &owner),
        "POST" => post(app, &owner, req),
        _ => Err((405, "Method not allowed")),
    };
    match result {
        Ok(data) => sink.send_json(200, &data),
        Err((code, msg)) => sink.error(code, msg),
    }
}

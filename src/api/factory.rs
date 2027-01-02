//! Factory separates administrator panel operations from account-scoped job access.
use super::{
    management,
    server::{App, Req, Sink},
};
use crate::{
    access::dashboard_users,
    application::factory::{self, Fault, Pilot},
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

const JOBS: &str = "/api/factory/jobs";
const POLICIES: &str = "/api/factory/policies";
const REGISTRY: &str = "/api/factory/project-registry";
pub(super) const PROJECTS: &str = "/api/factory/projects";
pub(super) const MAX_BODY: usize = 28 * 1024;

fn subpath<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    path.strip_prefix(prefix)
        .filter(|v| v.is_empty() || v.starts_with('/'))
}
pub(super) fn policy_tail(path: &str) -> Option<&str> {
    subpath(path, POLICIES)
}
pub(super) fn registry_tail(path: &str) -> Option<&str> {
    subpath(path, REGISTRY)
}
pub(super) fn tail(path: &str) -> Option<&str> {
    subpath(path, JOBS)
}

fn send(sink: &Sink, result: Result<(u16, Value), Fault>) {
    match result {
        Ok((code, body)) => sink.send_json(code, &body),
        Err(Fault(code, reason)) => sink.error(code, reason),
    }
}

pub(super) fn handle_policy(app: &App, req: &Req, sink: &Sink, tail: &str, registry: bool) {
    if registry && req.route() == factory::github_app::RETURN && req.method == "GET" {
        if !management::local_request(app, req) { return sink.error(403, "Dashboard origin required"); }
        let query = req.query();
        let unique = |key| query.get(key).filter(|v| v.len() == 1).map(|v| v[0].as_str());
        let location = match (unique("code"), unique("state")) {
            (Some(code), Some(state)) if factory::github_app::valid_code(code) && factory::lower_hex(state, 64) =>
                format!("/dashboard#/orchestration?factory=github&code={code}&state={state}"),
            _ => "/dashboard#/orchestration?factory=github".into(),
        };
        return sink.send(303, vec![("Location".into(), location), ("Cache-Control".into(), "no-store".into()),
            ("Referrer-Policy".into(), "no-referrer".into())], vec![]);
    }
    send(sink, policy_reply(app, req, tail, registry));
}

fn same_site(req: &Req) -> bool {
    matches!(req.header("Sec-Fetch-Site"), "" | "same-origin" | "none")
}

fn policy_reply(app: &App, req: &Req, tail: &str, registry: bool) -> Result<(u16, Value), Fault> {
    if matches!(app.factory, Pilot::Disabled) {
        return Err(Fault(404, "not found"));
    }
    if !management::local_request(app, req)
        || !same_site(req)
        || (matches!(req.method.as_str(), "PUT" | "POST") && req.header("Origin").is_empty())
    {
        return Err(Fault(403, "same-origin panel request required"));
    }
    let _accounts = app
        .account_lock
        .lock()
        .map_err(|_| Fault(503, "accounts unavailable"))?;
    let unauth = Fault(401, "Panel session required");
    if req.headers.contains_key("authorization") {
        return Err(unauth);
    }
    let actor = management::session_user(app, req).ok_or(unauth)?;
    if actor != dashboard_users::administrator_email() || !management::ready_account(&actor) {
        return Err(Fault(403, "Panel administrator required"));
    }
    let Pilot::Enabled(engine) = &app.factory else {
        return Err(Fault(503, "Factory unavailable; contact the operator"));
    };
    if req.body.len() > MAX_BODY {
        return Err(Fault(413, "Factory request too large"));
    }
    match (registry, req.method.as_str(), tail) {
        (false, "GET", "") => engine.policies(),
        (true, "GET", "") => engine.admin_projects(),
        (true, "POST", "/github/start") => {
            let origin = req.header("Origin");
            if !management::allowed_host_request(app, req) { return Err(Fault(403, "Use the HTTPS dashboard to connect GitHub")); }
            engine.github_start(origin, &management::session_cookie(req).ok_or(unauth)?)
        }
        (true, "POST", "/github/finish") => {
            let input = serde_json::from_slice(&req.body).map_err(|_| Fault(400, "Invalid GitHub callback"))?;
            engine.github_finish(&management::session_cookie(req).ok_or(unauth)?, input)
        }
        (true, "POST", "") => {
            let input: factory::registry::Registration = serde_json::from_slice(&req.body)
                .map_err(|_| {
                    Fault(
                        400,
                        "Expected project, owner/repository, branch, connection and test policy",
                    )
                })?;
            engine.register(&actor, input)
        }
        (false, "PUT", project) if project.strip_prefix('/').is_some_and(factory::identifier) => {
            engine.update_policy(&actor, &project[1..], &req.body)
        }
        (true, "PUT", project) if project.strip_prefix('/').is_some_and(factory::identifier) => {
            let invalid = Fault(
                400,
                "Expected revision, enabled and ready dashboard account emails",
            );
            let change: factory::registry::Change =
                serde_json::from_slice(&req.body).map_err(|_| invalid)?;
            if change.revision < 0 || change.accounts.len() > 32 {
                return Err(invalid);
            }
            let mut grants = BTreeMap::new();
            for email in &change.accounts {
                if email.len() > 254 || grants.contains_key(email) {
                    return Err(invalid);
                }
                let owner = dashboard_users::factory_owner(email)
                    .map_err(|_| Fault(503, "accounts unavailable"))?
                    .ok_or(invalid)?;
                grants.insert(email.clone(), owner);
            }
            engine.enroll(&project[1..], &actor, change, grants)
        }
        (_, "PUT", _) | (true, "GET", _) => Err(Fault(404, "not found")),
        _ => Err(Fault(405, "method not allowed")),
    }
}

pub(super) fn handle(app: &App, req: &Req, sink: &Sink, tail: Option<&str>) {
    send(sink, reply(app, req, tail));
}

fn reply(app: &App, req: &Req, tail: Option<&str>) -> Result<(u16, Value), Fault> {
    if matches!(app.factory, Pilot::Disabled) {
        return Err(Fault(404, "not found"));
    }
    if !management::local_request(app, req) || !same_site(req) {
        return Err(Fault(403, "same-origin request required"));
    }
    // Serialize account resolution, admission and revocation with account mutations.
    let _accounts = app
        .account_lock
        .lock()
        .map_err(|_| Fault(503, "accounts unavailable"))?;
    let unauth = || Fault(401, "Factory authentication required");
    let unavailable = |_| Fault(503, "accounts unavailable");
    let headers = req.headers.get_all("authorization");
    let mut auth = headers.iter();
    let owner = if let Some(value) = auth.next() {
        if auth.next().is_some() || management::session_user(app, req).is_some() {
            return Err(unauth());
        }
        let id = value
            .to_str()
            .ok()
            .and_then(|s| s.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
            .and_then(|(_, token)| factory::bearer_owner(token))
            .ok_or_else(unauth)?;
        if !dashboard_users::active_factory_owner(&id).map_err(unavailable)? {
            return Err(unauth());
        }
        id
    } else {
        let email = management::session_user(app, req).ok_or_else(unauth)?;
        if matches!(app.factory, Pilot::Unavailable) {
            return Err(Fault(503, "Factory unavailable; contact the operator"));
        }
        dashboard_users::factory_owner(&email)
            .map_err(unavailable)?
            .ok_or_else(unauth)?
    };
    let Pilot::Enabled(engine) = &app.factory else {
        return Err(Fault(503, "Factory unavailable; contact the operator"));
    };
    if req.body.len() > MAX_BODY {
        return Err(Fault(413, "Factory request too large"));
    }
    let Some(tail) = tail else {
        return if req.method == "GET" {
            engine.discover_projects(&owner)
        } else {
            Err(Fault(405, "method not allowed"))
        };
    };
    if tail.is_empty() {
        if req.method != "POST" {
            return Err(Fault(405, "method not allowed"));
        }
        let headers = req.headers.get_all("idempotency-key");
        let mut keys = headers.iter();
        let key = keys
            .next()
            .and_then(|v| v.to_str().ok())
            .filter(|s| factory::identifier(s))
            .ok_or(Fault(400, "Valid Idempotency-Key required"))?;
        if keys.next().is_some() {
            return Err(Fault(400, "One Idempotency-Key required"));
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Submission {
            project: String,
            task: String,
        }
        let invalid = Fault(400, "Expected project and non-empty task only");
        let body: Submission = serde_json::from_slice(&req.body).map_err(|_| invalid)?;
        if !factory::identifier(&body.project)
            || body.task.trim().is_empty()
            || body.task.len() > factory::MAX_TASK
            || body.task.contains('\0')
        {
            return Err(invalid);
        }
        return engine.start(&owner, key, &body.project, &body.task);
    }
    let rest = &tail[1..];
    let (id, cancel) = rest
        .strip_suffix("/cancel")
        .map_or((rest, false), |id| (id, true));
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Fault(404, "not found"));
    }
    match (req.method.as_str(), cancel) {
        ("GET", false) => engine.status(&owner, id),
        ("POST", true) if req.body.is_empty() => engine.cancel(&owner, id),
        ("POST", true) => Err(Fault(400, "Cancel does not accept a body")),
        _ => Err(Fault(405, "method not allowed")),
    }
}

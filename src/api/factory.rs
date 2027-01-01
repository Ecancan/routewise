//! Session-only pilot control API. An idempotency key belongs to an account,
//! not to the cookie, IP, or any caller-supplied owner or client identifier.

use super::{
    management,
    server::{App, Req, Sink},
};
use crate::{
    access::dashboard_users,
    application::factory::{self, Fault, Pilot},
};
use serde_json::Value;

const JOBS: &str = "/api/factory/jobs";
const POLICIES: &str = "/api/factory/policies";
pub(super) const MAX_BODY: usize = 28 * 1024;

pub(super) fn policy_tail(path: &str) -> Option<&str> {
    path.strip_prefix(POLICIES)
        .filter(|v| v.is_empty() || v.starts_with('/'))
}

pub(super) fn handle_policy(app: &App, req: &Req, sink: &Sink, tail: &str) {
    match policy_reply(app, req, tail) {
        Ok((code, body)) => sink.send_json(code, &body),
        Err(Fault(code, reason)) => sink.error(code, reason),
    }
}

fn policy_reply(app: &App, req: &Req, tail: &str) -> Result<(u16, Value), Fault> {
    if matches!(app.factory, Pilot::Disabled) {
        return Err(Fault(404, "not found"));
    }
    if !management::local_request(app, req)
        || (req.method == "PUT" && req.header("Origin").is_empty())
    {
        return Err(Fault(403, "same-origin panel request required"));
    }
    // Same-origin browser GET does not generally send Origin. Reject browser
    // cross-site reads explicitly, without requiring the browser to forge it.
    if req.method == "GET" && !matches!(req.header("Sec-Fetch-Site"), "" | "same-origin" | "none") {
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
    match (req.method.as_str(), tail) {
        ("GET", "") => engine.policies(),
        ("PUT", project) if project.strip_prefix('/').is_some_and(factory::identifier) => {
            if req.body.len() > MAX_BODY {
                return Err(Fault(413, "Factory request too large"));
            }
            engine.update_policy(&actor, &project[1..], &req.body)
        }
        ("PUT", _) => Err(Fault(404, "not found")),
        _ => Err(Fault(405, "method not allowed")),
    }
}

pub(super) fn tail(path: &str) -> Option<&str> {
    path.strip_prefix(JOBS)
        .filter(|tail| tail.is_empty() || tail.starts_with('/'))
}

pub(super) fn handle(app: &App, req: &Req, sink: &Sink, tail: &str) {
    match reply(app, req, tail) {
        Ok((code, body)) => sink.send_json(code, &body),
        Err(Fault(code, reason)) => sink.error(code, reason),
    }
}

fn reply(app: &App, req: &Req, tail: &str) -> Result<(u16, Value), Fault> {
    if matches!(app.factory, Pilot::Disabled) {
        return Err(Fault(404, "not found"));
    }
    if !management::local_request(app, req) {
        return Err(Fault(403, "same-origin loopback required"));
    }
    // Serialize owner resolution and admission with account removal/recreation.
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
    let engine = match &app.factory {
        Pilot::Enabled(engine) => engine,
        _ => return Err(Fault(503, "Factory unavailable; contact the operator")),
    };
    if req.body.len() > MAX_BODY {
        return Err(Fault(413, "Factory request too large"));
    }
    if tail.is_empty() {
        if req.method != "POST" {
            return Err(Fault(405, "method not allowed"));
        }

        let keys = req.headers.get_all("idempotency-key");
        let mut keys = keys.iter();
        let key = keys
            .next()
            .and_then(|v| v.to_str().ok())
            .filter(|s| factory::identifier(s))
            .ok_or(Fault(400, "Valid Idempotency-Key required"))?;
        if keys.next().is_some() {
            return Err(Fault(400, "One Idempotency-Key required"));
        }
        let invalid = Fault(400, "Expected project and non-empty task only");
        let body = serde_json::from_slice::<Value>(&req.body).map_err(|_| invalid)?;
        let invalid = || Fault(400, "Expected project and non-empty task only");
        if body.as_object().map_or(true, |v| v.len() != 2) {
            return Err(invalid());
        }
        let project = body["project"]
            .as_str()
            .filter(|s| factory::identifier(s))
            .ok_or_else(invalid)?;
        let task = body["task"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= factory::MAX_TASK && !s.contains('\0'))
            .ok_or_else(invalid)?;
        return engine.start(&owner, key, project, task);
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

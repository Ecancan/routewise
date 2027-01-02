//! Panel orders registered targets; only the trusted v2 worker may attest effects.
use super::{identifier, lower_hex, policy, worker, Engine, Fault, Job, ResultOf, DOWN};
use crate::util;
use rusqlite::{params, Connection, OptionalExtension};

use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    time::Instant,
};

const ROLES: [&str; 4] = ["plan", "edit", "fix", "review"];
const INVALID: Fault = Fault(400, "Invalid Factory role policy");

#[derive(Clone)]
pub(super) struct Target {
    adapter: String,
    model: String,
    billing: String,
    roles: Vec<String>,
}
pub(super) type Catalog = BTreeMap<String, Target>;

fn model_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-/.:".contains(&b))
}

pub(super) fn catalog(v: &Value) -> Option<Catalog> {
    let entries: Catalog = v
        .as_object()?
        .iter()
        .map(|(id, row)| {
            if row.as_object()?.len() != 4 {
                return None;
            }
            Some((
                id.clone(),
                Target {
                    adapter: row["adapter"].as_str()?.into(),
                    model: row["model"].as_str()?.into(),
                    billing: row["billing"].as_str()?.into(),
                    roles: row["roles"]
                        .as_array()?
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect::<Option<_>>()?,
                },
            ))
        })
        .collect::<Option<_>>()?;
    if !(1..=16).contains(&entries.len())
        || !entries.iter().all(|(id, t)| {
            identifier(id)
                && identifier(&t.adapter)
                && model_id(&t.model)
                && matches!(t.billing.as_str(), "free" | "subscription")
                && !t.roles.is_empty()
                && t.roles.iter().all(|r| ROLES.contains(&r.as_str()))
                && t.roles.iter().collect::<HashSet<_>>().len() == t.roles.len()
        })
    {
        return None;
    }
    Some(entries)
}

pub(super) fn validate(catalog: &Catalog, input: &Value) -> ResultOf<()> {
    let roles = input["roles"].as_object().ok_or(INVALID)?;
    let limit = input["max_target_attempts"].as_u64().ok_or(INVALID)?;
    if !(1..=3).contains(&limit) || roles.len() != ROLES.len() {
        return Err(INVALID);
    }
    for role in ROLES {
        let order = roles.get(role).and_then(Value::as_array).ok_or(INVALID)?;
        let mut seen = HashSet::new();
        if order.len() > catalog.len()
            || !order.iter().all(|v| {
                v.as_str().is_some_and(|id| {
                    seen.insert(id)
                        && catalog
                            .get(id)
                            .is_some_and(|t| t.roles.iter().any(|r| r == role))
                })
            })
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

pub(super) fn present(entry: &mut Value, catalog: Option<&Catalog>) {
    if let Some(catalog) = catalog {
        if entry.get("roles").is_none() {
            entry["roles"] = json!({"plan":[],"edit":[],"fix":[],"review":[]});
            entry["max_target_attempts"] = json!(1);
        }
        entry["role_targets"] = Value::Object(catalog.iter().map(|(id, t)| (id.clone(),
            json!({"adapter":t.adapter,"model":t.model,"billing":t.billing,"roles":t.roles}))).collect());
    }
}

pub(super) fn schema(db: &Connection) -> ResultOf<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS factory_role_job(
        job_id TEXT PRIMARY KEY, revision INTEGER NOT NULL, snapshot TEXT NOT NULL,
        attempts TEXT NOT NULL DEFAULT '[]', reason TEXT);",
    )?;
    Ok(())
}

pub(super) fn admit(db: &Connection, job: &Job, snapshot: &Value) -> ResultOf<()> {
    db.execute(
        "INSERT INTO factory_role_job(job_id,revision,snapshot) VALUES (?1,?2,?3)",
        params![
            job.id,
            snapshot["revision"].as_i64().ok_or(DOWN)?,
            snapshot.to_string()
        ],
    )?;
    Ok(())
}

pub(super) fn extend_view(db: &Connection, id: &str, view: &mut Value) -> ResultOf<()> {
    let row = db
        .query_row(
            "SELECT revision,attempts,reason FROM factory_role_job WHERE job_id=?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((rev, attempts, reason)) = row {
        view["role_policy_revision"] = json!(rev);
        view["role_attempts"] = serde_json::from_str(&attempts).map_err(|_| DOWN)?;
        if let Some(reason) = reason {
            view["role_reason"] = json!(reason);
        }
    }
    Ok(())
}

pub(super) enum Outcome {
    NotStarted(String),
    Done {
        outcome: String,
        checkpoint: String,
        evidence: Value,
    },
}

fn parse(out: &[u8], role: &str, target: &Target, checkpoint: &str) -> Option<worker::ResultCode> {
    let v: Value = serde_json::from_slice(out).ok()?;
    let n = v.as_object()?.len();
    let outcome = v["outcome"].as_str()?;
    if outcome == "not_started" {
        let reason = v["reason"].as_str()?;
        return (n == 2 && matches!(reason, "quota" | "unavailable" | "capability"))
            .then(|| worker::ResultCode::Role(Outcome::NotStarted(reason.into())));
    }
    if outcome == "failed" && n == 1 {
        return Some(worker::ResultCode::Reply("failed".into()));
    }
    let next = v["checkpoint"].as_str()?;
    let good = match role {
        "plan" => outcome == "planned" && next == checkpoint,
        "review" => outcome == "reviewed" && next == checkpoint,
        "edit" | "fix" => {
            matches!(outcome, "ready" | "retryable_test_failure") && next != checkpoint
        }
        _ => false,
    };
    let evidence = &v["evidence"];
    if n != 3
        || !good
        || !lower_hex(next, checkpoint.len())
        || next.bytes().all(|b| b == b'0')
        || evidence.as_object()?.len() != 3
        || evidence["actual_model"] != target.model
        || evidence["billing"] != target.billing
        || !identifier(evidence["receipt"].as_str()?)
    {
        return None;
    }
    Some(worker::ResultCode::Role(Outcome::Done {
        outcome: outcome.into(),
        checkpoint: next.into(),
        evidence: evidence.clone(),
    }))
}

fn permitted(policy: &Value, role: &str, id: &str, target_attempt: u64) -> bool {
    policy["max_target_attempts"]
        .as_u64()
        .is_some_and(|max| target_attempt <= max)
        && policy["roles"][role]
            .as_array()
            .is_some_and(|order| order.iter().any(|v| v == id))
}

impl Engine {
    fn role_stop(&self, job: &Job, reason: &str, state: &str, quarantine: bool) -> ResultOf<()> {
        self.db()?.execute(
            "UPDATE factory_role_job SET reason=?1 WHERE job_id=?2",
            params![reason, job.id],
        )?;
        self.finish(&job.id, state, quarantine)
    }

    pub(super) fn drive_roles(
        &self,
        job: &Job,
        snapshot: &Value,
        deadline: Instant,
    ) -> ResultOf<()> {
        use worker::ResultCode::*;
        let catalog = job.pin.role_targets.as_ref().ok_or(DOWN)?;
        let mut checkpoint = job.pin.revision.clone();
        let mut role = if snapshot["roles"]["plan"].as_array().ok_or(DOWN)?.is_empty() {
            "edit"
        } else {
            "plan"
        };
        let mut generation = 1;
        let mut attempts = Vec::new();
        loop {
            let order = snapshot["roles"][role].as_array().ok_or(DOWN)?;
            let mut accepted = None;
            let mut ordinal = 0;
            for id in order.iter().filter_map(Value::as_str) {
                if !permitted(snapshot, role, id, ordinal + 1) {
                    break;
                }
                let now = policy::get(&*self.db()?, &job.project)?;
                if !permitted(&now, role, id, ordinal + 1) {
                    continue;
                }
                ordinal += 1;
                let target = catalog.get(id).ok_or(DOWN)?;
                let input = job.bind(json!({"version":2,"job_id":job.id,"project":job.project,"revision":job.pin.revision,
                    "task":job.task,"stage":"work","attempt":generation,"role":role,"target_attempt":ordinal,
                    "checkpoint":checkpoint,"target":{"id":id,"adapter":target.adapter,"model":target.model,"billing":target.billing}}));
                let mut revoked = false;
                let result = worker::invoke(
                    &job.pin.worker,
                    &input,
                    deadline,
                    None,
                    || {
                        if self.cancelling(&job.id)? {
                            return Ok(true);
                        }
                        let current = policy::get(&*self.db()?, &job.project)?;
                        revoked = !permitted(&current, role, id, ordinal);
                        Ok(revoked)
                    },
                    |out| parse(out, role, target, &checkpoint),
                );
                let mut event = json!({"role":role,"attempt":generation,"target_attempt":ordinal,"target":id,
                    "requested_model":target.model,"expected_billing":target.billing});
                let terminal = match result {
                    Role(Outcome::NotStarted(reason)) => {
                        event["reason"] = json!(reason);
                        None
                    }
                    Role(Outcome::Done {
                        outcome,
                        checkpoint: next,
                        evidence,
                    }) => {
                        event["outcome"] = json!(outcome);
                        event["checkpoint"] = json!(next);
                        event["evidence"] = evidence;
                        accepted = Some((outcome, next));
                        None
                    }
                    Reply(s) if s == "failed" => Some(("worker_failed", "failed", false)),
                    BeforeStart(state) => Some(if revoked {
                        ("policy_revoked", "failed", false)
                    } else {
                        (state, state, false)
                    }),
                    Stopped(state) => Some(if revoked {
                        ("policy_revoked", "interrupted", true)
                    } else {
                        (state, state, true)
                    }),
                    _ => Some(("outcome_unknown", "interrupted", true)),
                };
                if let Some((reason, _, _)) = terminal {
                    event["reason"] = json!(reason);
                }
                attempts.push(event);
                self.db()?.execute(
                    "UPDATE factory_role_job SET attempts=?1 WHERE job_id=?2",
                    params![json!(attempts).to_string(), job.id],
                )?;
                if let Some((reason, state, quarantine)) = terminal {
                    return self.role_stop(job, reason, state, quarantine);
                }
                if accepted.is_some() {
                    break;
                }
            }
            let Some((outcome, next)) = accepted else {
                return self.role_stop(job, "no_eligible_target", "failed", false);
            };
            checkpoint = next;
            role = match outcome.as_str() {
                "planned" => "edit",
                "retryable_test_failure" if generation <= job.pin.max_fixes => {
                    generation += 1;
                    self.db()?.execute(
                        "UPDATE jobs SET attempt=?1,updated_at=?2 WHERE id=?3 AND state='working'",
                        params![generation, util::now_i(), job.id],
                    )?;
                    "fix"
                }
                "retryable_test_failure" => {
                    return self.role_stop(job, "fix_limit", "failed", false)
                }
                "ready"
                    if !snapshot["roles"]["review"]
                        .as_array()
                        .ok_or(DOWN)?
                        .is_empty() =>
                {
                    "review"
                }
                "ready" | "reviewed" => break,
                _ => return Err(DOWN),
            };
        }
        if Instant::now() >= deadline {
            return self.finish(&job.id, "timed_out", false);
        }
        let db = self.db()?;
        // Completed stages are also rechecked before claiming the independent publish stage.
        let now = policy::get(&db, &job.project)?;
        let still_allowed = attempts
            .iter()
            .filter(|e| e.get("evidence").is_some())
            .all(|e| {
                permitted(
                    &now,
                    e["role"].as_str().unwrap_or_default(),
                    e["target"].as_str().unwrap_or_default(),
                    e["target_attempt"].as_u64().unwrap_or(u64::MAX),
                )
            });
        if !still_allowed {
            drop(db);
            return self.role_stop(job, "policy_revoked", "failed", false);
        }
        let claimed = db.execute(
            "UPDATE jobs SET state='publishing',updated_at=?1 WHERE id=?2 AND state='working'",
            params![util::now_i(), job.id],
        )?;
        drop(db);
        if claimed == 0 {
            return self.finish(&job.id, "cancelled", false);
        }
        let mut input = job.bind(
            json!({"version":2,"job_id":job.id,"project":job.project,"revision":job.pin.revision,
            "stage":"publish","attempt":generation,"checkpoint":checkpoint}),
        );
        let token = match self.publisher_token(job) {
            Ok(token) => token,
            Err(_) => return self.finish(&job.id, "failed", false),
        };
        if let Some(token) = &token {
            input["publisher_token"] = json!(token);
        }
        let outcome = worker::invoke(
            &job.pin.worker,
            &input,
            deadline,
            None,
            || Ok(false),
            |out| worker::parse(out, job),
        );
        if let Some(token) = token {
            super::github_app::revoke(&token);
        }
        match outcome {
            Published(result) if result.commit_sha == checkpoint => self.published(job, &result),
            Reply(s) if s == "not_published" => self.finish(&job.id, "failed", false),
            BeforeStart(_) => self.finish(&job.id, "failed", false),
            _ => self.finish(&job.id, "publication_unknown", true),
        }
    }
}

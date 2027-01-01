//! Live, task-based evaluation of delivered answers. Never stores message text.

use super::{classifier, store};
use crate::persistence::ledger::{self, DbResult};
use crate::util;
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};

const AWAITING: &str = "awaiting";
const DELIVERED: &str = "delivered";
const LABELED: &str = "labeled";

pub fn feedback_label(verdict: &str) -> Option<&'static str> {
    match verdict {
        "good" => Some("accepted"),
        "bad" => Some("rejected"),
        _ => None,
    }
}

pub fn enabled(cfg: &Value) -> bool {
    util::get(cfg, "evolution")
        .get("live_labeling")
        .map(util::truthy)
        .unwrap_or(true)
}

/// Turn context returned by `observe_request`.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub turn_id: String,
    pub task_id: String,
    #[allow(dead_code)]
    pub label: Option<String>,
}

fn s<'a>(row: &'a Value, key: &str) -> &'a str {
    util::str_or(row, key, "")
}

fn text(m: &Value) -> String {
    match util::get(m, "content") {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn label_turn(
    db: &Connection,
    row: &Value,
    label: &str,
    reason: &str,
    source: &str,
    positive: bool,
    new_task: bool,
    rubric: &str,
    now: f64,
) -> DbResult<()> {
    store::upsert_turn_outcome(
        db,
        &store::TurnOutcome {
            turn_id: s(row, "turn_id"),
            session: s(row, "session"),
            task_id: s(row, "task_id"),
            ts: util::num(util::get(row, "ts")).unwrap_or(0.0) as i64,
            provider: s(row, "provider"),
            model: s(row, "model"),
            workload: s(row, "workload"),
            label,
            credit: classifier::reaction_credit(label).unwrap_or(0.0),
            source,
            reason_code: reason,
            rubric_version: rubric,
            positive_reasoning: positive,
            latency_ms: util::get(row, "latency_ms").as_i64(),
        },
    )?;
    store::refresh_task_outcome(db, s(row, "task_id"), new_task.then_some(now as i64))?;
    Ok(())
}

/// Label the previous turn if this request carries a new user message.
pub fn observe_request(sid: &str, messages: &[Value], failure_signal: bool) -> DbResult<Ctx> {
    let now = util::now();
    let users: Vec<&Value> = messages
        .iter()
        .filter(|m| util::get_str(m, "role") == Some("user"))
        .collect();
    let turn_id = format!("{}:{}", sid, users.len());
    let mut db = store::connect()?;
    let tx = db.transaction()?;
    let row = store::get_session_turn(&tx, sid)?;
    let last_is_user = messages.last().and_then(|m| util::get_str(m, "role")) == Some("user");
    if !last_is_user {
        let ctx = match &row {
            Some(r) => Ctx {
                turn_id: s(r, "turn_id").into(),
                task_id: s(r, "task_id").into(),
                label: None,
            },
            None => {
                store::record_session_turn(
                    &tx,
                    sid,
                    &store::SessionTurn {
                        task_id: &turn_id,
                        turn_id: &turn_id,
                        status: AWAITING,
                        ts: now as i64,
                        ..Default::default()
                    },
                )?;
                Ctx {
                    turn_id: turn_id.clone(),
                    task_id: turn_id.clone(),
                    label: None,
                }
            }
        };
        tx.commit()?;
        return Ok(ctx);
    }
    let latest = users.last().map(|m| text(m)).unwrap_or_default();
    let mut label: Option<String> = None;
    let mut task_id = turn_id.clone();
    if let Some(r) = row.as_ref().filter(|r| s(r, "turn_id") == turn_id) {
        task_id = s(r, "task_id").into();
        if s(r, "status") == DELIVERED {
            label = Some("rejected".into());
            label_turn(
                &tx,
                r,
                "rejected",
                "regenerate",
                "implicit",
                false,
                false,
                classifier::LIVE_RUBRIC_VERSION,
                now,
            )?;
        }
        store::record_session_turn(
            &tx,
            sid,
            &store::SessionTurn {
                task_id: &task_id,
                turn_id: &turn_id,
                provider: s(r, "provider"),
                model: s(r, "model"),
                workload: s(r, "workload"),
                status: AWAITING,
                ts: now as i64,
                ..Default::default()
            },
        )?;
        tx.commit()?;
        return Ok(Ctx {
            turn_id,
            task_id,
            label,
        });
    }
    if let Some(r) = &row {
        let mut reaction = classifier::classify_reaction(&latest);
        if failure_signal
            && reaction
                .as_ref()
                .map(|x| x.label != "rejected")
                .unwrap_or(true)
        {
            reaction = Some(classifier::Reaction {
                label: "rejected",
                positive_reasoning: false,
                reason_code: "failure_signal",
                new_task: false,
            });
        }
        let prev_task = if s(r, "task_id").is_empty() {
            turn_id.clone()
        } else {
            s(r, "task_id").to_string()
        };
        match reaction {
            None => task_id = prev_task,
            Some(re) => {
                task_id = if re.new_task {
                    turn_id.clone()
                } else {
                    prev_task
                };
                if s(r, "status") == DELIVERED {
                    label = Some(re.label.into());
                    label_turn(
                        &tx,
                        r,
                        re.label,
                        re.reason_code,
                        "implicit",
                        re.positive_reasoning,
                        re.new_task,
                        classifier::LIVE_RUBRIC_VERSION,
                        now,
                    )?;
                } else if re.new_task && !s(r, "task_id").is_empty() {
                    store::refresh_task_outcome(&tx, s(r, "task_id"), Some(now as i64))?;
                }
            }
        }
    }
    store::record_session_turn(
        &tx,
        sid,
        &store::SessionTurn {
            task_id: &task_id,
            turn_id: &turn_id,
            status: AWAITING,
            ts: now as i64,
            ..Default::default()
        },
    )?;
    tx.commit()?;
    Ok(Ctx {
        turn_id,
        task_id,
        label,
    })
}

/// A completed answer reached the client: it now awaits the user's reaction.
pub fn turn_delivered(
    sid: &str,
    ctx: &Ctx,
    provider: &str,
    model: &str,
    workload: &str,
    latency_ms: Option<i64>,
) -> DbResult<()> {
    let now = util::now_i();
    let mut db = store::connect()?;
    let tx = db.transaction()?;
    let row = store::get_session_turn(&tx, sid)?;
    let same = row
        .as_ref()
        .map(|r| s(r, "turn_id") == ctx.turn_id)
        .unwrap_or(false);
    let mut total = latency_ms;
    if let (true, Some(r), Some(l)) = (same, row.as_ref(), latency_ms) {
        if let Some(prev) = util::get(r, "latency_ms").as_i64() {
            total = Some(prev + l);
        }
    }
    let status = if same
        && row
            .as_ref()
            .map(|r| s(r, "status") == LABELED)
            .unwrap_or(false)
    {
        LABELED
    } else {
        DELIVERED
    };
    store::record_session_turn(
        &tx,
        sid,
        &store::SessionTurn {
            task_id: &ctx.task_id,
            turn_id: &ctx.turn_id,
            provider,
            model,
            workload,
            latency_ms: total,
            status,
            ts: now,
        },
    )?;
    tx.commit()?;
    Ok(())
}

/// Explicit feedback on a session's last delivered turn; None when nothing to attach to.
pub fn record_feedback(verdict: &str, session: &str, turn_id: &str) -> DbResult<Option<Value>> {
    let verdict = verdict.trim().to_lowercase();
    let Some(label) = feedback_label(&verdict) else {
        return Ok(None);
    };
    let now = util::now();
    let mut db = store::connect()?;
    let tx = db.transaction()?;
    let row = if !turn_id.is_empty() {
        match store::get_turn_outcome(&tx, turn_id)? {
            Some(r) => Some(r),
            None => {
                let sess_key = if session.is_empty() {
                    turn_id
                        .rsplit_once(':')
                        .map(|(a, _)| a)
                        .unwrap_or(turn_id)
                        .to_string()
                } else {
                    session.to_string()
                };
                store::get_session_turn(&tx, &sess_key)?.filter(|r| s(r, "turn_id") == turn_id)
            }
        }
    } else if !session.is_empty() {
        store::get_session_turn(&tx, session)?
    } else {
        store::latest_session_turn(&tx)?
    };
    let Some(row) = row.filter(|r| !s(r, "model").is_empty()) else {
        return Ok(None);
    };
    label_turn(
        &tx,
        &row,
        label,
        &format!("explicit_{}", verdict),
        "explicit",
        false,
        false,
        "explicit-v1",
        now,
    )?;
    if row.get("status").map(|v| !v.is_null()).unwrap_or(false) {
        store::set_session_turn_status(&tx, s(&row, "session"), LABELED)?;
    }
    tx.commit()?;
    Ok(Some(
        json!({"turn_id": row["turn_id"], "task_id": row["task_id"], "provider": row["provider"],
                   "model": row["model"], "label": label}),
    ))
}

#[derive(Default)]
struct Bucket {
    providers: BTreeSet<String>,
    turns: i64,
    scored: i64,
    credit: f64,
    counts: HashMap<String, i64>,
    latency: Vec<i64>,
    tasks: i64,
    one_shot: i64,
    resolved: i64,
    calls: i64,
    errors: i64,
    error_classes: Map<String, Value>,
    cost: f64,
    cost_calls: i64,
}

/// Per-model live evaluation over a rolling window (aggregates only).
pub fn summary(hours: i64) -> DbResult<Value> {
    let now = util::now_i();
    let hours = hours.clamp(1, 24 * 90);
    let since = now - hours * 3600;
    let mut order: Vec<String> = Vec::new();
    let mut models: HashMap<String, Bucket> = HashMap::new();
    let mut bucket = |model: &str| -> String {
        let key = store::normalize_model(model);
        if !models.contains_key(&key) {
            order.push(key.clone());
            models.insert(key.clone(), Bucket::default());
        }
        key
    };
    let db = store::connect()?;
    let turns = store::fetch_turn_outcomes(&db, since)?;
    let mut keyed_turns = Vec::new();
    for t in &turns {
        keyed_turns.push((bucket(s(t, "model")), t));
    }
    let tasks = ledger::query_rows(
        &db,
        "SELECT first_model, resolved, one_shot FROM task_outcomes WHERE started_ts>=?",
        &[SqlValue::Integer(since)],
    )?;
    let mut keyed_tasks = Vec::new();
    for r in &tasks {
        keyed_tasks.push((bucket(r[0].as_str().unwrap_or("")), r));
    }
    let events = ledger::query_rows(
        &db,
        "SELECT provider, model, status, COALESCE(error_class,''), cost_usd FROM events WHERE kind='inference' AND ts>=?",
        &[SqlValue::Integer(since)],
    )?;
    let mut keyed_events = Vec::new();
    for r in &events {
        keyed_events.push((bucket(r[1].as_str().unwrap_or("")), r));
    }
    for (k, t) in keyed_turns {
        let b = models.get_mut(&k).expect("bucket");
        b.providers.insert(s(t, "provider").into());
        b.turns += 1;
        let lbl = s(t, "label");
        if ["accepted", "weak_accept", "rejected", "continued"].contains(&lbl) {
            *b.counts.entry(lbl.into()).or_insert(0) += 1;
        }
        if classifier::reaction_credit(lbl).is_some() {
            b.scored += 1;
            b.credit += util::num(util::get(t, "credit")).unwrap_or(0.0);
        }
        if let Some(l) = util::get(t, "latency_ms").as_i64() {
            b.latency.push(l);
        }
    }
    for (k, r) in keyed_tasks {
        let b = models.get_mut(&k).expect("bucket");
        b.tasks += 1;
        b.resolved += r[1].as_i64().unwrap_or(0);
        b.one_shot += r[2].as_i64().unwrap_or(0);
    }
    for (k, r) in keyed_events {
        let b = models.get_mut(&k).expect("bucket");
        b.providers.insert(r[0].as_str().unwrap_or("").into());
        b.calls += 1;
        if r[2].as_str() != Some("complete") {
            b.errors += 1;
            let cls = r[3]
                .as_str()
                .filter(|c| !c.is_empty())
                .unwrap_or("unclassified")
                .to_string();
            let n = b
                .error_classes
                .get(&cls)
                .and_then(Value::as_i64)
                .unwrap_or(0)
                + 1;
            b.error_classes.insert(cls, json!(n));
        } else if let Some(c) = util::num(&r[4]) {
            b.cost += c;
            b.cost_calls += 1;
        }
    }
    let max_cost = models
        .values()
        .filter(|b| b.cost_calls > 0)
        .map(|b| b.cost / b.cost_calls as f64)
        .fold(0.0f64, f64::max);
    let mut rows: Vec<Value> = Vec::new();
    for key in order {
        let b = &models[&key];
        let acceptance = (b.scored > 0).then(|| b.credit / b.scored as f64);
        let avg_cost = (b.cost_calls > 0).then(|| b.cost / b.cost_calls as f64);
        let cost_factor = match avg_cost {
            Some(c) if max_cost > 0.0 => 1.0 - 0.5 * (c / max_cost),
            _ => 1.0,
        };
        let mut lat = b.latency.clone();
        lat.sort_unstable();
        let c = |k: &str| b.counts.get(k).copied().unwrap_or(0);
        rows.push(json!({
            "model": key, "providers": b.providers.iter().filter(|p| !p.is_empty()).collect::<Vec<_>>(),
            "turns": b.turns, "scored": b.scored, "accepted": c("accepted"), "weak_accept": c("weak_accept"),
            "rejected": c("rejected"), "continued": c("continued"),
            "acceptance": acceptance.map(|a| util::round_to(a, 4)),
            "value_score": acceptance.map(|a| util::round_to(a * cost_factor, 4)),
            "tasks": b.tasks, "resolved_tasks": b.resolved, "one_shot_tasks": b.one_shot,
            "one_shot_rate": (b.tasks > 0).then(|| util::round_to(b.one_shot as f64 / b.tasks as f64, 4)),
            "calls": b.calls, "errors": b.errors,
            "error_rate": (b.calls > 0).then(|| util::round_to(b.errors as f64 / b.calls as f64, 4)),
            "error_classes": b.error_classes,
            "avg_cost_usd": avg_cost.map(|c| util::round_to(c, 6)),
            "latency_p50_ms": lat.get(lat.len() / 2).copied().filter(|_| !lat.is_empty()),
        }));
    }
    rows.sort_by(|a, b| {
        let k = |r: &Value| {
            (
                r["scored"].as_i64().unwrap_or(0),
                r["calls"].as_i64().unwrap_or(0),
            )
        };
        k(b).cmp(&k(a))
    });
    Ok(json!({"hours": hours, "since": since, "until": now, "rows": rows}))
}

//! Outcome tables sharing the ledger sqlite file (never touches `events`).

use crate::persistence::ledger::{self, query_dicts, DbResult};
use crate::util;
use regex::Regex;
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::sync::OnceLock;

const OUTCOMES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS outcomes (
  turn_id TEXT PRIMARY KEY,
  provider TEXT NOT NULL,
  model TEXT NOT NULL,
  workload TEXT NOT NULL,
  label TEXT NOT NULL,
  positive_reasoning INTEGER NOT NULL DEFAULT 0,
  reason_code TEXT NOT NULL,
  rubric_version TEXT NOT NULL,
  answer_ts INTEGER NOT NULL,
  imported_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_outcomes_answer_ts ON outcomes(answer_ts);
CREATE TABLE IF NOT EXISTS outcomes_import_state (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS turn_outcomes (
  turn_id TEXT PRIMARY KEY,
  session TEXT NOT NULL,
  task_id TEXT NOT NULL DEFAULT '',
  ts INTEGER NOT NULL,
  provider TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  model_norm TEXT NOT NULL DEFAULT '',
  workload TEXT NOT NULL DEFAULT '',
  label TEXT NOT NULL DEFAULT '',
  credit REAL NOT NULL DEFAULT 0,
  source TEXT NOT NULL DEFAULT '',
  reason_code TEXT NOT NULL DEFAULT '',
  rubric_version TEXT NOT NULL DEFAULT '',
  positive_reasoning INTEGER NOT NULL DEFAULT 0,
  latency_ms INTEGER,
  recorded_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_turn_outcomes_ts ON turn_outcomes(ts DESC);
CREATE INDEX IF NOT EXISTS idx_turn_outcomes_task ON turn_outcomes(task_id);
CREATE TABLE IF NOT EXISTS task_outcomes (
  task_id TEXT PRIMARY KEY,
  session TEXT NOT NULL,
  first_turn_id TEXT NOT NULL DEFAULT '',
  first_model TEXT NOT NULL DEFAULT '',
  workload TEXT NOT NULL DEFAULT '',
  turns INTEGER NOT NULL DEFAULT 0,
  rejections INTEGER NOT NULL DEFAULT 0,
  resolved INTEGER NOT NULL DEFAULT 0,
  one_shot INTEGER NOT NULL DEFAULT 0,
  started_ts INTEGER NOT NULL,
  closed_ts INTEGER
);
CREATE INDEX IF NOT EXISTS idx_task_outcomes_started ON task_outcomes(started_ts DESC);
CREATE TABLE IF NOT EXISTS session_last_turn (
  session TEXT PRIMARY KEY,
  task_id TEXT NOT NULL DEFAULT '',
  turn_id TEXT NOT NULL DEFAULT '',
  provider TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  workload TEXT NOT NULL DEFAULT '',
  latency_ms INTEGER,
  status TEXT NOT NULL DEFAULT 'pending',
  ts INTEGER NOT NULL
);
";

pub fn connect() -> DbResult<Connection> {
    let db = ledger::connect()?;
    db.execute_batch(OUTCOMES_SCHEMA)?;
    Ok(db)
}

// The importer's own bucket for answers it cannot join to exactly one ledger row.
pub const UNATTRIBUTED_LABEL: &str = "unattributed";
pub const UNATTRIBUTED_BUCKET: &str = "unattributed";

/// One imported first-answer outcome (`outcomes` table, offline importer only).
pub struct Outcome<'a> {
    pub turn_id: String,
    pub provider: &'a str,
    pub model: &'a str,
    pub workload: &'a str,
    pub label: &'a str,
    pub positive_reasoning: bool,
    pub reason_code: &'a str,
}

/// Idempotent: re-importing a turn_id overwrites its row in place.
pub fn upsert_outcome(db: &Connection, o: &Outcome<'_>, rubric: &str, answer_ts: f64) -> DbResult<()> {
    db.execute(
        "INSERT INTO outcomes (turn_id, provider, model, workload, label, positive_reasoning,
                               reason_code, rubric_version, answer_ts, imported_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(turn_id) DO UPDATE SET
           provider=excluded.provider, model=excluded.model, workload=excluded.workload,
           label=excluded.label, positive_reasoning=excluded.positive_reasoning,
           reason_code=excluded.reason_code, rubric_version=excluded.rubric_version,
           answer_ts=excluded.answer_ts, imported_at=excluded.imported_at",
        params![o.turn_id, o.provider, o.model, o.workload, o.label, o.positive_reasoning as i64,
                o.reason_code, rubric, answer_ts as i64, util::now_i()],
    )?;
    Ok(())
}

pub fn get_high_water_mark(db: &Connection) -> DbResult<f64> {
    let mut stmt = db.prepare("SELECT value FROM outcomes_import_state WHERE key='high_water_mark'")?;
    let mut rows = stmt.query([])?;
    Ok(match rows.next()? {
        Some(r) => r.get::<_, String>(0)?.parse().unwrap_or(0.0),
        None => 0.0,
    })
}

pub fn set_high_water_mark(db: &Connection, ts: f64) -> DbResult<()> {
    db.execute(
        "INSERT INTO outcomes_import_state (key, value) VALUES ('high_water_mark', ?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![util::py_float_repr(ts)],
    )?;
    Ok(())
}

/// Delete imported outcomes and the resume point; `events` is never touched.
pub fn reset_outcomes(db: &Connection) -> DbResult<usize> {
    let n: i64 = db.query_row("SELECT COUNT(*) FROM outcomes", [], |r| r.get(0))?;
    db.execute("DELETE FROM outcomes", [])?;
    db.execute("DELETE FROM outcomes_import_state", [])?;
    Ok(n as usize)
}

fn cut(s: &str) -> String {
    util::take_chars(s, 200)
}

/// Canonical model name for grouping (`claude-sonnet-5.5` == `claude-sonnet-5-5`).
pub fn normalize_model(model: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r"[^a-z0-9]+").expect("regex"));
    let text = re
        .replace_all(&model.trim().to_lowercase(), "-")
        .trim_matches('-')
        .to_string();
    if text.is_empty() {
        "unknown".into()
    } else {
        text
    }
}

#[derive(Default)]
pub struct TurnOutcome<'a> {
    pub turn_id: &'a str,
    pub session: &'a str,
    pub task_id: &'a str,
    pub ts: i64,
    pub provider: &'a str,
    pub model: &'a str,
    pub workload: &'a str,
    pub label: &'a str,
    pub credit: f64,
    pub source: &'a str,
    pub reason_code: &'a str,
    pub rubric_version: &'a str,
    pub positive_reasoning: bool,
    pub latency_ms: Option<i64>,
}

pub fn upsert_turn_outcome(db: &Connection, t: &TurnOutcome<'_>) -> DbResult<()> {
    db.execute(
        "INSERT INTO turn_outcomes (turn_id, session, task_id, ts, provider, model, model_norm,
                                    workload, label, credit, source, reason_code,
                                    rubric_version, positive_reasoning, latency_ms, recorded_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(turn_id) DO UPDATE SET
           label=excluded.label, credit=excluded.credit, source=excluded.source,
           reason_code=excluded.reason_code, rubric_version=excluded.rubric_version,
           positive_reasoning=excluded.positive_reasoning,
           latency_ms=COALESCE(excluded.latency_ms, turn_outcomes.latency_ms),
           recorded_at=excluded.recorded_at",
        params![
            cut(t.turn_id),
            cut(t.session),
            cut(t.task_id),
            t.ts,
            t.provider,
            t.model,
            normalize_model(t.model),
            t.workload,
            t.label,
            t.credit,
            t.source,
            t.reason_code,
            t.rubric_version,
            t.positive_reasoning as i64,
            t.latency_ms,
            util::now_i()
        ],
    )?;
    Ok(())
}

fn one(db: &Connection, sql: &str, args: &[SqlValue]) -> DbResult<Option<Value>> {
    Ok(query_dicts(db, sql, args)?.into_iter().next())
}

pub fn get_turn_outcome(db: &Connection, turn_id: &str) -> DbResult<Option<Value>> {
    one(
        db,
        "SELECT * FROM turn_outcomes WHERE turn_id=?",
        &[SqlValue::Text(cut(turn_id))],
    )
}

/// Recompute a task's rollup from its labeled turns (idempotent).
pub fn refresh_task_outcome(
    db: &Connection,
    task_id: &str,
    closed_ts: Option<i64>,
) -> DbResult<Option<Value>> {
    if task_id.is_empty() {
        return Ok(None);
    }
    let rows = ledger::query_rows(
        db,
        "SELECT turn_id, session, model, workload, label, ts FROM turn_outcomes WHERE task_id=? ORDER BY ts, recorded_at",
        &[SqlValue::Text(task_id.into())],
    )?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let labels: Vec<&str> = rows.iter().map(|r| r[4].as_str().unwrap_or("")).collect();
    let rejections = labels.iter().filter(|l| **l == "rejected").count() as i64;
    let resolved = matches!(labels.last(), Some(&"accepted") | Some(&"weak_accept")) as i64;
    let one_shot = (rows.len() == 1 && resolved == 1) as i64;
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    db.execute(
        "INSERT INTO task_outcomes (task_id, session, first_turn_id, first_model, workload,
                                    turns, rejections, resolved, one_shot, started_ts, closed_ts)
         VALUES (?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(task_id) DO UPDATE SET
           turns=excluded.turns, rejections=excluded.rejections, resolved=excluded.resolved,
           one_shot=excluded.one_shot,
           closed_ts=COALESCE(excluded.closed_ts, task_outcomes.closed_ts)",
        params![
            task_id,
            s(&first[1]),
            s(&first[0]),
            s(&first[2]),
            s(&first[3]),
            rows.len() as i64,
            rejections,
            resolved,
            one_shot,
            first[5].as_i64().unwrap_or(0),
            closed_ts
        ],
    )?;
    Ok(Some(
        json!({"task_id": task_id, "turns": rows.len(), "rejections": rejections,
                   "resolved": resolved == 1, "one_shot": one_shot == 1}),
    ))
}

pub fn get_session_turn(db: &Connection, session: &str) -> DbResult<Option<Value>> {
    one(
        db,
        "SELECT * FROM session_last_turn WHERE session=?",
        &[SqlValue::Text(cut(session))],
    )
}

pub fn latest_session_turn(db: &Connection) -> DbResult<Option<Value>> {
    one(
        db,
        "SELECT * FROM session_last_turn ORDER BY ts DESC LIMIT 1",
        &[],
    )
}

#[derive(Default)]
pub struct SessionTurn<'a> {
    pub task_id: &'a str,
    pub turn_id: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub workload: &'a str,
    pub latency_ms: Option<i64>,
    pub status: &'a str,
    pub ts: i64,
}

pub fn record_session_turn(db: &Connection, session: &str, t: &SessionTurn<'_>) -> DbResult<()> {
    let ts = if t.ts != 0 { t.ts } else { util::now_i() };
    db.execute(
        "INSERT INTO session_last_turn (session, task_id, turn_id, provider, model, workload, latency_ms, status, ts)
         VALUES (?,?,?,?,?,?,?,?,?)
         ON CONFLICT(session) DO UPDATE SET
           task_id=excluded.task_id, turn_id=excluded.turn_id, provider=excluded.provider,
           model=excluded.model, workload=excluded.workload, latency_ms=excluded.latency_ms,
           status=excluded.status, ts=excluded.ts",
        params![cut(session), cut(t.task_id), cut(t.turn_id), t.provider, t.model, t.workload, t.latency_ms,
                if t.status.is_empty() { "pending" } else { t.status }, ts],
    )?;
    Ok(())
}

pub fn set_session_turn_status(db: &Connection, session: &str, status: &str) -> DbResult<()> {
    db.execute(
        "UPDATE session_last_turn SET status=? WHERE session=?",
        params![status, cut(session)],
    )?;
    Ok(())
}

pub fn fetch_turn_outcomes(db: &Connection, since: i64) -> DbResult<Vec<Value>> {
    query_dicts(
        db,
        "SELECT * FROM turn_outcomes WHERE ts >= ? ORDER BY ts",
        &[SqlValue::Integer(since)],
    )
}

fn live_to_first_pass(label: &str) -> &'static str {
    match label {
        "accepted" | "weak_accept" => "accepted",
        "rejected" => "rejected_rework",
        _ => "unknown",
    }
}

/// Rows for metrics: live turn_outcomes (mapped labels) plus importer-only outcomes.
pub fn fetch_first_pass_rows(db: &Connection, since: i64) -> DbResult<Vec<Value>> {
    let mut rows = Vec::new();
    for r in ledger::query_rows(
        db,
        "SELECT provider, model, workload, label, positive_reasoning, ts FROM turn_outcomes WHERE ts >= ?",
        &[SqlValue::Integer(since)],
    )? {
        rows.push(json!({"provider": r[0], "model": r[1], "workload": r[2],
                         "label": live_to_first_pass(r[3].as_str().unwrap_or("")),
                         "positive_reasoning": util::truthy(&r[4]), "answer_ts": r[5]}));
    }
    for r in ledger::query_rows(
        db,
        "SELECT provider, model, workload, label, positive_reasoning, answer_ts FROM outcomes
         WHERE answer_ts >= ? AND turn_id NOT IN (SELECT turn_id FROM turn_outcomes)",
        &[SqlValue::Integer(since)],
    )? {
        rows.push(
            json!({"provider": r[0], "model": r[1], "workload": r[2], "label": r[3],
                         "positive_reasoning": util::truthy(&r[4]), "answer_ts": r[5]}),
        );
    }
    Ok(rows)
}

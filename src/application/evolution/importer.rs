//! Offline, opt-in historical importer: Hermes session storage -> `outcomes`.
//!
//! Never run by the live service; only `routewise import-outcomes` invokes it.
//! The Hermes session database is opened read-only. Message text stays in
//! memory just long enough to classify; only labels and route metadata are
//! written. The table name is a flag (`--table`, default `messages`) because
//! Hermes versions differ; a wrong name fails loudly instead of reporting zero.
//! Turn ids are assumed to equal the answer's `platform_message_id`.

use super::{classifier, store};
use crate::persistence::ledger;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub struct Session {
    answer_platform_id: Option<String>,
    answer_ts: f64,
    subsequent: Vec<String>,
}

fn sql_text(v: &SqlValue) -> Option<String> {
    match v {
        SqlValue::Text(s) => Some(s.clone()),
        SqlValue::Integer(i) => Some(i.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        _ => None,
    }
}

fn sql_num(v: &SqlValue) -> f64 {
    match v {
        SqlValue::Integer(i) => *i as f64,
        SqlValue::Real(f) => *f,
        SqlValue::Text(s) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// `(session_id, role, content, platform_message_id, timestamp)` in append order.
type Row = (String, String, String, Option<String>, f64);

fn read_message_rows(db_path: &str, table: &str, since: f64) -> rusqlite::Result<Vec<Row>> {
    let db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // table is an operator-supplied flag, not request input.
    let sql = format!(
        "SELECT session_id, role, content, COALESCE(platform_message_id, message_id), timestamp \
         FROM {} WHERE timestamp >= ?1 ORDER BY session_id, rowid ASC",
        table
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map([since], |r| {
            let v = |i| r.get::<_, SqlValue>(i);
            Ok((
                sql_text(&v(0)?).unwrap_or_default(),
                sql_text(&v(1)?).unwrap_or_default(),
                sql_text(&v(2)?).unwrap_or_default(),
                sql_text(&v(3)?).filter(|s| !s.is_empty()),
                sql_num(&v(4)?),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Per session: the first assistant answer plus the user messages after it.
/// Sessions without any assistant message have nothing to classify.
pub fn extract_sessions(rows: &[Row]) -> BTreeMap<String, Session> {
    let mut grouped: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in rows.iter().filter(|r| !r.0.is_empty()) {
        grouped.entry(&row.0).or_default().push(row);
    }
    grouped
        .into_iter()
        .filter_map(|(sid, msgs)| {
            let first = msgs.iter().position(|m| m.1 == "assistant")?;
            let answer = msgs[first];
            Some((
                sid.to_string(),
                Session {
                    answer_platform_id: answer.3.clone(),
                    answer_ts: answer.4,
                    subsequent: msgs[first + 1..]
                        .iter()
                        .filter(|m| m.1 == "user")
                        .map(|m| m.2.clone())
                        .collect(),
                },
            ))
        })
        .collect()
}

/// turn_id -> (provider, model, workload) when exactly one completed inference row exists.
fn attributable(turn_ids: &HashSet<String>) -> rusqlite::Result<HashMap<String, (String, String, String)>> {
    if turn_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let db = ledger::connect()?;
    let marks = vec!["?"; turn_ids.len()].join(",");
    let args: Vec<SqlValue> = turn_ids.iter().cloned().map(SqlValue::Text).collect();
    let rows = ledger::query_dicts(
        &db,
        &format!(
            "SELECT turn_id, provider, model, workload FROM events \
             WHERE kind='inference' AND status='complete' AND turn_id IN ({})",
            marks
        ),
        &args,
    )?;
    let mut by_turn: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    for r in &rows {
        let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        by_turn.entry(s("turn_id")).or_default().push((s("provider"), s("model"), s("workload")));
    }
    Ok(by_turn
        .into_iter()
        .filter(|(_, v)| v.len() == 1)
        .map(|(k, mut v)| (k, v.remove(0)))
        .collect())
}

fn run_import(db_path: &str, table: &str, apply: bool, since: Option<f64>) -> rusqlite::Result<Value> {
    let resume_from = match since {
        Some(s) => s,
        None if apply => store::get_high_water_mark(&store::connect()?)?,
        None => 0.0,
    };
    let sessions = extract_sessions(&read_message_rows(db_path, table, resume_from)?);
    let candidates: Vec<(&String, &Session)> =
        sessions.iter().filter(|(_, s)| s.answer_platform_id.is_some()).collect();
    let turn_ids: HashSet<String> =
        candidates.iter().filter_map(|(_, s)| s.answer_platform_id.clone()).collect();
    let routes = attributable(&turn_ids)?;
    let is_attributed =
        |s: &Session| s.answer_platform_id.as_ref().is_some_and(|t| routes.contains_key(t));
    let attributed = sessions.values().filter(|s| is_attributed(s)).count();
    let found = sessions.len();
    let mut imported = 0;
    if apply {
        let mut db = store::connect()?;
        let tx = db.transaction()?;
        let mut max_ts = resume_from;
        for (sid, s) in &sessions {
            let row = match s.answer_platform_id.as_ref().and_then(|t| routes.get(t).map(|r| (t, r))) {
                Some((turn_id, (provider, model, workload))) => {
                    let texts: Vec<&str> = s.subsequent.iter().map(String::as_str).collect();
                    let c = classifier::classify_first_answer(&texts);
                    store::Outcome {
                        turn_id: turn_id.clone(), provider, model, workload, label: c.label,
                        positive_reasoning: c.positive_reasoning, reason_code: c.reason_code,
                    }
                }
                // Delivered but not joinable to exactly one ledger row: never guessed.
                None => store::Outcome {
                    turn_id: format!("unattributed:{}", sid),
                    provider: store::UNATTRIBUTED_BUCKET, model: store::UNATTRIBUTED_BUCKET,
                    workload: store::UNATTRIBUTED_BUCKET, label: store::UNATTRIBUTED_LABEL,
                    positive_reasoning: false, reason_code: "no_attributable_ledger_row",
                },
            };
            store::upsert_outcome(&tx, &row, classifier::RUBRIC_VERSION, s.answer_ts)?;
            imported += 1;
            max_ts = max_ts.max(s.answer_ts);
        }
        store::set_high_water_mark(&tx, max_ts)?;
        tx.commit()?;
    }
    Ok(report(
        if apply { "apply" } else { "dry_run" },
        found,
        candidates.len(),
        attributed,
        imported,
        0,
        (found > 0).then(|| attributed as f64 / found as f64),
    ))
}

fn report(mode: &str, found: usize, with_answer: usize, attributed: usize, imported: usize,
          deleted: usize, coverage: Option<f64>) -> Value {
    json!({"mode": mode, "sessions_found": found, "sessions_with_answer": with_answer,
           "attributed": attributed, "unattributed": found - attributed, "imported": imported,
           "deleted": deleted, "coverage": coverage})
}

const USAGE: &str = "usage: routewise import-outcomes [--sessions-db PATH] [--table NAME] [--dry-run|--apply|--reset] [--since TS]\n\n\
Offline, opt-in importer: Hermes sessions -> outcomes (never auto-run).\n\
  --sessions-db PATH  Hermes session sqlite database (required unless --reset)\n\
  --table NAME        message table in that database (default: messages)\n\
  --dry-run           report join coverage only; write nothing (default)\n\
  --apply             import and upsert outcomes, advance the resume point\n\
  --reset             delete previously imported outcomes and exit\n\
  --since TS          resume point override (unix ts)";

pub fn cli(argv: &[String]) -> i32 {
    let (mut db, mut table, mut since) = (None, "messages".to_string(), None);
    let mut modes = Vec::new();
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", USAGE);
                return 0;
            }
            "--sessions-db" => db = it.next().cloned(),
            "--table" => table = it.next().cloned().unwrap_or_default(),
            "--since" => match it.next().and_then(|v| v.parse::<f64>().ok()) {
                Some(v) => since = Some(v),
                None => return usage_error("--since needs a number"),
            },
            "--dry-run" | "--apply" | "--reset" => modes.push(a.as_str()),
            other => return usage_error(&format!("unrecognized argument: {}", other)),
        }
    }
    if modes.len() > 1 {
        return usage_error("--dry-run, --apply and --reset are mutually exclusive");
    }
    let result = if modes.first() == Some(&"--reset") {
        store::connect()
            .and_then(|mut c| {
                let tx = c.transaction()?;
                let n = store::reset_outcomes(&tx)?;
                tx.commit()?;
                Ok(n)
            })
            .map(|n| report("reset", 0, 0, 0, 0, n, None))
    } else {
        let Some(db) = db else {
            return usage_error("--sessions-db is required unless --reset");
        };
        run_import(&db, &table, modes.first() == Some(&"--apply"), since)
    };
    match result {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("routewise import-outcomes: {}", e);
            1
        }
    }
}

fn usage_error(msg: &str) -> i32 {
    eprintln!("{}\nroutewise import-outcomes: error: {}", USAGE.lines().next().unwrap_or(""), msg);
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(sid: &str, role: &str, text: &str, id: Option<&str>, ts: f64) -> Row {
        (sid.into(), role.into(), text.into(), id.map(str::to_string), ts)
    }

    #[test]
    fn first_answer_and_following_user_messages_only() {
        let rows = vec![
            row("s1", "user", "do it", None, 1.0),
            row("s1", "assistant", "done", Some("m1"), 2.0),
            row("s1", "tool", "ignored", None, 3.0),
            row("s1", "user", "thanks, works", None, 4.0),
            row("s2", "user", "abandoned", None, 5.0),
        ];
        let out = extract_sessions(&rows);
        assert_eq!(out.len(), 1);
        let s = &out["s1"];
        assert_eq!(s.answer_platform_id.as_deref(), Some("m1"));
        assert_eq!(s.answer_ts, 2.0);
        assert_eq!(s.subsequent, vec!["thanks, works".to_string()]);
    }
}

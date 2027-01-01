//! Local-only, prompt-free usage ledger (same sqlite schema as the Python service).

use crate::{persistence::paths, {util}};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params_from_iter, Connection, OpenFlags, Row};
use serde_json::{json, Map, Value};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  session TEXT NOT NULL,
  kind TEXT NOT NULL,
  provider TEXT NOT NULL,
  model TEXT NOT NULL,
  workload TEXT NOT NULL,
  status TEXT NOT NULL,
  reason TEXT DEFAULT '',
  model_reason TEXT DEFAULT '',
  route TEXT DEFAULT '',
  input_tokens INTEGER,
  output_tokens INTEGER,
  cost_usd REAL,
  cost_basis TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS orchestration_runs (
  event_id INTEGER PRIMARY KEY REFERENCES events(id), parent_event_id INTEGER REFERENCES events(id),
  owner TEXT NOT NULL, client_id TEXT NOT NULL, orchestration_id TEXT NOT NULL, agent_id TEXT NOT NULL,
  role TEXT NOT NULL, depth INTEGER NOT NULL, rule_version INTEGER NOT NULL, UNIQUE(orchestration_id,agent_id)
);
CREATE INDEX IF NOT EXISTS orchestration_owner ON orchestration_runs(owner,event_id);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts DESC);
";

pub const CLIENT_COLUMNS: [&str; 5] = [
    "client_machine",
    "client_os",
    "client_harness",
    "client_version",
    "client_address",
];

pub type DbResult<T> = Result<T, rusqlite::Error>;

fn columns(db: &Connection) -> DbResult<Vec<String>> {
    let mut stmt = db.prepare("PRAGMA table_info(events)")?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(names)
}

fn add_column(db: &Connection, name: &str, decl: &str) -> DbResult<()> {
    if let Err(e) = db.execute_batch(&format!("ALTER TABLE events ADD COLUMN {} {}", name, decl)) {
        // Another request may have completed this additive migration.
        if !columns(db)?.iter().any(|c| c == name) {
            return Err(e);
        }
    }
    Ok(())
}

#[test]
fn orchestration_migration_keeps_ids_and_parent_links() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE swarm_runs(event_id INTEGER PRIMARY KEY, parent_event_id INTEGER,
        owner TEXT, swarm_id TEXT, agent_id TEXT, UNIQUE(swarm_id,agent_id));
        CREATE INDEX swarm_owner ON swarm_runs(owner,event_id);
        INSERT INTO swarm_runs VALUES (17,NULL,'owner','scope','lead'),(18,17,'owner','scope','child');").unwrap();
    migrate_orchestration(&db).unwrap();
    migrate_orchestration(&db).unwrap();
    assert_eq!(db.query_row("SELECT parent_event_id FROM orchestration_runs WHERE event_id=18 AND orchestration_id='scope'",
        [], |row| row.get::<_, i64>(0)).unwrap(), 17);
    assert!(db.execute("INSERT INTO orchestration_runs VALUES (19,17,'owner','scope','child')", []).is_err());
    db.execute_batch("CREATE TABLE swarm_runs(swarm_id TEXT); INSERT INTO swarm_runs VALUES ('other');").unwrap();
    assert!(migrate_orchestration(&db).is_err());
    assert_eq!(db.query_row("SELECT swarm_id FROM swarm_runs", [], |row| row.get::<_, String>(0)).unwrap(), "other");
    assert_eq!(db.query_row("SELECT count(*) FROM orchestration_runs", [], |row| row.get::<_, i64>(0)).unwrap(), 2);
}

fn migrate_orchestration(db: &Connection) -> DbResult<()> {
    let legacy_exists = |db: &Connection| db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='swarm_runs')",
        [], |row| row.get::<_, bool>(0),
    );
    if legacy_exists(db)? {
        let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        if legacy_exists(&tx)? {
            // ALTER fails (and rolls back) if both tables already exist. Do not merge conflicting IDs.
            tx.execute_batch("ALTER TABLE swarm_runs RENAME TO orchestration_runs;
                ALTER TABLE orchestration_runs RENAME COLUMN swarm_id TO orchestration_id;
                DROP INDEX IF EXISTS swarm_owner;
                CREATE INDEX orchestration_owner ON orchestration_runs(owner,event_id);")?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub fn connect() -> DbResult<Connection> {
    let path = paths::ledger_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let db = Connection::open(&path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    migrate_orchestration(&db)?;
    db.execute_batch(SCHEMA)?;
    let existing = columns(&db)?;
    for name in ["reason", "model_reason", "route", "turn_id", "managed_key"]
        .iter()
        .chain(CLIENT_COLUMNS.iter())
    {
        if !existing.iter().any(|c| c == name) {
            add_column(&db, name, "TEXT DEFAULT ''")?;
        }
    }
    for (name, decl) in [
        ("error_class", "TEXT DEFAULT ''"),
        ("latency_ms", "INTEGER"),
        ("prompt_tokens", "INTEGER"),
        ("cache_read_tokens", "INTEGER"),
        ("cache_write_tokens", "INTEGER"),
        ("total_tokens", "INTEGER"),
        ("usage_state", "TEXT NOT NULL DEFAULT 'unknown'"),
        ("usage_scope", "TEXT"),
        ("raw_input_tokens", "INTEGER"),
        ("raw_total_tokens", "INTEGER"),
        ("last_step_input_tokens", "INTEGER"),
        ("last_step_output_tokens", "INTEGER"),
        ("last_step_cache_read_tokens", "INTEGER"),
        ("last_step_cache_write_tokens", "INTEGER"),
        ("last_step_total_tokens", "INTEGER"),
        ("error_detail", "TEXT DEFAULT ''"),
        ("compaction_threshold", "REAL"),
        ("compaction_before_tokens", "INTEGER"),
        ("compaction_after_tokens", "INTEGER"),
        ("compaction_method", "TEXT"),
        ("compaction_summarizer", "TEXT"),
    ] {
        if !existing.iter().any(|c| c == name) {
            add_column(&db, name, decl)?;
        }
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS idx_events_managed ON events(managed_key) WHERE managed_key <> ''")?;
    Ok(db)
}

pub fn managed_key_usage() -> DbResult<std::collections::HashMap<String,(i64,Option<i64>,Option<i64>)>> {
    let db = connect()?;
    let mut stmt = db.prepare("SELECT managed_key, count(*), CASE WHEN count(total_tokens)=count(*) THEN sum(total_tokens) END, max(ts)
        FROM events WHERE managed_key <> '' AND kind='inference' GROUP BY managed_key")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?,r.get(2)?,r.get(3)?))))?;
    rows.collect()
}

/// One ledger row. `usage` is the upstream usage object (or null).
#[derive(Default, Clone)]
pub struct Event<'a> {
    pub session: &'a str,
    pub kind: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub workload: &'a str,
    pub status: &'a str,
    pub reason: &'a str,
    pub model_reason: &'a str,
    pub route: &'a str,
    pub usage: Option<&'a Value>,
    pub cost_basis: &'a str,
    pub turn_id: &'a str,
    pub client: Option<&'a Value>,
    pub error_class: &'a str,
    pub latency_ms: Option<i64>,
    pub error_detail: &'a str,
}

pub fn sql_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => util::f64v(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(_) => Value::Null,
    }
}

/// `dict(row)` for a row whose column names are given.
pub fn row_dict(row: &Row<'_>, names: &[String]) -> DbResult<Value> {
    let mut m = Map::new();
    for (i, name) in names.iter().enumerate() {
        m.insert(name.clone(), sql_to_json(row.get_ref(i)?));
    }
    Ok(Value::Object(m))
}

/// Run a query and return every row as a JSON object keyed by column name.
pub fn query_dicts(db: &Connection, sql: &str, args: &[SqlValue]) -> DbResult<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let rows = stmt
        .query_map(params_from_iter(args.iter()), |r| row_dict(r, &names))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Run a query and return every row as a positional JSON array.
pub fn query_rows(db: &Connection, sql: &str, args: &[SqlValue]) -> DbResult<Vec<Vec<Value>>> {
    let mut stmt = db.prepare(sql)?;
    let n = stmt.column_count();
    let rows = stmt
        .query_map(params_from_iter(args.iter()), |r| {
            (0..n)
                .map(|i| Ok(sql_to_json(r.get_ref(i)?)))
                .collect::<DbResult<Vec<_>>>()
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn cut(s: &str, n: usize) -> String {
    util::take_chars(s, n)
}

pub fn record(ev: &Event<'_>) -> DbResult<()> { record_linked(ev,None).map(|_|()) }

pub fn record_linked(ev: &Event<'_>,link:Option<&crate::application::orchestration_runtime::Scope>) -> DbResult<i64> {
    let empty = Value::Object(Map::new());
    let local = ev.provider == "claude-code" && ev.cost_basis == "local";
    let usage = ev.usage.filter(|u| !local && u.is_object()).unwrap_or(&empty);
    let cost = usage
        .get("cost")
        .filter(|c| !c.is_null())
        .and_then(|c| util::num(c).or_else(|| c.as_str().and_then(|s| s.parse().ok())))
        .filter(|c| *c >= 0.0);
    // An explicit null fresh count must not fall back to the inclusive prompt.
    let count = |v: &Value| v.as_i64().filter(|n| *n >= 0);
    let input = count(usage.get("input_tokens").unwrap_or(&usage["prompt_tokens"]));
    let prompt = count(usage.get("prompt_tokens").unwrap_or(&usage["input_tokens"]));
    let output = count(usage.get("completion_tokens").unwrap_or(&usage["output_tokens"]));
    let total = count(&usage["total_tokens"]).or_else(|| prompt?.checked_add(output?));
    // Only our adapters produce step metadata. Never interpret arbitrary API flags.
    let worker = matches!(ev.provider, "claude-code" | "openai-codex");
    let last = if worker { &usage["_last_step"] } else { &Value::Null };
    let raw_key = if matches!(ev.provider, "claude-code" | "anthropic-api") {
        "input_tokens"
    } else {
        "prompt_tokens"
    };
    let raw = if worker { count(&usage[raw_key]) } else { input.or(prompt) };
    let raw_total = if worker || ev.provider == "anthropic-api" {
        count(&usage["raw_total_tokens"])
    } else {
        count(&usage["total_tokens"])
    };
    let read = count(&usage["cache_read_tokens"])
        .or_else(|| count(&usage["prompt_tokens_details"]["cached_tokens"]));
    let write = count(&usage["cache_write_tokens"]);
    let state = if local {
        "local_no_inference"
    } else if raw.is_some() && output.is_some() {
        "reported"
    } else if [raw, output, read, write, raw_total].iter().any(Option::is_some) {
        "partial"
    } else {
        "missing"
    };
    let scope = match state {
        "local_no_inference" | "missing" => None,
        _ if worker && usage["_last_only"] == true => Some("last_step"),
        _ => Some("attempt_total"),
    };
    let client = ev.client.cloned().unwrap_or(Value::Null);
    let mut values: Vec<SqlValue> = vec![
        SqlValue::Integer(util::now_i()),
        SqlValue::Text(cut(ev.session, 200)),
        SqlValue::Text(ev.kind.into()),
        SqlValue::Text(ev.provider.into()),
        SqlValue::Text(ev.model.into()),
        SqlValue::Text(ev.workload.into()),
        SqlValue::Text(ev.status.into()),
        SqlValue::Text(cut(ev.reason, 200)),
        // Direct model_reason contains the complete public model ID.
        SqlValue::Text(cut(ev.model_reason, if ev.route == "direct" { 256 } else { 200 })),
        SqlValue::Text(cut(ev.route, 200)),
        input.into(),
        output.into(),
        prompt.into(),
        read.into(),
        write.into(),
        total.into(),
        SqlValue::Text(state.into()),
        scope.map(String::from).into(),
        raw.into(),
        raw_total.into(),
        count(&last[raw_key]).into(),
        count(&last["completion_tokens"]).into(),
        count(&last["cache_read_tokens"]).into(),
        count(&last["cache_write_tokens"]).into(),
        count(&last["raw_total_tokens"]).into(),
        cost.map(SqlValue::Real).unwrap_or(SqlValue::Null),
        SqlValue::Text(
            if ev.cost_basis.is_empty() {
                "unreported"
            } else {
                ev.cost_basis
            }
            .into(),
        ),
        SqlValue::Text(cut(ev.turn_id, 200)),
    ];
    for col in CLIENT_COLUMNS {
        let key = &col["client_".len()..];
        let v = match client.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) if !util::truthy(other) => String::new(),
            Some(other) => other.to_string(),
        };
        values.push(SqlValue::Text(cut(&v, 64)));
    }
    values.push(SqlValue::Text(cut(ev.error_class, 40)));
    values.push(
        ev.latency_ms
            .map(|l| SqlValue::Integer(l.max(0)))
            .unwrap_or(SqlValue::Null),
    );
    values.push(SqlValue::Text(cut(ev.error_detail, 2000)));
    values.push(SqlValue::Text(client["managed_key"].as_str().unwrap_or_default().to_owned()));
    let mut conn = connect()?;
    let db = conn.transaction()?;
    db.execute(
        "INSERT INTO events (ts, session, kind, provider, model, workload, status, reason, model_reason, route,
                             input_tokens, output_tokens, prompt_tokens, cache_read_tokens,
                             cache_write_tokens, total_tokens, usage_state, usage_scope,
                             raw_input_tokens, raw_total_tokens, last_step_input_tokens,
                             last_step_output_tokens, last_step_cache_read_tokens,
                             last_step_cache_write_tokens, last_step_total_tokens,
                             cost_usd, cost_basis, turn_id,
                             client_machine, client_os, client_harness, client_version, client_address,
                             error_class, latency_ms, error_detail, managed_key)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                 ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params_from_iter(values.iter()),
    )?;
    let id=db.last_insert_rowid();
    if let Some(r)=link {
        db.execute("INSERT INTO orchestration_runs(event_id,parent_event_id,owner,client_id,orchestration_id,agent_id,role,depth,rule_version) VALUES(?,?,?,?,?,?,?,?,?)",
          rusqlite::params![id,r.parent,r.owner,r.client,r.orchestration,r.id,r.role,r.depth,r.version])?;
    }
    db.commit()?;
    Ok(id)
}

/// Compaction estimates are not upstream usage, and carry no session or content.
pub fn record_compaction(
    provider: &str, model: &str, reason: &str, method: &str, threshold: f64,
    before: usize, after: Option<usize>, actual: Option<&str>,
) -> DbResult<()> {
    connect()?.execute(
        "INSERT INTO events(ts, session, kind, provider, model, workload, status, reason, cost_basis,
          compaction_summarizer, compaction_method, compaction_threshold, compaction_before_tokens, compaction_after_tokens)
         VALUES (?, '', 'compaction', ?, ?, '', 'complete', ?, 'none', ?, ?, ?, ?, ?)",
        rusqlite::params![util::now_i(), provider, model, reason, actual, method, threshold, before, after],
    )?;
    Ok(())
}

pub const SUBSCRIPTION_PROVIDERS: [&str; 5] = [
    "openai-codex",
    "anthropic",
    "opencode-console",
    "opencode-go",
    "claude-code",
];
const EVENT_FIELDS: &str =
    "id, ts, session, kind, provider, model, workload, status, reason, model_reason, route,
                  input_tokens, output_tokens, prompt_tokens, cache_read_tokens,
                  cache_write_tokens, total_tokens, usage_state, usage_scope,
                  raw_input_tokens, raw_total_tokens, last_step_input_tokens, last_step_output_tokens,
                  last_step_cache_read_tokens, last_step_cache_write_tokens, last_step_total_tokens,
                  cost_usd, cost_basis,
                  client_machine, client_os, client_harness, client_version, client_address,
                  error_class, latency_ms, error_detail,
                  compaction_threshold, compaction_before_tokens, compaction_after_tokens, compaction_method, compaction_summarizer";

fn event(mut row: Value) -> Value {
    let provider = util::str_or(&row, "provider", "").to_string();
    // Legacy worker rows did not record a model. Never invent a historical selection.
    if provider == "claude-code" && row["model"] == provider {
        row["model"] = json!("Unknown");
    }
    let mode = if SUBSCRIPTION_PROVIDERS.contains(&provider.as_str()) {
        "subscription"
    } else if matches!(provider.as_str(), "openrouter" | "openai-api" | "anthropic-api") {
        "api"
    } else {
        "unknown"
    };
    if let Some(m) = row.as_object_mut() {
        m.insert("access_mode".into(), json!(mode));
        for name in CLIENT_COLUMNS
            .iter()
            .chain(["error_class", "error_detail"].iter())
        {
            let v = m.get(*name).cloned().unwrap_or(Value::Null);
            if !util::truthy(&v) {
                m.insert(name.to_string(), json!(""));
            }
        }
    }
    row
}

const ACTIVITY_FILTERS: [(&str, &str); 5] = [
    ("machine", "client_machine"),
    ("harness", "client_harness"),
    ("provider", "provider"),
    ("model", "model"),
    ("kind", "kind"),
];

/// Filtered event list plus facet counts for the Activity view (metadata only).
pub fn activity_total(days: i64) -> DbResult<i64> {
    let since = util::now_i() - days.clamp(1, 365) * 86400;
    Ok(connect()?.query_row("SELECT COUNT(*) FROM events WHERE ts>=? AND kind!='compaction'", [since], |r| r.get(0))?)
}

pub fn activity(
    filters: &Map<String, Value>,
    limit: i64,
    before_id: Option<i64>,
    days: i64,
) -> DbResult<Value> {
    let limit = limit.clamp(1, 500);
    let since = util::now_i() - days.clamp(1, 365) * 86400;
    let fval = |k: &str| -> Option<String> {
        filters.get(k).map(|v| match v {
            Value::String(s) => util::take_chars(s, 200),
            other => util::take_chars(&other.to_string(), 200),
        })
    };
    let mut wh = vec!["ts>=?".to_string()];
    let mut args = vec![SqlValue::Integer(since)];
    for (key, column) in ACTIVITY_FILTERS {
        if let Some(v) = fval(key) {
            wh.push(format!("COALESCE({}, '')=?", column));
            args.push(SqlValue::Text(v));
        }
    }
    let status = filters.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "complete" {
        wh.push("status='complete'".into());
    } else if status == "error" {
        wh.push("status!='complete'".into());
    }
    let clause = wh.join(" AND ");
    let db = connect()?;
    let mut page_where = clause.clone();
    let mut page_args = args.clone();
    if let Some(b) = before_id.filter(|b| *b != 0) {
        page_where.push_str(" AND id<?");
        page_args.push(SqlValue::Integer(b));
    }
    page_args.push(SqlValue::Integer(limit + 1));
    let rows = query_dicts(
        &db,
        &format!(
            "SELECT {} FROM events WHERE {} ORDER BY id DESC LIMIT ?",
            EVENT_FIELDS, page_where
        ),
        &page_args,
    )?;
    let total: i64 = db.query_row(
        &format!("SELECT COUNT(*) FROM events WHERE {}", clause),
        params_from_iter(args.iter()),
        |r| r.get(0),
    )?;
    let mut facets = Map::new();
    for (key, column) in [
        ("machine", "client_machine"),
        ("harness", "client_harness"),
        ("provider", "provider"),
    ] {
        let mut fw = vec!["ts>=?".to_string()];
        let mut fa = vec![SqlValue::Integer(since)];
        for (other, other_col) in ACTIVITY_FILTERS {
            if other != key {
                if let Some(v) = fval(other) {
                    fw.push(format!("COALESCE({}, '')=?", other_col));
                    fa.push(SqlValue::Text(v));
                }
            }
        }
        let list = query_rows(
            &db,
            &format!(
                "SELECT COALESCE({}, ''), COUNT(*) FROM events WHERE {} GROUP BY 1 ORDER BY 2 DESC LIMIT 50",
                column,
                fw.join(" AND ")
            ),
            &fa,
        )?
        .into_iter()
        .map(|r| {
            let value = if util::truthy(&r[0]) { r[0].clone() } else { json!("") };
            json!({"value": value, "count": r[1]})
        })
        .collect::<Vec<_>>();
        facets.insert(key.into(), Value::Array(list));
    }
    let mut cw = vec!["ts>=?".to_string(), "kind='inference'".to_string()];
    let mut ca = vec![SqlValue::Integer(since)];
    for key in ["provider", "model"] {
        if let Some(v) = fval(key) {
            cw.push(format!("{}=?", key));
            ca.push(SqlValue::Text(v));
        }
    }
    if status == "complete" {
        cw.push("status='complete'".into());
    } else if status == "error" {
        cw.push("status!='complete'".into());
    }
    let clients = query_rows(
        &db,
        &format!(
            "SELECT COALESCE(client_machine,''), COALESCE(client_os,''), COALESCE(client_harness,''),
                    MAX(COALESCE(client_version,'')), provider, model,
                    COUNT(*), SUM(status='complete'),
                    CASE WHEN COUNT(total_tokens)=COUNT(*) AND COUNT(CASE WHEN usage_scope='attempt_total' THEN 1 END)=COUNT(*)
                         THEN SUM(total_tokens) END,
                    COALESCE(SUM(cost_usd),0), MAX(ts)
             FROM events WHERE {} GROUP BY 1, 3, 5, 6 ORDER BY 7 DESC LIMIT 200",
            cw.join(" AND ")
        ),
        &ca,
    )?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<Value> = rows.into_iter().take(limit as usize).collect();
    let next = if more {
        rows.last().map(|r| r["id"].clone())
    } else {
        None
    };
    Ok(json!({
        "days": days,
        "total": total,
        "events": rows.into_iter().map(event).collect::<Vec<_>>(),
        "next_before_id": next,
        "facets": facets,
        "clients": clients.into_iter().map(|c| json!({
            "machine": c[0], "os": c[1], "harness": c[2], "version": c[3], "provider": c[4], "model": c[5],
            "calls": c[6], "ok": if c[7].is_null() { json!(0) } else { c[7].clone() }, "tokens": c[8],
            "cost_usd": util::f64v(util::round_to(util::num(&c[9]).unwrap_or(0.0), 6)), "last_ts": c[10],
        })).collect::<Vec<_>>(),
    }))
}

/// Weight only measured, complete attempts; legacy input semantics are ambiguous.
pub fn usage_rows(since_ts: f64) -> DbResult<Vec<(f64, String, String, f64, f64)>> {
    let db = connect()?;
    let mut stmt = db.prepare(
        "SELECT ts, provider, model, prompt_tokens, output_tokens FROM events
         WHERE kind='inference' AND status='complete' AND ts>=?
           AND usage_scope='attempt_total' AND usage_state='reported'
           AND prompt_tokens IS NOT NULL AND output_tokens IS NOT NULL",
    )?;
    let rows = stmt
        .query_map([since_ts as i64], |r| {
            Ok((
                r.get::<_, Option<f64>>(0)?.unwrap_or(0.0),
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// SQLite SUM skips NULLs, which would silently label a partial sum as complete.
// Only interpolate fixed schema names; status commands can read pre-migration ledgers.
fn token_sums(columns: &[String]) -> String {
    let complete = if columns.iter().any(|c| c == "usage_scope") {
        " AND COUNT(CASE WHEN kind='inference' AND usage_scope='attempt_total' THEN 1 END)=COUNT(CASE WHEN kind='inference' THEN 1 END)"
    } else { "" };
    ["input_tokens", "output_tokens", "prompt_tokens", "cache_read_tokens", "cache_write_tokens", "total_tokens"]
        .iter()
        .map(|&name| {
            if columns.iter().any(|c| c == name) {
                format!("CASE WHEN COUNT(CASE WHEN kind='inference' THEN {name} END)=COUNT(CASE WHEN kind='inference' THEN 1 END){complete} THEN SUM(CASE WHEN kind='inference' THEN {name} END) END AS {name}")
            } else {
                format!("NULL AS {name}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[test]
fn decision_does_not_mask_measured_inference() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE events(kind TEXT, usage_scope TEXT, input_tokens INTEGER); INSERT INTO events VALUES ('decision',NULL,NULL),('inference','attempt_total',7)").unwrap();
    let sql = format!("SELECT {} FROM events", token_sums(&columns(&db).unwrap()));
    assert_eq!(db.query_row(&sql, [], |r| r.get::<_, Option<i64>>(0)).unwrap(), Some(7));
    db.execute_batch("INSERT INTO events VALUES ('inference',NULL,NULL)").unwrap();
    assert_eq!(db.query_row(&sql, [], |r| r.get::<_, Option<i64>>(0)).unwrap(), None);
}

pub fn snapshot() -> DbResult<Value> {
    let db = connect()?;
    let totals = query_dicts(
        &db,
        &format!("SELECT COUNT(*) AS events,
                SUM(CASE WHEN kind='inference' THEN 1 ELSE 0 END) AS calls,
                SUM(CASE WHEN kind='decision' THEN 1 ELSE 0 END) AS decisions,
                COALESCE(SUM(cost_usd),0) AS known_cost,
                SUM(CASE WHEN cost_usd IS NULL THEN 1 ELSE 0 END) AS unknown_cost,
                {} FROM events WHERE kind!='compaction'", token_sums(&columns(&db)?)),
        &[],
    )?
    .into_iter()
    .next()
    .unwrap_or(Value::Null);
    let models = query_dicts(
        &db,
        "SELECT provider, model, kind, COUNT(*) AS calls,
                COALESCE(SUM(cost_usd),0) AS known_cost,
                SUM(CASE WHEN cost_usd IS NULL THEN 1 ELSE 0 END) AS unknown_cost
         FROM events WHERE kind!='compaction' GROUP BY provider, model, kind ORDER BY known_cost DESC, calls DESC",
        &[],
    )?;
    let daily = query_dicts(
        &db,
        "SELECT date(ts,'unixepoch','localtime') AS day,
                COUNT(*) AS events, COALESCE(SUM(cost_usd),0) AS known_cost
         FROM events WHERE ts>=? AND kind!='compaction' GROUP BY day ORDER BY day",
        &[SqlValue::Integer(util::now_i() - 30 * 86400)],
    )?;
    let success = query_dicts(
        &db,
        "SELECT ts,provider,model FROM events WHERE kind='inference' AND status='complete' ORDER BY id DESC LIMIT 1",
        &[],
    )?
    .into_iter()
    .next();
    let recent = query_dicts(
        &db,
        &format!(
            "SELECT {} FROM events WHERE kind!='compaction' ORDER BY id DESC LIMIT 100",
            EVENT_FIELDS
        ),
        &[],
    )?;
    Ok(json!({
        "latest_success": success,
        "totals": totals,
        "models": models,
        "daily": daily,
        "recent": recent.into_iter().map(event).collect::<Vec<_>>(),
    }))
}

/// Windowed, read-only usage summary for status commands (no prompt data).
pub fn usage_report(hours: i64, by: &str, limit: i64) -> DbResult<Value> {
    let hours = hours.clamp(1, 24 * 90);
    let by_model = by == "model";
    let by_name = if by_model { "model" } else { "provider" };
    let path = paths::ledger_file();
    if !path.exists() {
        return Ok(json!({"available": false, "hours": hours, "by": by_name}));
    }
    let since = util::now_i() - hours * 3600;
    let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(3))?;
    let last = query_rows(
        &db,
        "SELECT ts, provider, model FROM events WHERE kind='inference' AND status='complete' ORDER BY id DESC LIMIT 1",
        &[],
    )?
    .into_iter()
    .next();
    let decisions: i64 = db.query_row(
        "SELECT COUNT(*) FROM events WHERE kind='decision' AND ts>=?",
        [since],
        |r| r.get(0),
    )?;
    let group = if by_model {
        "provider, model"
    } else {
        "provider, ''"
    };
    let rows = query_rows(
        &db,
        &format!(
            "SELECT {}, COUNT(*), SUM(status='complete'), SUM(status!='complete'),
                    COALESCE(SUM(cost_usd),0), {}
             FROM events WHERE kind='inference' AND ts>=?
             GROUP BY 1, 2 ORDER BY 3 DESC LIMIT ?",
            group, token_sums(&columns(&db)?)
        ),
        &[
            SqlValue::Integer(since),
            SqlValue::Integer(if by_model { limit } else { 100 }),
        ],
    )?;
    let or0 = |v: &Value| if v.is_null() { json!(0) } else { v.clone() };
    Ok(json!({
        "available": true, "hours": hours, "by": by_name, "decisions": decisions,
        "last_success": last.map(|l| json!({"ts": l[0], "provider": l[1], "model": l[2]})),
        "rows": rows.into_iter().map(|r| json!({
            "provider": r[0], "model": if util::truthy(&r[1]) { r[1].clone() } else { Value::Null },
            "calls": r[2], "ok": or0(&r[3]), "errors": or0(&r[4]),
            "input_tokens": r[6], "output_tokens": r[7], "prompt_tokens": r[8],
            "cache_read_tokens": r[9], "cache_write_tokens": r[10], "total_tokens": r[11],
            "cost_usd": util::f64v(util::round_to(util::num(&r[5]).unwrap_or(0.0), 6)),
        })).collect::<Vec<_>>(),
    }))
}

#[test]
fn activity_does_not_repeat_worker_as_model() {
    let row = event(json!({"provider":"claude-code","model":"claude-code"}));
    assert_eq!(row["model"], "Unknown");
}

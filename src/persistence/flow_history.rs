use rusqlite::{Connection, Result};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
fn open(p: &Path) -> Result<Connection> {
    let db = Connection::open(p)?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
        .map_err(|_| rusqlite::Error::InvalidPath(p.into()))?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS traces(id TEXT PRIMARY KEY, session TEXT, started REAL NOT NULL, finished REAL NOT NULL, body TEXT NOT NULL);
 CREATE INDEX IF NOT EXISTS by_session ON traces(session,started DESC,id DESC);
 CREATE INDEX IF NOT EXISTS by_time ON traces(started DESC,id DESC);
 CREATE INDEX IF NOT EXISTS expiry ON traces(finished);")?;
    Ok(db)
}
fn database() -> Result<Connection> {
    open(&crate::persistence::paths::ledger_file().with_file_name("routing-history.sqlite3"))
}
fn cutoff() -> f64 {
    crate::util::now() - 30. * 86400.
}
// Enforce the archive schema separately from the transient dashboard schema.
fn archive(row: &Value) -> Value {
    fn project(v: &Value, fields: &str) -> Value {
        let mut out = serde_json::Map::new();
        for key in fields.split_ascii_whitespace() {
            if let Some(value) = v.get(key) {
                if !value.is_array() && !value.is_object() {
                    out.insert(key.into(), value.clone());
                }
            }
        }
        Value::Object(out)
    }
    let mut out=project(row,"id session_ref turn_ref previous_request parent_request cycle_kind phase status started finished requested machine harness agent source role event_evictions input_tokens output_tokens threshold provider selected route actual");
    for (key, fields) in [
        ("input", "messages tools stream"),
        ("economy", "id floor count quality quota"),
    ] {
        if row[key].is_object() {
            out[key] = project(&row[key], fields);
        }
    }
    for key in [
        "route",
        "workload",
        "execution",
        "task_relation",
        "difficulty",
        "task_kind",
    ] {
        if row["classification"][key].is_object() {
            out["classification"][key] = project(&row["classification"][key], "choice confidence");
        }
    }
    for (key, fields) in [
        ("attempts", "provider status selected model"),
        ("ranking", "id score quality quota"),
        ("events", "kind at status provider model route reason"),
    ] {
        if let Some(rows) = row[key].as_array() {
            out[key] = Value::Array(
                rows.iter()
                    .map(|v| {
                        let mut item = project(v, fields);
                        if key == "events" && v["pick"].is_object() {
                            let pick = &v["pick"];
                            item["pick"] = project(pick, "choice confidence threshold total");
                            if let Some(options) = pick["options"].as_array() {
                                item["pick"]["options"] = Value::Array(
                                    options.iter().filter(|x| x.is_string()).cloned().collect(),
                                );
                            }
                        }
                        item
                    })
                    .collect(),
            );
        }
    }
    if let Some(list) = row["decisions"].as_array() {
        out["decisions"] = Value::Array(list.iter().filter(|x| x.is_string()).cloned().collect());
    }
    out
}
fn expire(db: &Connection) -> Result<usize> {
    db.execute("DELETE FROM traces WHERE finished < ?", [cutoff()])
}
pub fn start_cleanup() {
    if std::thread::Builder::new()
        .name("trace-expiry".into())
        .spawn(|| loop {
            if database().and_then(|db| expire(&db)).is_err() {
                eprintln!("Live Routing: history cleanup failed");
            }
            std::thread::sleep(std::time::Duration::from_secs(3600));
        })
        .is_err()
    {
        eprintln!("Live Routing: history cleanup unavailable");
    }
}
// Only called on the sanitized, finished Flow snapshot, never on request bodies.
fn store(db: &Connection, row: &Value) -> Result<()> {
    let (Some(id), Some(start), Some(end)) = (
        row["id"].as_str(),
        row["started"].as_f64(),
        row["finished"].as_f64(),
    ) else {
        return Ok(());
    };
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "INSERT OR REPLACE INTO traces VALUES(?,?,?,?,?)",
        rusqlite::params![
            id,
            row["session_ref"].as_str(),
            start,
            end,
            archive(row).to_string()
        ],
    )?;
    tx.execute("DELETE FROM traces WHERE finished < ?", [cutoff()])?;
    tx.commit()
}
fn page(db: &Connection, session: Option<&str>, offset: u32) -> Result<Value> {
    let sql = if session.is_some() {
        "SELECT body FROM traces WHERE finished>=?1 AND session=?2 ORDER BY started DESC,id DESC LIMIT 100 OFFSET ?3"
    } else {
        "SELECT body FROM traces WHERE finished>=?1 ORDER BY started DESC,id DESC LIMIT 100 OFFSET ?3"
    };
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(rusqlite::params![cutoff(), session, offset], |r| {
        r.get::<_, String>(0)
    })?;
    let mut out = Vec::new();
    for body in rows {
        out.push(serde_json::from_str(&body?).map_err(|_| rusqlite::Error::InvalidQuery)?);
    }
    Ok(Value::Array(out))
}
pub fn history(session: Option<&str>, offset: u32) -> Result<Value> {
    page(&database()?, session, offset)
}
#[cfg(not(test))]
pub fn record(row: &Value) {
    if database().and_then(|db| store(&db, row)).is_err() {
        eprintln!("Live Routing: history write failed");
    }
}
#[cfg(test)]
pub fn record(_: &Value) {}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_drops_unapproved_fields() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let db = open(&tmp.path().join("archive.db"))?;
        store(
            &db,
            &json!({"id":"a","started":1,"finished":crate::util::now(),"prompt":"PRIVATE","events":[{"kind":"attempt","payload":"PRIVATE"}]}),
        )?;
        let archived = page(&db, None, 0)?;
        assert_eq!(archived[0]["events"][0]["kind"], "attempt");
        assert!(!archived.to_string().contains("PRIVATE"));
        Ok(())
    }
    #[test]
    fn restart_sorted_isolated_and_paged() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("history.db");
        let db = open(&p)?;
        for i in 0..102 {
            store(
                &db,
                &json!({"id":i.to_string(),"started":i,"finished":crate::util::now(),"session_ref":"a","events":[]}),
            )?;
        }
        store(
            &db,
            &json!({"id":"other","started":103,"finished":crate::util::now(),"session_ref":"b"}),
        )?;
        store(&db, &json!({"id":"active","started":104,"session_ref":"a"}))?;
        drop(db);
        let db = open(&p)?;
        assert_eq!(page(&db, None, 0)?[0]["id"], "other");
        let first = page(&db, Some("a"), 0)?;
        assert_eq!(first.as_array().unwrap().len(), 100);
        assert_eq!(first[0]["id"], "101");
        assert_eq!(page(&db, Some("a"), 100)?.as_array().unwrap().len(), 2);
        assert_eq!(page(&db, Some("c"), 0)?, json!([]));
        Ok(())
    }
}

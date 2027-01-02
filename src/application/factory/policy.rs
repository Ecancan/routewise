use super::{roles, Engine, Fault, Response, ResultOf, DOWN, MISSING};
use crate::util;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(super) fn schema(db: &Connection) -> ResultOf<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS factory_policy (
        project TEXT PRIMARY KEY, entry TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS factory_policy_audit (
        project TEXT NOT NULL, revision INTEGER NOT NULL, actor TEXT NOT NULL,
        changed_at INTEGER NOT NULL, previous TEXT NOT NULL, entry TEXT NOT NULL,
        PRIMARY KEY(project,revision));",
    )?;
    Ok(())
}

pub(super) fn get(db: &Connection, project: &str) -> ResultOf<Value> {
    let stored: Option<String> = db
        .query_row(
            "SELECT entry FROM factory_policy WHERE project=?1",
            [project],
            |r| r.get(0),
        )
        .optional()?;
    match stored {
        Some(entry) => serde_json::from_str(&entry).map_err(|_| DOWN),
        None => {
            Ok(json!({"project":project,"merge_mode":"manual","required_checks":[],"revision":0}))
        }
    }
}

impl Engine {
    pub(crate) fn policies(&self) -> Response {
        let mut projects: Vec<_> = self.projects.keys().collect();
        projects.sort_unstable();
        let db = self.db()?;
        let policies = projects
            .into_iter()
            .map(|project| {
                let mut entry = get(&db, project)?;
                roles::present(&mut entry, self.projects[project].role_targets.as_ref());
                Ok(entry)
            })
            .collect::<ResultOf<Vec<_>>>()?;
        Ok((200, json!({"policies":policies})))
    }

    pub(crate) fn update_policy(&self, actor: &str, project: &str, body: &[u8]) -> Response {
        let catalog = self
            .projects
            .get(project)
            .ok_or(MISSING)?
            .role_targets
            .as_ref();
        let invalid = Fault(400, "Expected merge_mode, required_checks and revision");
        let input: Value = serde_json::from_slice(body).map_err(|_| invalid)?;
        let has_roles = input.get("roles").is_some() || input.get("max_target_attempts").is_some();
        if input
            .as_object()
            .map_or(true, |v| v.len() != if has_roles { 5 } else { 3 })
        {
            return Err(invalid);
        }
        if has_roles {
            roles::validate(catalog.ok_or(invalid)?, &input)?;
        }
        let mode = input["merge_mode"]
            .as_str()
            .filter(|s| matches!(*s, "manual" | "after_tests"))
            .ok_or(invalid)?;
        let checks = input["required_checks"].as_array().ok_or(invalid)?;
        let mut seen = HashSet::new();
        if checks.len() > 32
            || mode == "after_tests" && checks.is_empty()
            || !checks.iter().all(|v| {
                v.as_str().is_some_and(|s| {
                    !s.is_empty()
                        && s.len() <= 200
                        && s.trim() == s
                        && !s.chars().any(char::is_control)
                        && seen.insert(s)
                })
            })
        {
            return Err(Fault(400, "Invalid required checks"));
        }
        let rev = input["revision"]
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or(invalid)?;
        // A merge write and a successful disable acknowledgement are ordered by
        // this lock. Network observations and reconciliation do not hold it.
        let _writes = self.merge_writes.lock().map_err(|_| DOWN)?;
        let _lease = self.write_lease()?;
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let previous = get(&tx, project)?;
        if previous["revision"].as_i64() != Some(rev) {
            return Err(Fault(409, "Factory policy revision is stale"));
        }
        let next = rev.checked_add(1).ok_or(DOWN)?;
        let mut entry =
            json!({"project":project,"merge_mode":mode,"required_checks":checks,"revision":next});
        for field in ["roles", "max_target_attempts"] {
            if let Some(value) = (if has_roles { &input } else { &previous }).get(field) {
                entry[field] = value.clone();
            }
        }
        let encoded = entry.to_string();
        tx.execute(
            "INSERT INTO factory_policy(project,entry) VALUES(?1,?2)
            ON CONFLICT(project) DO UPDATE SET entry=excluded.entry",
            params![project, encoded],
        )?;
        tx.execute(
            "INSERT INTO factory_policy_audit(project,revision,actor,changed_at,previous,entry)
            VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                project,
                next,
                actor,
                util::now_i(),
                previous.to_string(),
                encoded
            ],
        )?;
        tx.commit()?;
        roles::present(&mut entry, catalog);
        Ok((200, entry))
    }
}

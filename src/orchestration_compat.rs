//! Translate schema keys at the legacy boundaries only. Never translate IDs or values.
use serde_json::Value;

pub(crate) fn rename(value: &mut Value, old: &str, new: &str) -> Result<(), &'static str> {
    if let Some(object) = value.as_object_mut() {
        if let Some(previous) = object.get(old) {
            if let Some(current) = object.get(new) {
                if previous != current {
                    return Err("Conflicting Orchestration aliases");
                }
                object.remove(old);
            } else if let Some(previous) = object.remove(old) {
                object.insert(new.into(), previous);
            }
        }
    }
    Ok(())
}

fn each_record(value: &mut Value, f: impl Fn(&mut Value)) {
    if let Some(records) = value.as_object_mut() {
        records.values_mut().for_each(f);
    }
}

pub(crate) fn config(cfg: &mut Value) -> Result<(), &'static str> {
    // Normalize each spelling before comparing mixed files. Never pick one side
    // of a conflict or overwrite a record with the same ID.
    for key in ["swarm", "orchestration"] {
        if let Some(panel) = cfg.get_mut(key) {
            rename(panel, "orchestrations", "workflows")?;
            if let Some(scheduler) = panel.get_mut("scheduler") {
                rename(scheduler, "swarm", "orchestration")?;
            }
            if let Some(clients) = panel.get_mut("clients").and_then(Value::as_object_mut) {
                for client in clients.values_mut() {
                    rename(client, "orchestrations", "workflows")?;
                }
            }
        }
    }
    rename(cfg, "swarm", "orchestration")
}

pub(crate) fn request(section: Option<&str>, body: &mut Value) -> Result<(), &'static str> {
    match section {
        Some("clients") => rename(body, "orchestrations", "workflows"),
        Some("scheduler") => rename(body, "swarm", "orchestration"),
        Some("runs") => rename(body, "orchestration", "workflow"),
        _ => Ok(()),
    }
}

pub(crate) fn response(section: Option<&str>, detail: bool, data: &mut Value) {
    fn key(v: &mut Value, new: &str, old: &str) { let _ = rename(v, new, old); }
    let client = |v: &mut Value| key(v, "workflows", "orchestrations");
    let scheduler = |v: &mut Value| key(v, "orchestration", "swarm");
    match section {
        None => {
            key(data, "workflows", "orchestrations");
            if let Some(v) = data.get_mut("clients") { each_record(v, client); }
            if let Some(v) = data.get_mut("scheduler") { scheduler(v); }
        }
        Some("clients") if detail => client(data),
        Some("clients") => each_record(data, client),
        Some("scheduler") => scheduler(data),
        Some("runs") if detail => {
            key(data, "orchestration_id", "swarm_id");
            if let Some(request) = data.get_mut("request") { key(request, "workflow", "orchestration"); }
        }
        Some("monitor") => {
            if let Some(rows) = data.get_mut("runs").and_then(Value::as_array_mut) {
                rows.iter_mut().for_each(|v| key(v, "orchestration_id", "swarm_id"));
            }
        }
        _ => {}
    }
}

pub(crate) fn stored_run(run: &mut Value) -> Result<(), &'static str> {
    rename(run, "swarm_id", "orchestration_id")?;
    if let Some(request) = run.get_mut("request") { self::request(Some("runs"), request)?; }
    Ok(())
}

pub(crate) fn metadata(body: &mut Value, meta: &mut Value) -> Result<(), &'static str> {
    rename(body, "swarm_id", "orchestration_id")?;
    rename(meta, "swarm_id", "orchestration_id")
}

pub(crate) fn bindings() -> Result<String, &'static str> {
    fn read(name: &str) -> Result<Option<String>, &'static str> {
        match std::env::var(name) {
            Ok(v) => Ok(Some(v)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("Invalid Orchestration bindings"),
        }
    }
    let canonical = read("ROUTEWISE_ORCHESTRATION_BINDINGS")?;
    let legacy = read("ROUTEWISE_SWARM_BINDINGS")?;
    if let (Some(a), Some(b)) = (&canonical, &legacy) {
        if a != b {
            let parsed = serde_json::from_str::<Value>(a).ok();
            if parsed.is_none() || parsed != serde_json::from_str::<Value>(b).ok() {
                return Err("Conflicting Orchestration binding variables");
            }
        }
    }
    Ok(canonical.or(legacy).unwrap_or_else(|| "{}".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_preserves_ids_and_rejects_conflicting_aliases() {
        let mut old = json!({"swarm":{"orchestrations":{"swarm":{"nodes":{"orchestrations":"swarm"}}},"clients":{"swarm":{"orchestrations":["swarm"]}},"scheduler":{"swarm":{"max_depth":3}}}});
        config(&mut old).unwrap();
        assert_eq!(old, json!({"orchestration":{"workflows":{"swarm":{"nodes":{"orchestrations":"swarm"}}},"clients":{"swarm":{"workflows":["swarm"]}},"scheduler":{"orchestration":{"max_depth":3}}}}));
        let mut conflict = json!({"swarm":{"agents":{"same":{"model":"a"}}},"orchestration":{"agents":{"same":{"model":"b"}}}});
        assert!(config(&mut conflict).is_err());
        assert_eq!(conflict["swarm"]["agents"]["same"]["model"], "a");
        assert_eq!(conflict["orchestration"]["agents"]["same"]["model"], "b");
    }
}

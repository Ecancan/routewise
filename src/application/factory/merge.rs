//! Durable post-publication gate. Every mutation is claimed before spawning;
//! a process restart or missing reply can only trigger readback, never replay.
use super::{identifier, lower_hex, policy, worker, Engine, Fault, Job, ResultOf, DOWN};
use crate::util;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub(super) struct Config {
    adapter: PathBuf,
    binding: Value,
    wait: i64,
}

impl Config {
    pub(super) fn parse(v: &Value, prefix: &str) -> Option<Self> {
        if v.as_object()?.len() != 5 || !prefix.starts_with("https://github.com/") {
            return None;
        }
        let base = v["base"].as_str()?;
        if !identifier(base) || !base.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return None;
        }
        let credential_file = Path::new(v["credential_file"].as_str()?);
        let exe = Path::new(v["adapter"].as_str()?);
        if !credential_file.is_absolute() || !exe.is_absolute() {
            return None;
        }
        let adapter = exe.canonicalize().ok()?;
        let meta = fs::metadata(&adapter).ok()?;
        if !meta.is_file()
            || meta.permissions().mode() & 0o111 == 0
            || meta.permissions().mode() & 0o022 != 0
        {
            return None;
        }
        let checks = v["check_apps"].as_object()?;
        if checks.is_empty()
            || checks.len() > 32
            || !checks.values().all(|id| {
                id.as_u64()
                    .is_some_and(|n| n > 0 && n <= 9_007_199_254_740_991)
            })
        {
            return None;
        }
        let wait = v["wait_seconds"]
            .as_i64()
            .filter(|n| (2..=1800).contains(n))?;
        let binding = json!({"adapter":adapter,"base":base,"credential_file":credential_file,"check_apps":checks,"wait_seconds":wait});
        Some(Self {
            adapter,
            binding,
            wait,
        })
    }
}

pub(super) fn schema(db: &Connection) -> ResultOf<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS factory_merge (
        job_id TEXT PRIMARY KEY, admitted_revision INTEGER, binding TEXT,
        deadline INTEGER NOT NULL DEFAULT 0, phase TEXT NOT NULL DEFAULT 'idle',
        ready_attempted INTEGER NOT NULL DEFAULT 0,
        status TEXT, reason TEXT, merge_sha TEXT, ack_sha TEXT);",
    )?;
    Ok(())
}

pub(super) fn admit(db: &Connection, job: &Job) -> ResultOf<()> {
    let p = policy::get(db, &job.project)?;
    let rev = (p["merge_mode"] == "after_tests")
        .then(|| p["revision"].as_i64())
        .flatten();
    let binding = job.pin.merge.as_ref().map(|m| m.binding.to_string());
    db.execute(
        "INSERT INTO factory_merge(job_id,admitted_revision,binding) VALUES(?1,?2,?3)",
        params![job.id, rev, binding],
    )?;
    Ok(())
}

struct Gate {
    project: String,
    revision: String,
    url: String,
    head: String,
    admitted: i64,
    binding: String,
    deadline: i64,
}

fn invoke(conf: &Config, input: &Value, end: Instant, stage: &str, lease: Option<&File>) -> Value {
    let mut input = input.clone();
    input["stage"] = json!(stage);
    match worker::invoke(
        &conf.adapter,
        &input,
        end.min(Instant::now() + Duration::from_secs(20)),
        lease.map(AsFd::as_fd),
        || Ok(false),
        |out| {
            let value = serde_json::from_slice::<Value>(out).ok()?;
            value["outcome"].as_str()?;
            Some(worker::ResultCode::Reply(value.to_string()))
        },
    ) {
        worker::ResultCode::Reply(v) => serde_json::from_str(&v).unwrap_or(Value::Null),
        worker::ResultCode::BeforeStart(_) => {
            json!({"outcome":"blocked","reason":"merge_adapter_unavailable"})
        }
        _ => Value::Null,
    }
}

fn reason<'a>(v: &'a Value, fallback: &'static str) -> &'a str {
    v["reason"]
        .as_str()
        .filter(|s| s.len() <= 64 && identifier(s))
        .unwrap_or(fallback)
}

impl Engine {
    pub(super) fn write_lease(&self) -> ResultOf<File> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.state_dir.join("merge-write.lock"))
            .map_err(|_| DOWN)?;
        // SAFETY: file is live. Never explicitly unlock: an in-flight writer
        // inherited this open description and may survive a service crash.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(
                if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
                    Fault(409, "Factory merge writer in flight; retry policy save")
                } else {
                    DOWN
                },
            );
        }
        Ok(file)
    }

    pub(super) fn resume(self: &Arc<Self>) -> ResultOf<()> {
        let id: Option<String> = self
            .db()?
            .query_row("SELECT id FROM jobs WHERE state='merge_pending'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(id) = id {
            let engine = Arc::clone(self);
            thread::Builder::new()
                .name("factory-merge-resume".into())
                .spawn(move || engine.drive_merge(&id))
                .map_err(|_| DOWN)?;
        }
        Ok(())
    }

    pub(super) fn published(&self, job: &Job, result: &worker::Publication) -> ResultOf<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let current = policy::get(&tx, &job.project)?;
        let admitted: Option<i64> = tx.query_row(
            "SELECT admitted_revision FROM factory_merge WHERE job_id=?1",
            [&job.id],
            |r| r.get(0),
        )?;
        let (pending, status, reason, wait) = match (admitted, &job.pin.merge) {
            (None, _) => (false, "manual", "not_opted_in_at_admission", 0),
            (Some(rev), _)
                if current["merge_mode"] != "after_tests"
                    || current["revision"].as_i64() != Some(rev) =>
            {
                (false, "blocked", "policy_changed", 0)
            }
            (_, None) => (false, "blocked", "merge_adapter_unconfigured", 0),
            (_, Some(conf)) => (true, "pending", "checking_provider", conf.wait),
        };
        let now = util::now_i();
        tx.execute("UPDATE factory_merge SET status=?1,reason=?2,deadline=?3,phase='inspect' WHERE job_id=?4", params![status,reason,now+wait,job.id])?;
        let changed = tx.execute("UPDATE jobs SET state=?1,updated_at=?2,pr_url=?3,commit_sha=?4 WHERE id=?5 AND state='publishing'", params![if pending {"merge_pending"} else {"succeeded"},now,result.pr_url,result.commit_sha,job.id])?;
        if changed != 1 {
            return Err(DOWN);
        }
        tx.commit()?;
        drop(db);
        if pending {
            self.drive_merge(&job.id);
        }
        Ok(())
    }

    fn merge_done(&self, id: &str, status: &str, reason: &str, sha: Option<&str>) -> ResultOf<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute("UPDATE factory_merge SET status=?1,reason=?2,merge_sha=?3,phase='done' WHERE job_id=?4", params![status,reason,sha,id])?;
        tx.execute(
            "UPDATE jobs SET state='succeeded',updated_at=?1 WHERE id=?2 AND state='merge_pending'",
            params![util::now_i(), id],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn drive_merge(&self, id: &str) {
        if self.merge_loop(id).is_err() {
            crate::warn!(
                "routewise.factory",
                "Factory merge gate persistence unavailable; durable claim preserved"
            );
        }
    }

    fn merge_loop(&self, id: &str) -> ResultOf<()> {
        let gate = self.db()?.query_row("SELECT j.project,j.revision,j.pr_url,j.commit_sha,m.admitted_revision,m.binding,m.deadline
            FROM jobs j JOIN factory_merge m ON m.job_id=j.id WHERE j.id=?1 AND j.state='merge_pending'", [id], |r| Ok(Gate {
            project:r.get(0)?, revision:r.get(1)?, url:r.get(2)?, head:r.get(3)?, admitted:r.get(4)?, binding:r.get(5)?, deadline:r.get(6)?,
        }))?;
        let Some(pin) = self
            .projects
            .get(&gate.project)
            .filter(|p| p.revision == gate.revision)
        else {
            return self.unbound_gate(id);
        };
        let Some(conf) = pin
            .merge
            .as_ref()
            .filter(|c| c.binding.to_string() == gate.binding)
        else {
            return self.unbound_gate(id);
        };
        let Some(number) = gate
            .url
            .strip_prefix(&pin.pr_url_prefix)
            .and_then(|n| n.parse::<u64>().ok())
        else {
            return self.unbound_gate(id);
        };
        let repo = pin
            .pr_url_prefix
            .strip_prefix("https://github.com/")
            .and_then(|v| v.strip_suffix("/pull/"))
            .ok_or(DOWN)?;
        let end = Instant::now()
            + Duration::from_secs((gate.deadline - util::now_i()).clamp(0, conf.wait) as u64);
        let mut input = json!({"version":1,"job_id":id,"repository":repo,"number":number,"base":conf.binding["base"],
            "base_sha":gate.revision,"head_sha":gate.head,"credential_file":conf.binding["credential_file"],"check_apps":conf.binding["check_apps"]});
        loop {
            let (phase, ready_attempted, ack): (String, bool, Option<String>) =
                self.db()?.query_row(
                    "SELECT phase,ready_attempted,ack_sha FROM factory_merge WHERE job_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
            if phase == "merge_claimed" {
                if Instant::now() >= end {
                    return self.merge_done(id, "unknown", "merge_not_confirmed", None);
                }
                let reply = invoke(conf, &input, end, "reconcile", None);
                let sha = reply["merge_sha"]
                    .as_str()
                    .filter(|s| lower_hex(s, 40) && !s.bytes().all(|b| b == b'0'));
                if reply["outcome"] == "merged"
                    && sha.is_some()
                    && (ack.is_none() || ack.as_deref() == sha)
                {
                    return self.merge_done(id, "merged", "verified_provider_merge", sha);
                }
                if reply["outcome"] == "blocked" || reply["outcome"] == "merged" {
                    return self.merge_done(
                        id,
                        "unknown",
                        reason(&reply, "merge_readback_mismatch"),
                        None,
                    );
                }
                thread::sleep(
                    end.saturating_duration_since(Instant::now())
                        .min(Duration::from_secs(2)),
                );
                continue;
            }
            let current = policy::get(&*self.db()?, &gate.project)?;
            if current["merge_mode"] != "after_tests"
                || current["revision"].as_i64() != Some(gate.admitted)
            {
                return self.merge_done(id, "blocked", "policy_changed", None);
            }
            if Instant::now() >= end {
                return self.merge_done(id, "blocked", "merge_gate_timeout", None);
            }
            input["required_checks"] = current["required_checks"].clone();
            let observation = invoke(conf, &input, end, "inspect", None);
            let stage = match observation["outcome"].as_str() {
                Some("ready_required") if !ready_attempted => Some("ready"),
                Some("eligible") => Some("merge"),
                Some("blocked") => {
                    return self.merge_done(
                        id,
                        "blocked",
                        reason(&observation, "provider_blocked"),
                        None,
                    )
                }
                _ => None,
            };
            if let Some(stage) = stage {
                let writes = self.merge_writes.lock().map_err(|_| DOWN)?;
                let lease = match self.write_lease() {
                    Ok(lease) => lease,
                    Err(Fault(409, _)) => {
                        return self.merge_done(id, "blocked", "previous_writer_in_flight", None)
                    }
                    Err(other) => return Err(other),
                };
                let current = policy::get(&*self.db()?, &gate.project)?;
                if current["merge_mode"] != "after_tests"
                    || current["revision"].as_i64() != Some(gate.admitted)
                {
                    return self.merge_done(id, "blocked", "policy_changed", None);
                }
                if Instant::now() >= end {
                    return self.merge_done(id, "blocked", "merge_gate_timeout", None);
                }
                if stage == "ready" {
                    self.db()?.execute("UPDATE factory_merge SET ready_attempted=1,reason='marking_ready' WHERE job_id=?1", [id])?;
                } else {
                    self.db()?.execute("UPDATE factory_merge SET phase='merge_claimed',reason='verifying_merge' WHERE job_id=?1", [id])?;
                }
                let reply = invoke(conf, &input, end, stage, Some(&lease));
                drop(lease);
                drop(writes);
                if reply["outcome"] == "blocked" {
                    return self.merge_done(
                        id,
                        "blocked",
                        reason(&reply, "provider_blocked"),
                        None,
                    );
                }
                if stage == "merge" {
                    if let Some(sha) = reply["merge_sha"].as_str().filter(|s| lower_hex(s, 40)) {
                        self.db()?.execute(
                            "UPDATE factory_merge SET ack_sha=?1 WHERE job_id=?2",
                            params![sha, id],
                        )?;
                    }
                }
                continue;
            }
            self.db()?.execute(
                "UPDATE factory_merge SET reason=?1 WHERE job_id=?2",
                params![
                    reason(
                        &observation,
                        if ready_attempted {
                            "waiting_for_ready_or_checks"
                        } else {
                            "checking_provider"
                        }
                    ),
                    id
                ],
            )?;
            thread::sleep(
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(2)),
            );
        }
    }

    fn unbound_gate(&self, id: &str) -> ResultOf<()> {
        let claimed: bool = self.db()?.query_row(
            "SELECT phase='merge_claimed' FROM factory_merge WHERE job_id=?1",
            [id],
            |r| r.get(0),
        )?;
        self.merge_done(
            id,
            if claimed { "unknown" } else { "blocked" },
            "merge_registration_changed",
            None,
        )
    }
}

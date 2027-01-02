//! Opt-in, single-slot Factory pilot. The registered worker, not Routewise,
//! owns rootless Podman isolation, the per-job workspace and external effects.
//!
//! Set ROUTEWISE_FACTORY_PROJECTS to an absolute, administrator-controlled JSON
//! file, e.g. {"sample":{"worker":"/srv/factory/worker-v1","revision":
//! "0123456789abcdef0123456789abcdef01234567","timeout_seconds":600,
//! "max_fix_attempts":1,"pr_url_prefix":"https://github.com/org/repo/pull/"}}.
//! Keep versioned executable paths, their dependencies
//! and registry ancestors outside job control. Reload only by server restart.
//! All ready dashboard accounts can submit to these allowlisted projects; only
//! register projects all such accounts may use. Tasks must be benign and contain
//! no secrets. Never interpolate task text into commands or accept user URLs,
//! revisions, credentials, executable paths, mounts or container arguments.
//! For Hermes, set ROUTEWISE_FACTORY_CREDENTIALS to an absolute 0600 JSON file
//! mapping SHA-256 hex digests of full `rw_factory_<64 random lowercase hex>`
//! tokens to the private `factory_owner_id` from dashboard-users.json. A ready
//! user's first authenticated Factory request initializes this ID. Replace the
//! credential file atomically to rotate/revoke; pass the raw token via the
//! client's secret store as Authorization: Bearer, never JSON or argv.
//!
//! Worker protocol v1: no argv, clean environment (fixed PATH), cwd `/`.
//! Read one newline-terminated JSON object on stdin:
//! {version:1,job_id,project,revision,task,stage,attempt}. Resolve project policy
//! and credentials separately in the trusted wrapper. `attempt` starts at 1.
//! Work may edit and test; it MUST NOT publish or notify. Exit 0 with exactly
//! one JSON object on stdout, {"outcome":"ready"}, "retryable_test_failure" or
//! "failed". Only confirmed, cleaned-up test failures permit the next fix.
//! Publish runs at most once with the same attempt as `ready`. Use job_id as
//! the external effect correlation key. Report `published` with `pr_url` and
//! `commit_sha` after verifying the remote PR's project and exact head, and
//! confirming all other effects. The server validates the pinned URL prefix
//! plus a numeric PR ID and full SHA; it does not call the provider. Report
//! `not_published` only when no external effect occurred, otherwise
//! `publication_unknown`. Never report a result before the invocation's
//! processes/containers are cleaned up. Emit only bounded diagnostics on stderr;
//! Routewise discards them. Both pipes must close (stdout <= 4 KiB, stderr <=
//! 16 KiB). One wall-clock budget covers all attempts and publication.
//!
//! During work cancellation persists before TERM is sent to the worker process
//! group, with 500 ms before KILL. Detached Podman processes are the wrapper's
//! responsibility: it must track and clean up only that job's resources. No
//! cancellation once publishing has been durably claimed; a late result cannot
//! make an interrupted publication safe to retry. An abnormal/in-flight crash
//! quarantines the slot, even on restart. Before clearing `quarantine` offline,
//! an administrator must stop all contenders, reconcile the affected job's
//! resources and external effects, back up the DB, then clear only that row's
//! flag. Keep terminal rows/idempotency keys; never replay an ambiguous job.

mod merge;
mod policy;
pub(crate) mod registry;
pub(crate) mod github_app;
mod roles;
mod worker;

use crate::{persistence::paths, util};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

pub(crate) const MAX_TASK: usize = 4096;
const ACTIVE: &str = "('working','cancelling','publishing')";
const VIEW: &str = "j.id,j.project,j.revision,j.state,j.attempt,j.created_at,j.updated_at,
    j.quarantine,j.pr_url,j.commit_sha,m.status,m.reason,m.merge_sha";
type Response = Result<(u16, Value), Fault>;
type ResultOf<T> = Result<T, Fault>;

#[derive(Clone, Copy)]
pub(crate) struct Fault(pub u16, pub &'static str);
const DOWN: Fault = Fault(503, "Factory unavailable; contact the operator");
const MISSING: Fault = Fault(404, "not found");
impl From<rusqlite::Error> for Fault {
    fn from(_: rusqlite::Error) -> Self {
        DOWN
    }
}

fn read_view(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut view = json!({
        "id": row.get::<_, String>(0)?, "project": row.get::<_, String>(1)?,
        "revision": row.get::<_, String>(2)?, "state": row.get::<_, String>(3)?,
        "attempt": row.get::<_, u32>(4)?, "created_at": row.get::<_, i64>(5)?,
        "updated_at": row.get::<_, i64>(6)?, "quarantined": row.get::<_, bool>(7)?,
    });
    if let (Some(url), Some(sha)) = (
        row.get::<_, Option<String>>(8)?,
        row.get::<_, Option<String>>(9)?,
    ) {
        view["pr_url"] = json!(url);
        view["commit_sha"] = json!(sha);
    }
    if let Some(status) = row.get::<_, Option<String>>(10)? {
        view["merge_status"] = json!(status);
        view["merge_reason"] = json!(row.get::<_, Option<String>>(11)?);
    }
    if let Some(sha) = row.get::<_, Option<String>>(12)? {
        view["merge_sha"] = json!(sha);
    }
    Ok(view)
}

#[derive(Clone)]
struct Project {
    worker: PathBuf,
    revision: String,
    pr_url_prefix: String,
    timeout: u64,
    max_fixes: u32,
    merge: Option<merge::Config>,
    role_targets: Option<roles::Catalog>,
    binding: Option<registry::Binding>,
}

pub(crate) fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn read_registry(file: &Path, private: bool) -> Option<Value> {
    use std::os::unix::fs::MetadataExt;
    const MAX: u64 = 64 * 1024;
    if !file.is_absolute() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(file)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file()
        || !matches!(meta.uid(), 0) && meta.uid() != uid
        || meta.mode() & (if private { 0o077 } else { 0o022 }) != 0
    {
        return None;
    }
    let mut data = Vec::new();
    file.take(MAX + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > MAX {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

pub(crate) fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn bearer_owner(token: &str) -> Option<String> {
    if !lower_hex(token.strip_prefix("rw_factory_")?, 64) {
        return None;
    }
    let file = paths::factory_credentials_file()?;
    let config = read_registry(&file, true)?;
    let owner = config.get(util::sha256_hex(token.as_bytes()))?.as_str()?;
    lower_hex(owner, 32).then(|| owner.to_owned())
}

fn pr_prefix(s: &str) -> bool {
    let Some((host, repo)) = s.strip_prefix("https://").and_then(|v| v.split_once('/')) else {
        return false;
    };
    let Some((org, repo)) = repo.strip_suffix("/pull/").and_then(|v| v.split_once('/')) else {
        return false;
    };
    s.len() <= 240
        && host.contains('.')
        && host
            .split('.')
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        && [org, repo].into_iter().all(|v| {
            !v.is_empty()
                && !matches!(v, "." | "..")
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn projects(file: &Path) -> Option<HashMap<String, Project>> {
    let doc = read_registry(file, false)?;
    let rows = doc.as_object()?;
    if rows.len() > 64 {
        return None;
    }
    rows.iter()
        .map(|(id, v)| {
            if !identifier(id)
                || v.as_object()?.len()
                    != 5 + usize::from(v.get("merge").is_some())
                        + usize::from(v.get("role_targets").is_some())
                        + usize::from(v.get("enrollment").is_some())
            {
                return None;
            }
            let executable = Path::new(v["worker"].as_str()?);
            if !executable.is_absolute() {
                return None;
            }
            let worker = executable.canonicalize().ok()?;
            let meta = fs::metadata(&worker).ok()?;
            if !meta.is_file()
                || meta.permissions().mode() & 0o111 == 0
                || meta.permissions().mode() & 0o022 != 0
            {
                return None;
            }
            let revision = v["revision"].as_str()?;
            if !matches!(revision.len(), 40 | 64)
                || !revision.bytes().all(|b| b.is_ascii_hexdigit())
                || revision.bytes().all(|b| b == b'0')
            {
                return None;
            }
            let timeout = v["timeout_seconds"].as_u64()?;
            let prefix = v["pr_url_prefix"].as_str()?;
            let max_fixes = v["max_fix_attempts"].as_u64()?;
            if !(1..=3600).contains(&timeout) || max_fixes > 3 || !pr_prefix(prefix) {
                return None;
            }
            let merge = match v.get("merge") {
                None => None,
                Some(config) if lower_hex(revision, 40) => {
                    Some(merge::Config::parse(config, prefix)?)
                }
                _ => return None,
            };
            let binding = match v.get("enrollment") {
                Some(value)
                    if merge.is_none()
                        && id.as_bytes()[0].is_ascii_alphanumeric()
                        && !id.bytes().any(|b| b.is_ascii_uppercase()) =>
                {
                    Some(registry::Binding::parse(value, prefix, revision)?)
                }
                Some(_) => return None,
                None => None,
            };
            let role_targets = match v.get("role_targets") {
                Some(value) if lower_hex(revision, revision.len()) => Some(roles::catalog(value)?),
                Some(_) => return None,
                None => None,
            };
            Some((
                id.clone(),
                Project {
                    worker,
                    revision: revision.into(),
                    pr_url_prefix: prefix.into(),
                    timeout,
                    max_fixes: max_fixes as u32,
                    merge,
                    role_targets,
                    binding,
                },
            ))
        })
        .collect()
}

pub(crate) enum Pilot {
    Disabled,
    Unavailable,
    Enabled(Arc<Engine>),
}

impl Pilot {
    pub(crate) fn load() -> Self {
        let Some(file) = paths::factory_projects_file() else {
            return Self::Disabled;
        };
        let loaded = projects(&file)
            .and_then(|projects| Engine::open(projects, &paths::factory_state_dir()).ok())
            .map(Arc::new)
            .filter(|engine| engine.resume().is_ok());
        match loaded {
            Some(engine) => Self::Enabled(engine),
            None => {
                crate::warn!(
                    "routewise.factory",
                    "Factory disabled: invalid project registry or unavailable state lock/database"
                );
                Self::Unavailable
            }
        }
    }
}

pub(crate) struct Engine {
    projects: HashMap<String, Project>,
    db: Mutex<Connection>,
    merge_writes: Mutex<()>,
    state_dir: PathBuf,
    // Held by the active driver even if the HTTP server releases its state.
    _lease: File,
}

struct Job {
    id: String,
    project: String,
    task: String,
    pin: Project,
    role_snapshot: Option<Value>,
}

impl Engine {
    fn open(projects: HashMap<String, Project>, dir: &Path) -> ResultOf<Self> {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if uid == 0 {
            return Err(DOWN);
        }
        fs::create_dir_all(dir.parent().ok_or(DOWN)?).map_err(|_| DOWN)?;
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(DOWN),
        }
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(dir).map_err(|_| DOWN)?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(DOWN);
        }
        let lease = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(dir.join("runner.lock"))
            .map_err(|_| DOWN)?;
        // SAFETY: lease is a live fd; this lock is held for the life of Engine.
        if unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(DOWN);
        }
        let mut db = Connection::open(dir.join("jobs.sqlite3"))?;
        db.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA synchronous=EXTRA; PRAGMA fullfsync=ON;",
        )?;
        let tx = db.transaction()?;
        tx.execute_batch(&format!("CREATE TABLE IF NOT EXISTS jobs (
            id TEXT PRIMARY KEY, owner TEXT NOT NULL, idem TEXT NOT NULL, task_digest TEXT NOT NULL,
            project TEXT NOT NULL, revision TEXT NOT NULL, worker TEXT NOT NULL, timeout_seconds INTEGER NOT NULL,
            max_fix_attempts INTEGER NOT NULL, pr_url_prefix TEXT NOT NULL, state TEXT NOT NULL,
            attempt INTEGER NOT NULL DEFAULT 1, pr_url TEXT, commit_sha TEXT,
            created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, quarantine INTEGER NOT NULL DEFAULT 0,
            UNIQUE(owner,idem));
            CREATE UNIQUE INDEX IF NOT EXISTS factory_one_active ON jobs((1)) WHERE state IN {ACTIVE};"))?;
        tx.execute(&format!("UPDATE jobs SET state=CASE WHEN state='publishing' THEN 'publication_unknown' ELSE 'interrupted' END,
            updated_at=?1, quarantine=1 WHERE state IN {ACTIVE}"), [util::now_i()])?;
        policy::schema(&tx)?;
        registry::schema(&tx)?;
        github_app::schema(&tx)?;
        roles::schema(&tx)?;
        merge::schema(&tx)?;
        tx.commit()?;
        Ok(Self {
            projects,
            db: Mutex::new(db),
            merge_writes: Mutex::new(()),
            state_dir: dir.to_owned(),
            _lease: lease,
        })
    }

    fn db(&self) -> ResultOf<MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| DOWN)
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        owner: &str,
        key: &str,
        project: &str,
        task: &str,
    ) -> Response {
        let digest = util::sha256_hex(task.as_bytes());
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let existing = tx
            .query_row(
                "SELECT id,project,task_digest FROM jobs WHERE owner=?1 AND idem=?2",
                params![owner, key],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((id, prior_project, prior_digest)) = existing {
            if prior_project != project || prior_digest != digest {
                return Err(Fault(
                    409,
                    "Idempotency key already used for a different request",
                ));
            }
            return Ok((200, view(&tx, owner, &id)?));
        }
        let pin = self.projects.get(project).ok_or(MISSING)?.clone();
        if !registry::allowed(&tx, project, &pin, owner)? {
            return Err(MISSING);
        }
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE quarantine=1)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(DOWN);
        }
        if tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM jobs WHERE state IN {ACTIVE} OR state='merge_pending')"),
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Fault(409, "Factory runner is busy"));
        }
        let id = util::uuid_hex();
        let role_snapshot = if let Some(catalog) = &pin.role_targets {
            let mut snapshot = policy::get(&tx, project)?;
            roles::present(&mut snapshot, Some(catalog));
            if roles::validate(catalog, &snapshot).is_err()
                || snapshot["roles"]["edit"]
                    .as_array()
                    .map_or(true, Vec::is_empty)
            {
                return Err(Fault(409, "Factory edit target required"));
            }
            Some(snapshot)
        } else {
            None
        };
        let job = Job {
            id: id.clone(),
            project: project.into(),
            task: task.into(),
            pin,
            role_snapshot,
        };
        tx.execute("INSERT INTO jobs(id,owner,idem,task_digest,project,revision,worker,timeout_seconds,max_fix_attempts,pr_url_prefix,state,created_at,updated_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'working',?11,?11)",
            params![id,owner,key,digest,project,job.pin.revision,job.pin.worker.to_str().ok_or(DOWN)?,job.pin.timeout,job.pin.max_fixes,job.pin.pr_url_prefix,util::now_i()])?;
        merge::admit(&tx, &job)?;
        registry::pin(&tx, &job)?;
        if let Some(snapshot) = &job.role_snapshot {
            roles::admit(&tx, &job, snapshot)?;
        }
        let accepted = view(&tx, owner, &id)?;
        tx.commit()?;
        drop(db);
        let engine = Arc::clone(self);

        if thread::Builder::new()
            .name("factory-job".into())
            .spawn(move || {
                if engine.drive(&job).is_err() {
                    // Leave the durable active claim in place if its result cannot be committed.
                    crate::warn!(
                        "routewise.factory",
                        "Factory job transition unavailable; operator reconciliation required"
                    );
                }
            })
            .is_err()
        {
            self.finish(&id, "failed", false)?;
            return Err(DOWN);
        }
        Ok((202, accepted))
    }

    pub(crate) fn status(&self, owner: &str, id: &str) -> Response {
        Ok((200, view(&*self.db()?, owner, id)?))
    }

    pub(crate) fn cancel(&self, owner: &str, id: &str) -> Response {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let original = view(&tx, owner, id)?;
        let code = match original["state"].as_str() {
            Some("working") => {
                tx.execute(
                    "UPDATE jobs SET state='cancelling',updated_at=?1 WHERE id=?2",
                    params![util::now_i(), id],
                )?;
                202
            }
            Some("cancelling") => 202,
            Some("publishing" | "merge_pending") => {
                return Err(Fault(
                    409,
                    "Publication already started; cancellation is unsafe",
                ))
            }
            _ => 200,
        };
        let current = if code == 202 {
            view(&tx, owner, id)?
        } else {
            original
        };
        tx.commit()?;
        Ok((code, current))
    }

    fn cancelling(&self, id: &str) -> ResultOf<bool> {
        Ok(self.db()?.query_row(
            "SELECT state='cancelling' FROM jobs WHERE id=?1",
            [id],
            |r| r.get(0),
        )?)
    }

    fn finish(&self, id: &str, state: &str, quarantine: bool) -> ResultOf<()> {
        let changed = self.db()?.execute(
            &format!(
                "UPDATE jobs SET state=CASE WHEN state='cancelling' THEN 'cancelled' ELSE ?1 END,
            updated_at=?2, quarantine=?3 WHERE id=?4 AND state IN {ACTIVE}"
            ),
            params![state, util::now_i(), quarantine, id],
        )?;
        if changed != 1 {
            return Err(DOWN);
        }
        Ok(())
    }

    fn publisher_token(&self, job: &Job) -> ResultOf<Option<String>> {
        match job.pin.binding.as_ref() { Some(binding) => self.github_token(binding), None => Ok(None) }
    }

    fn drive(&self, job: &Job) -> ResultOf<()> {
        use worker::ResultCode::*;
        let deadline = Instant::now() + Duration::from_secs(job.pin.timeout);
        if let Some(snapshot) = &job.role_snapshot {
            return self.drive_roles(job, snapshot, deadline);
        }
        for attempt in 1..=job.pin.max_fixes + 1 {
            let outcome = worker::run(job, "work", attempt, deadline, None, || self.cancelling(&job.id));
            match outcome {
                Reply(ref s) if s == "retryable_test_failure" && attempt <= job.pin.max_fixes => {
                    let updated = self.db()?.execute(
                        "UPDATE jobs SET attempt=?1,updated_at=?2 WHERE id=?3 AND state='working'",
                        params![attempt + 1, util::now_i(), job.id],
                    )?;
                    if updated == 0 {
                        return self.finish(&job.id, "cancelled", false);
                    }
                }
                Reply(ref s) if s == "ready" => {
                    if Instant::now() >= deadline {
                        return self.finish(&job.id, "timed_out", false);
                    }
                    let claimed = self.db()?.execute("UPDATE jobs SET state='publishing',updated_at=?1 WHERE id=?2 AND state='working'", params![util::now_i(),job.id])?;
                    if claimed == 0 {
                        return self.finish(&job.id, "cancelled", false);
                    }
                    let token = match self.publisher_token(job) {
                        Ok(token) => token, Err(_) => return self.finish(&job.id, "failed", false),
                    };
                    let outcome = worker::run(job, "publish", attempt, deadline, token.as_deref(), || Ok(false));
                    if let Some(token) = token { github_app::revoke(&token); }
                    return match outcome {
                        Published(result) => self.published(job, &result),
                        Reply(s) if s == "not_published" => self.finish(&job.id, "failed", false),
                        BeforeStart(_) => self.finish(&job.id, "failed", false),
                        _ => self.finish(&job.id, "publication_unknown", true),
                    };
                }
                Reply(s) if s == "failed" || s == "retryable_test_failure" => {
                    return self.finish(&job.id, "failed", false)
                }
                BeforeStart(state) => return self.finish(&job.id, state, false),
                Stopped(state) => return self.finish(&job.id, state, true),
                Reply(_) | Published(_) | Role(_) => {
                    return self.finish(&job.id, "interrupted", true)
                }
            }
        }
        Err(DOWN)
    }
}

fn view(db: &Connection, owner: &str, id: &str) -> ResultOf<Value> {
    let mut entry = db.query_row(
        &format!("SELECT {VIEW} FROM jobs j LEFT JOIN factory_merge m ON j.id=m.job_id WHERE j.owner=?1 AND j.id=?2"),
        params![owner, id],
        read_view,
    )
    .optional()?
    .ok_or(MISSING)?;
    roles::extend_view(db, id, &mut entry)?;
    if let Some(binding) = registry::bound(db, id)? {
        entry["repository"] = json!(binding.repository);
        entry["branch"] = json!(binding.branch);
    }
    Ok(entry)
}

impl Job {
    fn bind(&self, mut input: Value) -> Value {
        if let Some(binding) = &self.pin.binding {
            input["repository_binding"] = json!(binding);
        }
        input
    }
}

//! Repository verification and durable enrollment. Registration alone never
//! provisions an executable worker or gives a job permission to run.
use super::{
    identifier, lower_hex, read_registry, Engine, Fault, Project, Response, ResultOf, DOWN, MISSING,
};
use crate::{persistence::paths, util};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read};

const VERIFY_FAILED: Fault = Fault(
    422,
    "GitHub repository, branch or connection scope could not be verified",
);
const STALE: Fault = Fault(409, "Factory project revision is stale");
const MAX_PROJECTS: i64 = 64;

fn worker_slug(value: &str) -> bool {
    identifier(value)
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && !value.bytes().any(|b| b.is_ascii_uppercase())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub repository: String,
    pub repository_id: u64,
    pub branch: String,
    pub connection: String,
    pub test_policy: String,
}

impl Binding {
    fn valid(&self) -> bool {
        let Some((owner, repo)) = self.repository.split_once('/') else {
            return false;
        };
        let simple = |v: &str, max| {
            !v.is_empty()
                && v.len() <= max
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        };
        simple(owner, 39)
            && !owner.contains('_')
            && (1..=100).contains(&repo.len())
            && !matches!(repo, "." | "..")
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && simple(&self.branch, 80)
            && self.branch.as_bytes()[0].is_ascii_alphanumeric()
            && worker_slug(&self.connection)
            && lower_hex(&self.test_policy, 64)
    }

    pub(super) fn parse(value: &Value, prefix: &str, sha: &str) -> Option<Self> {
        let b: Self = serde_json::from_value(value.clone()).ok()?;
        (b.valid()
            && valid_id(b.repository_id)
            && valid_sha(sha)
            && prefix == format!("https://github.com/{}/pull/", b.repository))
        .then_some(b)
    }
}

pub(super) fn valid_id(id: u64) -> bool {
    (1..=9_007_199_254_740_991).contains(&id)
}
fn valid_sha(sha: &str) -> bool {
    lower_hex(sha, 40) && sha.bytes().any(|b| b != b'0')
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    pub project: String,
    repository: String,
    branch: String,
    connection: String,
    test_policy: String,
    #[serde(default)]
    custom_test_policy: Option<TestPolicy>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TestPolicy {
    image: String,
    checks: Vec<String>,
    test_seconds: u32,
    retry_codes: Vec<u8>,
}

impl TestPolicy {
    fn digest(&self) -> ResultOf<String> {
        if !lower_hex(&self.image, 64)
            || !(1..=1800).contains(&self.test_seconds)
            || !(1..=64).contains(&self.checks.len())
            || !self.checks[0].starts_with("/")
            || self
                .checks
                .iter()
                .any(|s| s.len() > 1024 || s.contains(char::from(0)))
            || self.retry_codes.len() > 123
            || self
                .retry_codes
                .iter()
                .any(|code| !(1..=123).contains(code))
        {
            return Err(Fault(
                400,
                "Enter a pinned image, absolute test executable, and valid test limits",
            ));
        }
        let bytes = serde_json::to_vec(&(
            &self.image,
            &self.checks,
            self.test_seconds,
            &self.retry_codes,
        ))
        .map_err(|_| DOWN)?;
        Ok(util::hex(&Sha256::digest(bytes)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub revision: i64,
    pub enabled: bool,
    pub accounts: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Enrollment {
    binding: Binding,
    base_sha: String,
    grants: BTreeMap<String, String>, // email -> durable account generation, not email authority
    revision: i64,
    enabled: bool,
    verified_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    test_spec: Option<TestPolicy>,
}

pub(super) fn schema(db: &Connection) -> ResultOf<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS factory_enrollment (
        project TEXT PRIMARY KEY, entry TEXT NOT NULL, actor TEXT NOT NULL, updated_at INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS factory_job_repository (
        job TEXT PRIMARY KEY REFERENCES jobs(id), binding TEXT NOT NULL);")?;
    Ok(())
}

fn stored(db: &Connection, project: &str) -> ResultOf<Option<Enrollment>> {
    let entry: Option<String> = db
        .query_row(
            "SELECT entry FROM factory_enrollment WHERE project=?1",
            [project],
            |row| row.get(0),
        )
        .optional()?;
    entry
        .map(|entry| serde_json::from_str(&entry).map_err(|_| DOWN))
        .transpose()
}

fn matched(entry: &Enrollment, pin: &Project) -> bool {
    pin.binding.as_ref() == Some(&entry.binding) && pin.revision == entry.base_sha
}

pub(super) fn allowed(
    db: &Connection,
    project: &str,
    pin: &Project,
    owner: &str,
) -> ResultOf<bool> {
    Ok(match stored(db, project)? {
        None => pin.binding.is_none(), // original trusted operator registry
        Some(entry) => {
            entry.enabled && matched(&entry, pin) && entry.grants.values().any(|id| id == owner)
        }
    })
}

pub(super) fn bound(db: &Connection, job: &str) -> ResultOf<Option<Binding>> {
    let encoded: Option<String> = db
        .query_row(
            "SELECT binding FROM factory_job_repository WHERE job=?1",
            [job],
            |row| row.get(0),
        )
        .optional()?;
    encoded
        .map(|value| serde_json::from_str(&value).map_err(|_| DOWN))
        .transpose()
}

pub(super) fn pin(db: &Connection, job: &super::Job) -> ResultOf<()> {
    if let Some(binding) = &job.pin.binding {
        db.execute(
            "INSERT INTO factory_job_repository(job,binding) VALUES(?1,?2)",
            params![job.id, serde_json::to_string(binding).map_err(|_| DOWN)?],
        )?;
    }
    Ok(())
}

fn connections() -> Option<Value> {
    read_registry(&paths::factory_connections_file()?, true)
}

fn test_policies() -> BTreeMap<String, String> {
    paths::factory_test_policies_file()
        .and_then(|file| read_registry(&file, false))
        .and_then(|doc| serde_json::from_value::<BTreeMap<String, String>>(doc).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, digest)| identifier(id) && lower_hex(digest, 64))
        .take(64)
        .collect()
}

pub(super) fn installation_token(token: &str) -> bool {
    token.strip_prefix("ghs_").is_some_and(|s| {
        (20..=4096).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}

// Fixed REST origin, no redirects, ambient proxy or credential forwarding.
fn verify(binding: &Binding) -> ResultOf<(u64, String)> {
    let doc = connections().ok_or(VERIFY_FAILED)?;
    let token = doc
        .get(&binding.connection)
        .and_then(Value::as_str)
        .ok_or(VERIFY_FAILED)?;
    if !installation_token(token) {
        return Err(VERIFY_FAILED);
    }
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(std::time::Duration::from_secs(4))
        .build();
    verify_with(binding, |path| {
        let resp = agent
            .get(&format!("https://api.github.com{path}"))
            .set("Authorization", &format!("Bearer {token}"))
            .set("User-Agent", "Routewise-Factory")
            .set("Accept", "application/vnd.github+json")
            .set("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .map_err(|_| VERIFY_FAILED)?;
        if resp.status() != 200 {
            return Err(VERIFY_FAILED);
        }
        let mut data = Vec::new();
        resp.into_reader()
            .take(131_073)
            .read_to_end(&mut data)
            .map_err(|_| VERIFY_FAILED)?;
        if data.len() > 131_072 {
            return Err(VERIFY_FAILED);
        }
        serde_json::from_slice(&data).map_err(|_| VERIFY_FAILED)
    })
}

pub(super) fn verify_with(
    binding: &Binding,
    mut get: impl FnMut(&str) -> ResultOf<Value>,
) -> ResultOf<(u64, String)> {
    let doc = get("/installation/repositories?per_page=2")?;
    let repos = doc["repositories"]
        .as_array()
        .filter(|v| v.len() == 1)
        .ok_or(VERIFY_FAILED)?;
    let repo = &repos[0];
    let id = repo["id"]
        .as_u64()
        .filter(|id| valid_id(*id))
        .ok_or(VERIFY_FAILED)?;
    if doc["total_count"].as_u64() != Some(1)
        || repo["full_name"].as_str() != Some(&binding.repository)
        || repo["archived"].as_bool() != Some(false)
        || repo["disabled"].as_bool() != Some(false)
        || (binding.repository_id != 0 && binding.repository_id != id)
    {
        return Err(VERIFY_FAILED);
    }
    let branch = get(&format!(
        "/repos/{}/branches/{}",
        binding.repository, binding.branch
    ))?;
    if branch["name"].as_str() != Some(&binding.branch) {
        return Err(VERIFY_FAILED);
    }
    let sha = branch["commit"]["sha"]
        .as_str()
        .filter(|s| valid_sha(s))
        .ok_or(VERIFY_FAILED)?;
    // Read access is not evidence that PR writes or publication work.
    if !get(&format!("/repos/{}/pulls?per_page=1", binding.repository))?.is_array() {
        return Err(VERIFY_FAILED);
    }
    Ok((id, sha.into()))
}

fn row(project: &str, e: &Enrollment, pin: Option<&Project>) -> Value {
    let configured = pin.is_some_and(|pin| pin.binding.as_ref() == Some(&e.binding));
    json!({"project":project,"repository":e.binding.repository,"repository_id":e.binding.repository_id,
        "branch":e.binding.branch,"base_sha":e.base_sha,"connection":e.binding.connection,
        "test_policy":e.binding.test_policy,"enabled":e.enabled && pin.is_some_and(|p| matched(e,p)),"worker_configured":configured,
        "verified_at":e.verified_at,"test_spec":e.test_spec,"revision":e.revision,"accounts":e.grants.keys().collect::<Vec<_>>()})
}

impl Engine {
    fn verify_connection(&self, binding: &Binding) -> ResultOf<(u64, String)> {
        if binding.connection == super::github_app::CONNECTION {
            self.github_verify(binding)
        } else {
            verify(binding)
        }
    }

    pub(crate) fn discover_projects(&self, owner: &str) -> Response {
        let db = self.db()?;
        let mut entries = Vec::new();
        let mut projects: Vec<_> = self.projects.iter().collect();
        projects.sort_unstable_by_key(|(id, _)| *id);
        for (project, pin) in projects {
            if !allowed(&db, project, pin, owner)? {
                continue;
            }
            let repository = pin
                .pr_url_prefix
                .strip_prefix("https://github.com/")
                .and_then(|repo| repo.strip_suffix("/pull/"));
            if let Some(repository) = repository {
                entries.push(json!({"project":project,"repository":repository}));
            }
        }
        Ok((200, json!({"projects":entries})))
    }

    pub(crate) fn admin_projects(&self) -> Response {
        let db = self.db()?;
        let mut query =
            db.prepare("SELECT project,entry FROM factory_enrollment ORDER BY project")?;
        let entries = query
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .map(|r| {
                let (id, entry) = r?;
                let entry = serde_json::from_str(&entry).map_err(|_| DOWN)?;
                Ok(row(&id, &entry, self.projects.get(&id)))
            })
            .collect::<ResultOf<Vec<_>>>()?;
        let mut refs = connections()
            .and_then(|doc| {
                doc.as_object().map(|obj| {
                    obj.keys()
                        .filter(|key| worker_slug(key))
                        .take(64)
                        .cloned()
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default();
        let github_app = self.github_slug(&db)?;
        refs.retain(|c| c != super::github_app::CONNECTION);
        if github_app.is_some() {
            refs.push(super::github_app::CONNECTION.into());
        }
        Ok((
            200,
            json!({"projects":entries,"connections":refs,"github_app":github_app,"test_policies":test_policies().into_keys().collect::<Vec<_>>()}),
        ))
    }

    pub(crate) fn register(&self, actor: &str, mut input: Registration) -> Response {
        input.test_policy = match &input.custom_test_policy {
            Some(policy) if input.test_policy.is_empty() => policy.digest()?,
            Some(_) => return Err(Fault(400, "Choose one test policy")),
            None => test_policies()
                .remove(&input.test_policy)
                .ok_or(Fault(400, "Select or define a test policy"))?,
        };
        self.register_with(actor, input, |binding| self.verify_connection(binding))
    }

    fn register_with(
        &self,
        actor: &str,
        input: Registration,
        verify: impl FnOnce(&Binding) -> ResultOf<(u64, String)>,
    ) -> Response {
        let mut binding = Binding {
            repository: input.repository,
            repository_id: 0,
            branch: input.branch,
            connection: input.connection,
            test_policy: input.test_policy,
        };
        let project = input.project;
        if !worker_slug(&project) || !binding.valid() {
            return Err(Fault(
                400,
                "Invalid project, repository, branch, connection or test policy",
            ));
        }
        if self
            .projects
            .get(&project)
            .is_some_and(|p| p.binding.is_none())
            || stored(&*self.db()?, &project)?.is_some()
        {
            return Err(Fault(409, "Project ID already exists"));
        }
        let (id, sha) = verify(&binding)?;
        binding.repository_id = id;
        let mut db = self.db()?;
        let tx = db.transaction()?;
        if stored(&tx, &project)?.is_some() {
            return Err(Fault(409, "Project ID already exists"));
        }
        if tx.query_row("SELECT count(*) FROM factory_enrollment", [], |r| {
            r.get::<_, i64>(0)
        })? >= MAX_PROJECTS
        {
            return Err(Fault(409, "Factory project registry is full"));
        }
        let e = Enrollment {
            binding,
            base_sha: sha,
            grants: BTreeMap::new(),
            revision: 1,
            enabled: false,
            verified_at: util::now_i(),
            test_spec: input.custom_test_policy,
        };
        save(&tx, &project, actor, &e)?;
        tx.commit()?;
        Ok((201, row(&project, &e, self.projects.get(&project))))
    }

    pub(crate) fn enroll(
        &self,
        project: &str,
        actor: &str,
        change: Change,
        grants: BTreeMap<String, String>,
    ) -> Response {
        self.enroll_with(project, actor, change, grants, |binding| {
            self.verify_connection(binding)
        })
    }

    fn enroll_with(
        &self,
        project: &str,
        actor: &str,
        change: Change,
        grants: BTreeMap<String, String>,
        verify: impl FnOnce(&Binding) -> ResultOf<(u64, String)>,
    ) -> Response {
        let mut e = stored(&*self.db()?, project)?.ok_or(MISSING)?;
        if change.revision != e.revision {
            return Err(STALE);
        }
        let pin = self.projects.get(project);
        if change.enabled {
            let pin = pin
                .filter(|p| p.binding.as_ref() == Some(&e.binding))
                .ok_or(Fault(409, "Matching trusted worker configuration required"))?;
            let verify_needed = !e.enabled
                || !matched(&e, pin)
                || grants
                    .iter()
                    .any(|(email, id)| e.grants.get(email) != Some(id));
            if verify_needed {
                let (_, sha) = verify(&e.binding)?;
                if sha != pin.revision {
                    return Err(Fault(
                        422,
                        "Pinned worker branch revision does not match GitHub",
                    ));
                }
                let token = self.github_token(&e.binding)?;
                let ready = super::worker::preflight(pin, project, &e.binding, token.as_deref());
                if let Some(token) = token {
                    super::github_app::revoke(&token);
                }
                if !ready {
                    return Err(Fault(
                        422,
                        "Worker or publisher readiness could not be verified",
                    ));
                }
                e.base_sha = sha;
                e.verified_at = util::now_i();
            }
        }
        let mut db = self.db()?;
        let tx = db.transaction()?;
        if stored(&tx, project)?.is_none_or(|e| e.revision != change.revision) {
            return Err(STALE);
        }
        e.enabled = change.enabled;
        e.grants = grants;
        e.revision = e.revision.checked_add(1).ok_or(DOWN)?;
        save(&tx, project, actor, &e)?;
        tx.commit()?;
        Ok((200, row(project, &e, pin)))
    }
}

fn save(db: &Connection, project: &str, actor: &str, e: &Enrollment) -> ResultOf<()> {
    db.execute("INSERT INTO factory_enrollment(project,entry,actor,updated_at) VALUES(?1,?2,?3,?4)
        ON CONFLICT(project) DO UPDATE SET entry=excluded.entry,actor=excluded.actor,updated_at=excluded.updated_at",
        params![project,serde_json::to_string(e).map_err(|_| DOWN)?,actor,util::now_i()])?;
    Ok(())
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;

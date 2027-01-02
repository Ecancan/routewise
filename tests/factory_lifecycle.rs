//! Real loopback HTTP + server process fixture. The worker is synthetic, not Podman or a publisher.
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const JOBS: &str = "/api/factory/jobs";
const REV: &str = "0123456789abcdef0123456789abcdef01234567";
const PR: &str = "https://github.com/fixture/sample/pull/12";
const COMMIT: &str = "1123456789abcdef0123456789abcdef01234567";
// These debug servers perform real password hashing. Serialize scenarios to keep
// concurrent bootstrap off the clock of the worker lifecycle assertions.
static FIXTURE_SCENARIO: Mutex<()> = Mutex::new(());

struct Server(Child, String);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Server {
    fn boot(dir: &Path, enabled: bool) -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_routewise"));
        cmd.args(["serve", "--port", &port.to_string()])
            .env_clear()
            .env("HOME", dir)
            .env("HERMES_HOME", dir)
            .env("ROUTEWISE_VAR_DIR", dir)
            .env("ROUTEWISE_ROOT", env!("CARGO_MANIFEST_DIR"))
            .env("PATH", "/usr/bin:/bin")
            .env("ROUTEWISE_DASHBOARD_EMAIL", "alice@example.test")
            .env("ROUTEWISE_DASHBOARD_PASSWORD", "fixture-initial-Alice")
            .env("FACTORY_FIXTURE_PRIVATE", "not-for-the-worker")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if enabled {
            cmd.env("ROUTEWISE_FACTORY_PROJECTS", dir.join("projects.json"));
            if dir.join("factory-credentials.json").exists() {
                cmd.env(
                    "ROUTEWISE_FACTORY_CREDENTIALS",
                    dir.join("factory-credentials.json"),
                );
            }
        }
        let server = Self(cmd.spawn().unwrap(), format!("http://127.0.0.1:{port}"));
        until(|| ureq::get(&format!("{}/health", server.1)).call().is_ok());
        server
    }
    fn req(
        &self,
        method: &str,
        path: &str,
        cookie: &str,
        key: &str,
        body: Option<Value>,
    ) -> (u16, Value, String) {
        let auth = method == "POST"
            && (matches!(path, "/api/session" | "/api/account/password")
                || path.starts_with("/api/users"));
        let mut req = ureq::request(method, &format!("{}{path}", self.1))
            .timeout(Duration::from_secs(if auth { 45 } else { 10 }));
        if cookie.starts_with("Bearer ") {
            req = req.set("Authorization", cookie);
        } else if !cookie.is_empty() {
            req = req.set("Cookie", cookie);
        }
        if method == "PUT" && !key.is_empty() {
            req = req.set("Origin", if key == "same" { &self.1 } else { key });
        } else if !key.is_empty() {
            req = req.set("Idempotency-Key", key);
        }
        if body.is_some() {
            req = req.set("Content-Type", "application/json");
        }
        let resp = match body.map_or_else(
            || req.clone().call(),
            |body| req.clone().send_string(&body.to_string()),
        ) {
            Ok(resp) | Err(ureq::Error::Status(_, resp)) => resp,
            Err(e) => panic!("fixture HTTP error {e}"),
        };
        let status = resp.status();
        let cookie = resp
            .header("Set-Cookie")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body =
            serde_json::from_str(&resp.into_string().unwrap_or_default()).unwrap_or(Value::Null);
        (status, body, cookie)
    }
    fn login(&self, who: &str, password: &str) -> String {
        let (status, _, cookie) = self.req(
            "POST",
            "/api/session",
            "",
            "",
            Some(json!({"email": format!("{who}@example.test"), "password": password})),
        );
        assert_eq!(status, 200);
        assert!(cookie.starts_with("rw_session="));
        cookie
    }
    fn start(&self, owner: &str, key: &str, task: &str) -> (u16, Value) {
        let (code, view, _) = self.req(
            "POST",
            JOBS,
            owner,
            key,
            Some(json!({"project":"sample", "task":task})),
        );
        (code, view)
    }
    fn settled(&self, owner: &str, url: &str, state: &str) -> Value {
        let mut view = Value::Null;
        until(|| {
            let (status, response, _) = self.req("GET", url, owner, "", None);
            assert_eq!(status, 200);
            view = response;
            view["state"] == state
        });
        assert!(view.get("task").is_none() && view.get("stderr").is_none());
        assert!(!view.to_string().contains("private-fixture-diagnostic"));
        view
    }
}
fn until(mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(12);
    while !f() {
        assert!(Instant::now() < end, "fixture deadline exceeded");
        thread::sleep(Duration::from_millis(20));
    }
}
fn setup(timeout: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    fs::write(path.join("routewise-token"), "fixture-only-token\n").unwrap();
    let worker = path.join("worker");
    fs::write(&worker, r#"#!/bin/sh
set -eu
[ "$#" -eq 0 ]
[ -z "${FACTORY_FIXTURE_PRIVATE-}" ]
IFS= read -r request
marker="${0%/*}/invocations"
printf '%s\n' "$request" >> "$marker"
printf '%s\n' private-fixture-diagnostic >&2
case "$request" in
  *'"task":"hang"'*) (sleep 60) & wait ;;
  *'"task":"crash"'*) (sleep 7) & wait ;;
  *'"task":"pipe"'*) (sleep 7) & exit 0 ;;
  *'"task":"overflow"'*) /bin/dd if=/dev/zero bs=32768 count=1 ;;
  *'"task":"publish-crash"'*'"stage":"publish"'*) (sleep 60) & wait ;;
  *'"stage":"publish"'*'"task":"unknown"'*|*'"task":"unknown"'*'"stage":"publish"'*) exit 7 ;;
  *'"task":"foreign-pr"'*'"stage":"publish"'*) printf '{"outcome":"published","pr_url":"https://github.com/fixture/other/pull/12","commit_sha":"1123456789abcdef0123456789abcdef01234567"}\n' ;;
  *'"stage":"publish"'*) printf '{"outcome":"published","pr_url":"https://github.com/fixture/sample/pull/12","commit_sha":"1123456789abcdef0123456789abcdef01234567"}\n' ;;
  *'"task":"always-fail"'*|*'"task":"fix"'*'"attempt":1'*|*'"attempt":1'*'"task":"fix"'*) printf '{"outcome":"retryable_test_failure"}\n' ;;
  *) printf '{"outcome":"ready"}\n' ;;
esac
"#).unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(path.join("projects.json"), json!({"sample":{"worker":worker,"revision":REV,"timeout_seconds":timeout,"max_fix_attempts":1,"pr_url_prefix":"https://github.com/fixture/sample/pull/"}}).to_string()).unwrap();
    dir
}
fn ready_alice(server: &Server) -> String {
    let cookie = server.login("alice", "fixture-initial-Alice");
    assert_eq!(server.req("POST", "/api/account/password", &cookie, "", Some(json!({"current_password":"fixture-initial-Alice","new_password":"fixture-updated-Alice"}))).0, 200);
    server.login("alice", "fixture-updated-Alice")
}

#[test]
fn registered_projects_isolate_bearer_admission_and_panel_revocation() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = setup(10);
    let path = tmp.path();
    let registry_path = path.join("projects.json");
    let mut registry: Value = serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let repos = [("first", "fixture/sample", "first-app", 12), ("second", "other/fixture", "second-app", 34)];
    for (project, repo, connection, id) in repos {
        let mut pin = registry["sample"].clone();
        pin["pr_url_prefix"] = json!(format!("https://github.com/{repo}/pull/"));
        pin["enrollment"] = json!({"repository":repo,"repository_id":id,"connection":connection,
            "branch":"main","test_policy":"a".repeat(64)});
        registry[project] = pin;
    }
    registry.as_object_mut().unwrap().remove("sample");
    fs::write(&registry_path, registry.to_string()).unwrap();
    let auth = path.join("factory-credentials.json");
    let token = format!("rw_factory_{}", "e".repeat(64));
    fs::write(&auth, "{}").unwrap();
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();
    let server = Server::boot(path, true);
    let alice = ready_alice(&server);
    let projects = "/api/factory/projects";
    let admin = "/api/factory/project-registry";
    assert_eq!(server.req("GET", projects, &alice, "", None).1, json!({"projects":[]}));
    let accounts: Value = serde_json::from_slice(&fs::read(path.join("dashboard-users.json")).unwrap()).unwrap();
    let owner = accounts["users"]["alice@example.test"]["factory_owner_id"].as_str().unwrap();
    fs::write(&auth, json!({hex_digest(&token):owner}).to_string()).unwrap();
    let bearer = format!("Bearer {token}");
    assert_eq!(server.req("GET", admin, &bearer, "", None).0, 401);
    assert_eq!(server.req("GET", projects, "", "", None).0, 401);
    // Seed the already-GitHub-verified rows through test-only storage setup. No
    // fixture transport or origin override exists in the production verifier.
    let db = rusqlite::Connection::open(path.join("factory-pilot/jobs.sqlite3")).unwrap();
    for (project, _, _, _) in repos {
        let entry = json!({"binding":registry[project]["enrollment"],"base_sha":REV,
            "grants":{"alice@example.test":owner},"revision":1,"enabled":true,"verified_at":1});
        db.execute("INSERT INTO factory_enrollment VALUES(?1,?2,'fixture',1)", [project, &entry.to_string()]).unwrap();
    }
    let get = server.req("GET", admin, &alice, "", None).1;
    assert_eq!(get["projects"].as_array().unwrap().len(), 2);
    assert!(!get.to_string().contains(&token));
    let submit = |project: &str, key: &str, body: Option<Value>| {
        server.req("POST", JOBS, &bearer, key, body.or_else(|| Some(json!({"project":project,"task":"ok"}))))
    };
    for (project, repo, _, _) in repos {
        let p = format!("{admin}/{project}");
        let preserve = json!({"revision":1,"enabled":true,"accounts":["alice@example.test"]});
        assert_eq!(server.req("PUT", &p, &alice, "https://foreign.example", Some(preserve.clone())).0, 403);
        assert_eq!(server.req("PUT", &p, &alice, "same", Some(preserve)).0, 200);
        assert_eq!(submit(project, "unsafe", Some(json!({"project":project,"task":"ok","branch":"other"}))).0, 400);
        let (code, accepted, _) = submit(project, project, None);
        assert_eq!(code, 202, "{accepted}");
        assert_eq!(accepted["repository"], repo);
        assert_eq!(accepted["branch"], "main");
        assert_eq!(accepted["revision"], REV);
        assert!(accepted.get("connection").is_none());
        assert_eq!(submit(project, project, None).0, 200);
        let state = if project == "first" { "succeeded" } else { "publication_unknown" };
        let complete = server.settled(&bearer, &url(&accepted), state);
        if project == "first" { assert_eq!(complete["pr_url"], PR); }
        else { assert!(complete.get("pr_url").is_none()); }
        assert_eq!(server.req("PUT", &p, &alice, "same", Some(json!({"revision":2,"enabled":true,"accounts":[]}))).0, 200);
        assert_eq!(submit(project, "revoked", None).0, 404);
    }
    assert_eq!(server.req("GET", projects, &bearer, "", None).1, json!({"projects":[]}));
}

fn hex_digest(value: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
#[test]
fn project_policy_is_admin_only_checked_and_durable() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    let dir = setup(10);
    let server = Server::boot(dir.path(), true);
    let alice = ready_alice(&server);
    let policies = "/api/factory/policies";
    let endpoint = format!("{policies}/sample");
    let mode = |name, checks, revision| json!({"merge_mode": name, "required_checks": checks, "revision": revision});
    let auto = mode("after_tests", vec!["ci"], 0);
    assert_eq!(server.req("GET", policies, "", "", None).0, 401);
    assert_eq!(
        server
            .req(
                "PUT",
                &endpoint,
                "Bearer rw_factory_fixture",
                "same",
                Some(auto.clone())
            )
            .0,
        401
    );
    assert_eq!(
        server.req("GET", policies, &alice, "", None).1,
        json!({"policies":[{"project":"sample","merge_mode":"manual","required_checks":[],"revision":0}]})
    );
    assert_eq!(
        server
            .req("PUT", &endpoint, &alice, "", Some(auto.clone()))
            .0,
        403
    );
    assert_eq!(
        server
            .req(
                "PUT",
                &endpoint,
                &alice,
                "http://example.test",
                Some(auto.clone())
            )
            .0,
        403
    );
    assert_eq!(
        server
            .req(
                "PUT",
                &endpoint,
                &alice,
                "same",
                Some(mode("after_tests", vec![], 0))
            )
            .0,
        400
    );
    assert_eq!(
        server
            .req(
                "PUT",
                &format!("{policies}/other"),
                &alice,
                "same",
                Some(auto.clone())
            )
            .0,
        404
    );
    let (status, saved, _) = server.req("PUT", &endpoint, &alice, "same", Some(auto.clone()));
    assert_eq!(status, 200);
    assert_eq!(
        saved,
        json!({"project":"sample","merge_mode":"after_tests","required_checks":["ci"],"revision":1})
    );
    assert_eq!(
        server.req("PUT", &endpoint, &alice, "same", Some(auto)).0,
        409
    );
    drop(server);
    let server = Server::boot(dir.path(), true);
    let alice = server.login("alice", "fixture-updated-Alice");
    assert_eq!(
        server.req("GET", policies, &alice, "", None).1,
        json!({"policies":[saved]})
    );
    assert_eq!(
        server
            .req(
                "PUT",
                &endpoint,
                &alice,
                "same",
                Some(mode("manual", vec![], 1))
            )
            .1["revision"],
        2
    );
}

#[test]
fn role_policy_persists_and_controls_worker_order() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    let dir = setup(10);
    let path = dir.path();
    let file = path.join("projects.json");
    let mut registry: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    registry["sample"]["role_targets"] = json!({
        "preferred":{"adapter":"free-v1","model":"fixture/preferred","billing":"free","roles":["edit"]},
        "reserve":{"adapter":"free-v1","model":"fixture/reserve","billing":"free","roles":["plan","edit","fix","review"]}
    });
    fs::write(&file, registry.to_string()).unwrap();
    fs::write(path.join("worker"), r#"#!/bin/sh
set -eu
IFS= read -r request
printf '%s\n' "$request" >> "${0%/*}/invocations"
case "$request" in
  *'"stage":"publish"'*) printf '{"outcome":"published","pr_url":"https://github.com/fixture/sample/pull/12","commit_sha":"1123456789abcdef0123456789abcdef01234567"}\n' ;;
  *'"task":"Revoke running edit"'*) sleep 8 ;;
  *'"role":"plan"'*) printf '{"outcome":"planned","checkpoint":"0123456789abcdef0123456789abcdef01234567","evidence":{"actual_model":"fixture/reserve","billing":"free","receipt":"plan"}}\n' ;;
  *'"role":"edit"'*'"id":"reserve"'*) printf '{"outcome":"retryable_test_failure","checkpoint":"2123456789abcdef0123456789abcdef01234567","evidence":{"actual_model":"fixture/reserve","billing":"free","receipt":"edit"}}\n' ;;
  *'"role":"fix"'*'"checkpoint":"2123456789abcdef0123456789abcdef01234567"'*) printf '{"outcome":"ready","checkpoint":"1123456789abcdef0123456789abcdef01234567","evidence":{"actual_model":"fixture/reserve","billing":"free","receipt":"fix"}}\n' ;;
  *'"role":"review"'*'"checkpoint":"1123456789abcdef0123456789abcdef01234567"'*) printf '{"outcome":"reviewed","checkpoint":"1123456789abcdef0123456789abcdef01234567","evidence":{"actual_model":"fixture/reserve","billing":"free","receipt":"review"}}\n' ;;
  *'"id":"preferred"'*) printf '{"outcome":"not_started","reason":"quota"}\n' ;;
  *) exit 2 ;;
esac
"#).unwrap();
    let server = Server::boot(path, true);
    let alice = ready_alice(&server);
    let endpoint = "/api/factory/policies/sample";
    let mut update = json!({"merge_mode":"manual","required_checks":[],"revision":0,
        "roles":{"plan":["reserve"],"edit":["preferred","reserve"],"fix":["reserve"],"review":["reserve"]},"max_target_attempts":2});
    assert_eq!(
        server.start(&alice, "before-policy", "Ordinary fixture").0,
        409
    );
    update["roles"]["plan"] = json!(["preferred"]);
    assert_eq!(
        server
            .req("PUT", endpoint, &alice, "same", Some(update.clone()))
            .0,
        400
    );
    update["roles"]["plan"] = json!(["reserve"]);
    let (code, saved, _) = server.req("PUT", endpoint, &alice, "same", Some(update.clone()));
    assert_eq!(code, 200);
    assert_eq!(saved["roles"], update["roles"]);
    assert_eq!(
        server.req("PUT", endpoint, &alice, "same", Some(update)).0,
        409
    );
    drop(server);
    let server = Server::boot(path, true);
    let alice = server.login("alice", "fixture-updated-Alice");
    assert_eq!(
        server
            .req("GET", "/api/factory/policies", &alice, "", None)
            .1["policies"][0],
        saved
    );
    let (code, admitted) = server.start(&alice, "role-run", "Ordinary fixture");
    assert_eq!(code, 202);
    let result = server.settled(&alice, &url(&admitted), "succeeded");
    assert_eq!(result["role_policy_revision"], 1);
    assert_eq!(result["role_attempts"][1]["reason"], "quota");
    assert_eq!(
        result["role_attempts"][2]["evidence"]["actual_model"],
        "fixture/reserve"
    );
    let calls = invocations(path);
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[0]["role"], "plan");
    assert_eq!(calls[1]["target"]["id"], "preferred");
    assert_eq!(calls[2]["target"]["id"], "reserve");
    assert_eq!(calls[3]["role"], "fix");
    assert_eq!(
        calls[3]["checkpoint"],
        "2123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(calls[4]["role"], "review");
    assert_eq!(calls[5]["checkpoint"], COMMIT);
    let (_, admitted) = server.start(&alice, "role-revoke", "Revoke running edit");
    until(|| invocations(path).len() == 7);
    let replacement = json!({"merge_mode":"manual","required_checks":[],"revision":1,
        "roles":{"plan":[],"edit":["preferred"],"fix":[],"review":[]},"max_target_attempts":2});
    assert_eq!(
        server
            .req("PUT", endpoint, &alice, "same", Some(replacement))
            .0,
        200
    );
    let result = server.settled(&alice, &url(&admitted), "interrupted");
    assert_eq!(result["role_reason"], "policy_revoked");
    assert_eq!(result["quarantined"], true);
    assert_eq!(invocations(path).len(), 7);
}

fn url(job: &Value) -> String {
    format!("{JOBS}/{}", job["id"].as_str().unwrap())
}

#[test]
fn merge_gate_does_not_replay_and_policy_is_live() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    use std::os::fd::AsRawFd;
    let dir = setup(20);
    let path = dir.path();
    let adapter = path.join("adapter");
    let log = path.join("merge-log");
    fs::write(&adapter, r#"#!/bin/sh
set -eu
[ "$#" -eq 0 ]
[ -z "${FACTORY_FIXTURE_PRIVATE-}" ]
IFS= read -r request
here=${0%/*}
printf '%s\n' "$request" >> "$here/merge-log"
case "$request" in
  *'"stage":"reconcile"'*) printf '{"outcome":"merged","merge_sha":"3333333333333333333333333333333333333333"}' ;;
  *'"stage":"merge"'*) touch "$here/merge-dispatched"; sleep 2; exit 7 ;;
  *'"stage":"ready"'*) touch "$here/ready"; printf '{"outcome":"written"}' ;;
  *)
    if [ ! -f "$here/ready" ]; then printf '{"outcome":"ready_required"}';
    elif [ -f "$here/checks-passed" ]; then printf '{"outcome":"eligible"}';
    else printf '{"outcome":"pending","reason":"checks_pending"}'; fi ;;
esac
"#).unwrap();
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    let registry = path.join("projects.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    doc["sample"]["merge"] = json!({"adapter":adapter,"base":"main","credential_file":path.join("unused"),"check_apps":{"ci":77},"wait_seconds":120});
    fs::write(registry, doc.to_string()).unwrap();
    let server = Server::boot(path, true);
    let alice = ready_alice(&server);
    let set = |server: &Server, cookie: &str, mode, revision| {
        let checks = if mode == "manual" {
            json!([])
        } else {
            json!(["ci"])
        };
        assert_eq!(
            server
                .req(
                    "PUT",
                    "/api/factory/policies/sample",
                    cookie,
                    "same",
                    Some(json!({"merge_mode":mode,"revision":revision,"required_checks":checks}))
                )
                .0,
            200
        );
    };
    let (code, manual) = server.start(&alice, "manual-before-enable", "ok");
    assert_eq!(code, 202);
    set(&server, &alice, "after_tests", 0);
    let manual = server.settled(&alice, &url(&manual), "succeeded");
    assert_eq!(manual["merge_status"], "manual");
    assert_eq!(manual["pr_url"], PR);
    assert!(!log.exists());

    let (_, failed) = server.start(&alice, "fail-before-publish", "always-fail");
    assert!(server
        .settled(&alice, &url(&failed), "failed")
        .get("pr_url")
        .is_none());
    assert!(!log.exists());

    let (_, pending) = server.start(&alice, "disable-pending", "fix");
    until(|| path.join("ready").exists());
    set(&server, &alice, "manual", 1);
    set(&server, &alice, "after_tests", 2);
    fs::write(path.join("checks-passed"), "yes").unwrap();
    let blocked = server.settled(&alice, &url(&pending), "succeeded");
    assert_eq!(blocked["merge_reason"], "policy_changed");
    assert_eq!(blocked["pr_url"], PR);
    assert!(!path.join("merge-dispatched").exists());
    fs::remove_file(path.join("ready")).unwrap();

    let (_, merging) = server.start(&alice, "merge-unknown", "fix");
    until(|| path.join("merge-dispatched").exists());
    drop(server);
    let lease = fs::File::open(path.join("factory-pilot/merge-write.lock")).unwrap();
    // SAFETY: lease owns a live fd and this probes only the fixture lock.
    assert_ne!(
        unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert_eq!(
        std::io::Error::last_os_error().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let server = Server::boot(path, true);
    let alice = server.login("alice", "fixture-updated-Alice");
    let result = server.settled(&alice, &url(&merging), "succeeded");
    assert_eq!(result["merge_status"], "merged");
    assert_eq!(
        result["merge_sha"],
        "3333333333333333333333333333333333333333"
    );
    assert_eq!(result["commit_sha"], COMMIT);
    let requests: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let writes: Vec<_> = requests.iter().filter(|r| r["stage"] == "merge").collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["job_id"], merging["id"]);
    assert_eq!(writes[0]["head_sha"], COMMIT);
    assert_eq!(writes[0]["base_sha"], REV);
    assert!(requests.iter().any(|r| r["stage"] == "reconcile"));
}
fn invocations(path: &Path) -> Vec<Value> {
    fs::read_to_string(path.join("invocations"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[test]
fn opt_in_auth_owner_duplicate_retry_and_restart() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    let dir = setup(8);
    let path = dir.path();
    let disabled = Server::boot(path, false);
    let alice = ready_alice(&disabled);
    assert_eq!(disabled.start(&alice, "one", "fix").0, 404);
    drop(disabled);
    assert!(!path.join("factory-pilot").exists());
    let server = Server::boot(path, true);
    let alice = server.login("alice", "fixture-updated-Alice");
    assert_eq!(server.start("", "one", "fix").0, 401);
    let config = path.join("projects.json");
    let mut edited: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    edited["sample"]["revision"] = json!("fedcba9876543210fedcba9876543210fedcba98");
    fs::write(config, edited.to_string()).unwrap();
    assert_eq!(server.start(&alice, "", "fix").0, 400);
    assert_eq!(
        server
            .req(
                "POST",
                JOBS,
                &alice,
                "one",
                Some(json!({"project":"sample","task":"fix","repo":"https://fixture.invalid"}))
            )
            .0,
        400
    );
    let (code, job) = server.start(&alice, "one", "fix");
    assert_eq!(code, 202);
    let url = url(&job);
    assert_eq!(server.start(&alice, "one", "other").0, 409);
    assert_eq!(server.start(&alice, "one", "fix").1["id"], job["id"]);
    let done = server.settled(&alice, &url, "succeeded");
    assert_eq!(done["attempt"], 2);
    assert_eq!(done["pr_url"], PR);
    assert_eq!(done["commit_sha"], COMMIT);
    assert_eq!(done["revision"], REV);
    let requests = invocations(path);
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests
            .iter()
            .map(|r| (r["stage"].as_str().unwrap(), r["attempt"].as_u64().unwrap()))
            .collect::<Vec<_>>(),
        [("work", 1), ("work", 2), ("publish", 2)]
    );
    assert!(requests
        .iter()
        .all(|r| r["job_id"] == job["id"] && r["version"] == 1 && r["revision"] == REV));
    drop(server);
    let server = Server::boot(path, true);
    let alice = server.login("alice", "fixture-updated-Alice");
    assert_eq!(server.start(&alice, "one", "fix").1["id"], job["id"]);
    assert_eq!(invocations(path).len(), 3);
    let users_file = path.join("dashboard-users.json");
    let mut users: Value = serde_json::from_slice(&fs::read(&users_file).unwrap()).unwrap();
    users["users"]["bob@example.test"] = users["users"]["alice@example.test"].clone();
    users["users"]["bob@example.test"]
        .as_object_mut()
        .unwrap()
        .remove("factory_owner_id");
    fs::write(users_file, users.to_string()).unwrap();
    let bob = server.login("bob", "fixture-updated-Alice");
    assert_eq!(server.req("GET", &url, &bob, "", None).0, 404);
    assert_eq!(
        server
            .req("POST", &format!("{url}/cancel"), &bob, "", None)
            .0,
        404
    );
    let (code, exhausted) = server.start(&bob, "one", "always-fail");
    assert_eq!(code, 202);
    let exhausted_url = format!("{JOBS}/{}", exhausted["id"].as_str().unwrap());
    assert_eq!(server.settled(&bob, &exhausted_url, "failed")["attempt"], 2);
    assert_eq!(exhausted["revision"], edited["sample"]["revision"]);
    assert_eq!(invocations(path).len(), 5);
}

#[test]
fn interruption_paths_do_not_replay_or_publish() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    for (task, expected) in [
        ("hang", "cancelled"),
        ("pipe", "timed_out"),
        ("overflow", "interrupted"),
        ("unknown", "publication_unknown"),
        ("foreign-pr", "publication_unknown"),
        ("crash", "interrupted"),
        ("publish-crash", "publication_unknown"),
    ] {
        let dir = setup(if matches!(task, "hang" | "publish-crash") {
            60
        } else {
            2
        });
        let path = dir.path();
        let mut server = Server::boot(path, true);
        let mut alice = ready_alice(&server);
        let input = task;
        let (code, job) = server.start(&alice, "one", input);
        assert_eq!(code, 202);
        let url = url(&job);
        until(|| !invocations(path).is_empty());
        if task == "hang" {
            let contender = Server::boot(path, true);
            let other_session = contender.login("alice", "fixture-updated-Alice");
            assert_eq!(contender.start(&other_session, "contender", "fix").0, 503);
            assert_eq!(server.start(&alice, "two", "fix").0, 409);
            assert_eq!(
                server
                    .req("POST", &format!("{url}/cancel"), &alice, "", None)
                    .0,
                202
            );
        }
        if task == "publish-crash" {
            until(|| invocations(path).len() == 2);
            assert_eq!(
                server
                    .req("POST", &format!("{url}/cancel"), &alice, "", None)
                    .0,
                409
            );
        }
        if matches!(task, "crash" | "publish-crash") {
            server.0.kill().unwrap();
            server.0.wait().unwrap();
            drop(server);
            server = Server::boot(path, true);
            alice = server.login("alice", "fixture-updated-Alice");
        }
        server.settled(&alice, &url, expected);
        assert_eq!(server.start(&alice, "one", input).1["id"], job["id"]);
        assert_eq!(server.start(&alice, "new", "fix").0, 503);
        assert_eq!(
            invocations(path).len(),
            if matches!(task, "unknown" | "publish-crash" | "foreign-pr") {
                2
            } else {
                1
            }
        );
    }
}

#[test]
fn hermes_bearer_is_scoped_to_job_routes_and_bound_to_account() {
    let _scenario = FIXTURE_SCENARIO.lock().unwrap_or_else(|e| e.into_inner());
    use sha2::{Digest, Sha256};
    let dir = setup(10);
    let path = dir.path();
    let server = Server::boot(path, true);
    let alice = ready_alice(&server);
    assert_eq!(
        server
            .req(
                "GET",
                &format!("{JOBS}/{}", "a".repeat(32)),
                &alice,
                "",
                None
            )
            .0,
        404
    );
    let account_file = path.join("dashboard-users.json");
    let mut users: Value = serde_json::from_slice(&fs::read(&account_file).unwrap()).unwrap();
    let alice_id = users["users"]["alice@example.test"]["factory_owner_id"].clone();
    let bob_id = "b".repeat(32);
    users["users"]["bob@example.test"] = users["users"]["alice@example.test"].clone();
    users["users"]["bob@example.test"]["factory_owner_id"] = json!(bob_id);
    fs::write(&account_file, users.to_string()).unwrap();
    let token = format!("rw_factory_{}", "a".repeat(64));
    let other = format!("rw_factory_{}", "b".repeat(64));
    let credentials = path.join("factory-credentials.json");
    fs::write(
        &credentials,
        json!({
            format!("{:x}", Sha256::digest(token.as_bytes())): alice_id,
            format!("{:x}", Sha256::digest(other.as_bytes())): bob_id,
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600)).unwrap();
    drop(server);
    let server = Server::boot(path, true);
    let auth = format!("Bearer {token}");
    assert_eq!(server.req("GET", "/v1/models", &auth, "", None).0, 401);
    assert_eq!(
        server.start("Bearer fixture-only-token", "one", "fix").0,
        401
    );
    let (code, job) = server.start(&auth, "one", "fix");
    assert_eq!(code, 202);
    let url = url(&job);
    assert_eq!(
        server
            .req("GET", &url, &format!("Bearer {other}"), "", None)
            .0,
        404
    );
    assert_eq!(
        server
            .req(
                "POST",
                &format!("{url}/cancel"),
                &format!("Bearer {other}"),
                "",
                None
            )
            .0,
        404
    );
    let result = server.settled(&auth, &url, "succeeded");
    assert_eq!(result["commit_sha"], COMMIT);
    let alice = server.login("alice", "fixture-updated-Alice");
    assert_eq!(server.req("GET", &url, &alice, "", None).1, result);
    users["users"]["alice@example.test"]["factory_owner_id"] = json!("c".repeat(32));
    fs::write(&account_file, users.to_string()).unwrap();
    assert_eq!(server.req("GET", &url, &auth, "", None).0, 401);
}

use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

const REPOS: [(&str, &str, &str, u64); 2] = [
    ("first", "fixtures/First", "first-app", 11),
    ("second", "example/Second", "second-app", 22),
];
const SHA: &str = "4444444444444444444444444444444444444444";

fn registration(project: &str, repository: &str, connection: &str) -> Registration {
    serde_json::from_value(
        json!({"project":project,"repository":repository,"branch":"main",
        "connection":connection,"test_policy":"a".repeat(64)}),
    )
    .unwrap()
}

fn mock_github(binding: &Binding, repo: &str, id: u64) -> ResultOf<(u64, String)> {
    verify_with(binding, |path| {
        Ok(match path {
            "/installation/repositories?per_page=2" => json!({"total_count":1,"repositories":[
            {"id":id,"full_name":repo,"archived":false,"disabled":false}]}),
            p if p == format!("/repos/{repo}/branches/main") => {
                json!({"name":"main","commit":{"sha":SHA}})
            }
            p if p == format!("/repos/{repo}/pulls?per_page=1") => json!([]),
            _ => panic!("unexpected verifier path"),
        })
    })
}

#[test]
fn separate_verified_repositories_persist_and_revoke_grants() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("factory");
    let worker = tmp.path().join("worker");
    fs::write(&worker, "#!/bin/sh\nIFS= read -r request\ncase \"$request\" in\n*'\"stage\":\"preflight\"'*) printf '%s\\n' '{\"outcome\":\"preflight_ready\"}' ;;\n*) printf '%s\\n' '{\"outcome\":\"failed\"}' ;;\nesac\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    let projects = REPOS
        .into_iter()
        .map(|(slug, repo, connection, id)| {
            let binding = Binding {
                repository: repo.into(),
                repository_id: id,
                branch: "main".into(),
                connection: connection.into(),
                test_policy: "a".repeat(64),
            };
            (
                slug.to_owned(),
                Project {
                    worker: worker.clone(),
                    revision: SHA.into(),
                    pr_url_prefix: format!("https://github.com/{repo}/pull/"),
                    timeout: 5,
                    max_fixes: 0,
                    merge: None,
                    role_targets: None,
                    binding: Some(binding),
                },
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let engine = Engine::open(projects.clone(), &dir).ok().unwrap();
    for (idx, (slug, repo, connection, id)) in REPOS.into_iter().enumerate() {
        let github = |binding: &Binding| mock_github(binding, repo, id);
        assert_eq!(
            engine
                .register_with("admin", registration(slug, repo, connection), github)
                .ok()
                .unwrap()
                .0,
            201
        );
        assert_eq!(
            engine
                .discover_projects(&format!("owner{idx}"))
                .ok()
                .unwrap()
                .1["projects"],
            json!([])
        );
        let change = Change {
            revision: 1,
            enabled: true,
            accounts: vec![],
        };
        let grants = BTreeMap::from([(format!("account{idx}"), format!("owner{idx}"))]);
        assert_eq!(
            engine
                .enroll_with(slug, "admin", change, grants, github)
                .ok()
                .unwrap()
                .0,
            200
        );
    }
    drop(engine);
    let engine = Engine::open(projects, &dir).ok().unwrap();
    assert_eq!(
        engine.discover_projects("owner0").ok().unwrap().1["projects"],
        json!([{"project":"first","repository":"fixtures/First"}])
    );
    assert_eq!(
        engine.discover_projects("owner1").ok().unwrap().1["projects"],
        json!([{"project":"second","repository":"example/Second"}])
    );
    assert_eq!(
        engine
            .enroll_with(
                "first",
                "admin",
                Change {
                    revision: 1,
                    enabled: false,
                    accounts: vec![]
                },
                BTreeMap::new(),
                |_| panic!()
            )
            .err()
            .unwrap()
            .0,
        409
    );
    assert_eq!(
        engine
            .enroll_with(
                "first",
                "admin",
                Change {
                    revision: 2,
                    enabled: true,
                    accounts: vec![]
                },
                BTreeMap::new(),
                |_| panic!()
            )
            .ok()
            .unwrap()
            .0,
        200
    );
    assert_eq!(
        engine.discover_projects("owner0").ok().unwrap().1["projects"],
        json!([])
    );
}

#[test]
fn verifier_rejects_wrong_or_ambiguous_scope_before_fetching_branch() {
    let binding = Binding {
        repository: "fixtures/First".into(),
        repository_id: 11,
        branch: "main".into(),
        connection: "first-app".into(),
        test_policy: "a".repeat(64),
    };
    for (count, id, name) in [
        (2, 11, "fixtures/First"),
        (1, 22, "fixtures/First"),
        (1, 11, "fixtures/Other"),
    ] {
        let err = verify_with(&binding, |path| {
            assert_eq!(path, "/installation/repositories?per_page=2");
            Ok(json!({"total_count":count,"repositories":[{"id":id,"full_name":name,"archived":false,"disabled":false}]}))
        }).err().unwrap();
        assert_eq!(err.0, 422);
    }
}

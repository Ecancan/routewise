//! Server-side GitHub App manifest flow. Never return private keys or tokens.
use super::{lower_hex, registry, Engine, Fault, Response, ResultOf};
use crate::util;
use base64::{engine::general_purpose, Engine as _};
use ring::{rand::SystemRandom, signature};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Read, time::Duration};

pub(crate) const RETURN: &str = "/api/factory/project-registry/github/return";
const BAD: Fault = Fault(422, "GitHub authorization could not be verified. Check the App installation and selected repository.");
const EXPIRED: Fault = Fault(
    409,
    "GitHub setup expired or was already used. Start setup again.",
);
const EXISTS: Fault = Fault(409, "A GitHub App is already connected");
pub(super) const CONNECTION: &str = "routewise-github-app";

pub(super) fn schema(db: &Connection) -> ResultOf<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS factory_github_flow (
        slot INTEGER PRIMARY KEY CHECK(slot=1), state TEXT NOT NULL, session TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS factory_github_app (
        slot INTEGER PRIMARY KEY CHECK(slot=1), app_id INTEGER NOT NULL, slug TEXT NOT NULL, pem TEXT NOT NULL);")?;
    Ok(())
}

struct App {
    id: u64,
    pem: String,
}

fn read_app(db: &Connection) -> ResultOf<Option<App>> {
    Ok(db
        .query_row(
            "SELECT app_id, pem FROM factory_github_app WHERE slot=1",
            [],
            |r| {
                Ok(App {
                    id: r.get(0)?,
                    pem: r.get(1)?,
                })
            },
        )
        .optional()?)
}

fn parse_app(data: &Value) -> ResultOf<App> {
    let id = data["id"]
        .as_u64()
        .filter(|id| registry::valid_id(*id))
        .ok_or(BAD)?;
    let pem = data["pem"]
        .as_str()
        .filter(|s| s.len() <= 12_288)
        .ok_or(BAD)?;
    key(pem)?;
    Ok(App {
        id,
        pem: pem.into(),
    })
}

fn key(pem: &str) -> ResultOf<signature::RsaKeyPair> {
    let text = pem.trim();
    let header = |label| {
        text.strip_prefix(&format!("-----BEGIN {label}-----"))?
            .strip_suffix(&format!("-----END {label}-----"))
    };
    let (raw, pkcs8) = header("RSA PRIVATE KEY")
        .map(|s| (s, false))
        .or_else(|| header("PRIVATE KEY").map(|s| (s, true)))
        .ok_or(BAD)?;
    let b64: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let der = general_purpose::STANDARD.decode(b64).map_err(|_| BAD)?;
    if pkcs8 {
        signature::RsaKeyPair::from_pkcs8(&der)
    } else {
        signature::RsaKeyPair::from_der(&der)
    }
    .map_err(|_| BAD)
}

fn jwt(app: &App) -> ResultOf<String> {
    let encode = |bytes: &[u8]| general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let now = util::now_i();
    let unsigned = format!(
        "{}.{}",
        encode(br#"{"alg":"RS256","typ":"JWT"}"#),
        encode(
            json!({"iat":now-60,"exp":now+300,"iss":app.id.to_string()})
                .to_string()
                .as_bytes()
        )
    );
    let key = key(&app.pem)?;
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(
        &signature::RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        unsigned.as_bytes(),
        &mut sig,
    )
    .map_err(|_| BAD)?;
    Ok(format!("{unsigned}.{}", encode(&sig)))
}

fn request(
    method: &str,
    path: &str,
    bearer: Option<&str>,
    payload: Option<Value>,
) -> ResultOf<Value> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(Duration::from_secs(5))
        .build();
    let mut req = agent
        .request(method, &format!("https://api.github.com{path}"))
        .set("Accept", "application/vnd.github+json")
        .set("User-Agent", "Routewise-Factory")
        .set("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = bearer {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match payload {
        Some(value) => req
            .set("Content-Type", "application/json")
            .send_string(&value.to_string()),
        None => req.call(),
    }
    .map_err(|_| BAD)?;
    if method == "DELETE" && response.status() == 204 {
        return Ok(Value::Null);
    }
    if !matches!(response.status(), 200 | 201) {
        return Err(BAD);
    }
    let mut buf = Vec::new();
    response
        .into_reader()
        .take(1_048_577)
        .read_to_end(&mut buf)
        .map_err(|_| BAD)?;
    if buf.len() > 1_048_576 {
        return Err(BAD);
    }
    serde_json::from_slice(&buf).map_err(|_| BAD)
}

fn session_digest(session: &str) -> String {
    util::hex(&Sha256::digest(session.as_bytes()))
}

pub(crate) fn valid_code(code: &str) -> bool {
    (10..=128).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finish {
    state: String,
    code: String,
}

impl Engine {
    pub(crate) fn github_start(&self, origin: &str, session: &str) -> Response {
        let db = self.db()?;
        if read_app(&db)?.is_some() {
            return Err(EXISTS);
        }
        let state = util::hex(&util::random_bytes(32));
        db.execute(
            "INSERT OR REPLACE INTO factory_github_flow VALUES(1,?1,?2,?3)",
            params![state, session_digest(session), util::now_i() + 1800],
        )?;
        Ok((
            200,
            json!({"state":state,"manifest":{
                "name":format!("Routewise Factory {}",&state[..10]), "url":format!("{origin}/dashboard"),
                "public":false,"redirect_url":format!("{origin}{RETURN}"),
                "setup_url":format!("{origin}{RETURN}"),"setup_on_update":true,
                "hook_attributes":{"url":format!("{origin}{RETURN}"),"active":false},"default_events":[],
                "default_permissions":{"contents":"write","pull_requests":"write"}
            }}),
        ))
    }

    pub(crate) fn github_finish(&self, session: &str, input: Finish) -> Response {
        self.github_finish_with(session, input, |code| {
            let mut data = request(
                "POST",
                &format!("/app-manifests/{code}/conversions"),
                None,
                Some(json!({})),
            )?;
            let app = parse_app(&data)?;
            let info = request("GET", "/app", Some(&jwt(&app)?), None)?;
            if info["id"] != data["id"] || info["slug"] != data["slug"] {
                return Err(BAD);
            }
            data["public"] = info["public"].clone();
            data["permissions"] = info["permissions"].clone();
            Ok(data)
        })
    }

    fn github_finish_with(
        &self,
        session: &str,
        input: Finish,
        exchange: impl FnOnce(&str) -> ResultOf<Value>,
    ) -> Response {
        if !valid_code(&input.code) || !lower_hex(&input.state, 64) {
            return Err(EXPIRED);
        }
        {
            let db = self.db()?;
            if read_app(&db)?.is_some() {
                return Err(EXISTS);
            }
            if db.execute("DELETE FROM factory_github_flow WHERE slot=1 AND state=?1 AND session=?2 AND expires>=?3",
                params![input.state,session_digest(session),util::now_i()])? != 1 { return Err(EXPIRED); }
        }
        let data = exchange(&input.code)?;
        let App { id, pem } = parse_app(&data)?;
        let slug = data["slug"]
            .as_str()
            .filter(|s| {
                (1..=100).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
            .ok_or(BAD)?;
        if data["public"] != false
            || data["permissions"]["contents"] != "write"
            || data["permissions"]["pull_requests"] != "write"
        {
            return Err(BAD);
        }
        let db = self.db()?;
        if db.execute(
            "INSERT OR IGNORE INTO factory_github_app VALUES(1,?1,?2,?3)",
            params![id, slug, pem],
        )? != 1
        {
            return Err(EXISTS);
        }
        Ok((201, json!({"slug":slug})))
    }

    pub(super) fn github_slug(&self, db: &Connection) -> ResultOf<Option<String>> {
        Ok(db
            .query_row(
                "SELECT slug FROM factory_github_app WHERE slot=1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(super) fn github_verify(&self, binding: &registry::Binding) -> ResultOf<(u64, String)> {
        let token = self.github_token(binding)?.ok_or(BAD)?;
        let result =
            registry::verify_with(binding, |path| request("GET", path, Some(&token), None));
        revoke(&token);
        result
    }

    pub(super) fn github_token(&self, binding: &registry::Binding) -> ResultOf<Option<String>> {
        if binding.connection != CONNECTION {
            return Ok(None);
        }
        let db = self.db()?;
        let app = read_app(&db)?.ok_or(Fault(409, "Connect GitHub first"))?;
        drop(db);
        let jwt = jwt(&app)?;
        let (token, _) = mint(binding, |method, path, body| {
            request(method, path, Some(&jwt), body)
        })?;
        Ok(Some(token))
    }
}

pub(super) fn revoke(token: &str) {
    let _ = request("DELETE", "/installation/token", Some(token), None);
}

fn mint(
    binding: &registry::Binding,
    mut call: impl FnMut(&str, &str, Option<Value>) -> ResultOf<Value>,
) -> ResultOf<(String, u64)> {
    let installation = call(
        "GET",
        &format!("/repos/{}/installation", binding.repository),
        None,
    )?;
    let id = installation["id"]
        .as_u64()
        .filter(|i| registry::valid_id(*i))
        .ok_or(BAD)?;
    if installation["repository_selection"] != "selected"
        || !installation["suspended_at"].is_null()
        || installation["permissions"]["contents"] != "write"
        || installation["permissions"]["pull_requests"] != "write"
    {
        return Err(BAD);
    }
    let (owner, repo) = binding.repository.split_once('/').ok_or(BAD)?;
    if !installation["account"]["login"]
        .as_str()
        .is_some_and(|login| login.eq_ignore_ascii_case(owner))
    {
        return Err(BAD);
    }
    let picked = if binding.repository_id == 0 {
        json!({"repositories":[repo]})
    } else {
        json!({"repository_ids":[binding.repository_id]})
    };
    let mut picked = picked;
    picked["permissions"] = json!({"contents":"write","pull_requests":"write"});
    let issued = call(
        "POST",
        &format!("/app/installations/{id}/access_tokens"),
        Some(picked),
    )?;
    if issued["permissions"]["contents"] != "write"
        || issued["permissions"]["pull_requests"] != "write"
    {
        return Err(BAD);
    }
    let token = issued["token"]
        .as_str()
        .filter(|s| registry::installation_token(s))
        .ok_or(BAD)?;
    Ok((token.into(), id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn manifest_state_is_single_use_and_bound_to_session() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().ok().unwrap();
        let engine = Engine::open(HashMap::new(), &dir.path().join("private")).ok().unwrap();
        let (_, payload) = engine
            .github_start("https://routewise.example", "original")
            .ok().unwrap();
        let input = || Finish {
            state: payload["state"].as_str().unwrap().into(),
            code: "fixture-code-123".into(),
        };
        assert_eq!(payload["manifest"]["public"], false);
        assert_eq!(
            engine
                .github_finish_with("other", input(), |_| panic!("wrong session"))
                .unwrap_err()
                .0,
            409
        );
        assert_eq!(
            engine
                .github_finish_with("original", input(), |_| Err(BAD))
                .unwrap_err()
                .0,
            422
        );
        assert_eq!(
            engine
                .github_finish_with("original", input(), |_| panic!("replay"))
                .unwrap_err()
                .0,
            409
        );
    }

    #[test]
    fn write_token_is_scoped_to_exact_repository_and_all_repos_install_is_rejected() {
        let bind = registry::Binding {
            repository: "fixture/Repo".into(),
            repository_id: 41,
            branch: "main".into(),
            connection: CONNECTION.into(),
            test_policy: "a".repeat(64),
        };
        let installation = json!({"id":12,"account":{"login":"Fixture"},"repository_selection":"selected","suspended_at":null,"permissions":{"contents":"write","pull_requests":"write"}});
        let result = mint(&bind, |verb,path,payload| match (verb,path) {
            ("GET","/repos/fixture/Repo/installation") => Ok(installation.clone()),
            ("POST","/app/installations/12/access_tokens") => {
                assert_eq!(payload.unwrap(),json!({"repository_ids":[41],"permissions":{"contents":"write","pull_requests":"write"}}));
                Ok(json!({"token":format!("ghs_{}","x".repeat(33)),"permissions":{"contents":"write","pull_requests":"write"}}))
            }, _ => panic!("unexpected request")
        }).ok().unwrap();
        assert_eq!(result.1, 12);
        let mut wide = installation;
        wide["repository_selection"] = json!("all");
        assert!(mint(&bind, |verb, _, _| {
            assert_eq!(verb, "GET");
            Ok(wide.clone())
        })
        .is_err());
    }
}

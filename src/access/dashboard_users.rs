//! Dashboard operator accounts: e-mail + password, PBKDF2-SHA256 hashed in a 0600 file.
//! File format and hash encoding are identical to the Python service.

use crate::upstream::http::Failure;
use crate::{persistence::paths, {util}};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const ALGORITHM: &str = "pbkdf2_sha256";
const ITERATIONS: u32 = 310_000;
const MIN_PASSWORD_LENGTH: usize = 8;
const MAX_PASSWORD_LENGTH: usize = 256;
const MAX_USERS: usize = 20;
const DEFAULT_EMAIL: &str = "admin@routewise.local";
const DEFAULT_PASSWORD: &str = "routewise";

/// Errors that map to HTTP statuses at the API layer.
#[derive(Debug)]
pub enum UserError {
    Value(String),
    Permission(String),
    Runtime(String),
}

impl From<UserError> for Failure {
    fn from(e: UserError) -> Failure {
        match e {
            UserError::Value(m) => Failure::value(m),
            UserError::Permission(m) => {
                Failure::new("PermissionError", crate::upstream::http::Kind::Other, m)
            }
            UserError::Runtime(m) => Failure::runtime(m),
        }
    }
}

fn lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

pub fn users_file() -> PathBuf {
    paths::state_dir().join("dashboard-users.json")
}

pub fn normalize_email(email: &Value) -> String {
    match email {
        Value::String(s) => s.trim().to_lowercase(),
        Value::Null => String::new(),
        v if !util::truthy(v) => String::new(),
        v => v.to_string().trim().to_lowercase(),
    }
}

pub fn valid_email(email: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"^[^@\s]{1,64}@[A-Za-z0-9.-]{1,190}\.[A-Za-z]{2,24}$").expect("regex")
    })
    .is_match(email)
}

fn derive(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), salt, iterations, &mut out);
    out
}

pub fn hash_password(password: &str) -> String {
    hash_with(password, ITERATIONS, &util::random_bytes(16))
}

fn hash_with(password: &str, iterations: u32, salt: &[u8]) -> String {
    let digest = derive(password, salt, iterations);
    format!(
        "{}${}${}${}",
        ALGORITHM,
        iterations,
        B64.encode(salt),
        B64.encode(digest)
    )
}

pub fn check_password(password: &str, encoded: &str) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    let [algorithm, iterations, salt, digest] = parts.as_slice() else {
        return false;
    };
    if *algorithm != ALGORITHM {
        return false;
    }
    let (Ok(iterations), Ok(salt), Ok(expected)) = (
        iterations.parse::<u32>(),
        B64.decode(salt),
        B64.decode(digest),
    ) else {
        return false;
    };
    if expected.len() != 32 || iterations == 0 {
        return false;
    }
    util::ct_eq(&derive(password, &salt, iterations), &expected)
}

fn dummy_hash() -> &'static str {
    static D: OnceLock<String> = OnceLock::new();
    D.get_or_init(|| hash_with("routewise-timing-equaliser", ITERATIONS, &[0u8; 16]))
}

fn write(users: &Map<String, Value>) -> Result<(), UserError> {
    util::atomic_json(&users_file(), &json!({"users": users}))
        .map_err(|e| UserError::Runtime(format!("could not write dashboard users: {}", e)))
}

fn read() -> Result<Map<String, Value>, UserError> {
    let path = users_file();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => {
            return Err(UserError::Runtime(
                "dashboard users file is unreadable: OSError".into(),
            ))
        }
    };
    let data: Value = serde_json::from_str(&text).map_err(|_| {
        UserError::Runtime("dashboard users file is unreadable: JSONDecodeError".into())
    })?;
    Ok(util::get(&data, "users")
        .as_object()
        .cloned()
        .unwrap_or_default())
}

/// The instance administrator is designated by server configuration.
pub fn administrator_email() -> String {
    normalize_email(&json!(paths::env_var("ROUTEWISE_DASHBOARD_EMAIL")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_EMAIL.into())))
}

/// Create the first account when no users file exists yet.
pub fn ensure_seeded() -> Result<(), UserError> {
    let _g = lock().lock();
    if users_file().exists() {
        return Ok(());
    }
    let email = administrator_email();
    let password = paths::env_var("ROUTEWISE_DASHBOARD_PASSWORD")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PASSWORD.into());
    if !valid_email(&email) {
        return Err(UserError::Runtime(
            "ROUTEWISE_DASHBOARD_EMAIL is not a valid e-mail address".into(),
        ));
    }
    let mut users = Map::new();
    users.insert(
        email,
        json!({"hash": hash_password(&password), "must_change_password": true,
                               "created_at": util::now_i(), "password_changed_at": null}),
    );
    write(&users)
}

pub fn load() -> Result<Map<String, Value>, UserError> {
    ensure_seeded()?;
    let _g = lock().lock();
    read()
}

/// The normalised e-mail on success (constant-ish time), None otherwise.
pub fn authenticate(email: &Value, password: &Value) -> Option<String> {
    let email = normalize_email(email);
    let password = password
        .as_str()
        .filter(|p| !p.is_empty() && util::char_len(p) <= MAX_PASSWORD_LENGTH)?;
    let users = load().ok()?;
    match users.get(&email) {
        None => {
            check_password(password, dummy_hash());
            None
        }
        Some(u) => check_password(password, util::str_or(u, "hash", "")).then_some(email),
    }
}

pub fn public_view(email: &str) -> Option<Value> {
    let users = load().ok()?;
    let u = users.get(email)?;
    Some(
        json!({"email": email, "must_change_password": util::truthy(util::get(u, "must_change_password")),
                "created_at": util::get(u, "created_at"), "password_changed_at": util::get(u, "password_changed_at")}),
    )
}

/// Private, stable account identity. Recreating an e-mail does not inherit jobs.
/// Call while holding App::account_lock, as for dashboard account mutations.
pub(crate) fn factory_owner(email: &str) -> Result<Option<String>, UserError> {
    let _guard = lock()
        .lock()
        .map_err(|_| UserError::Runtime("accounts unavailable".into()))?;
    let mut users = read()?;
    let Some(account) = users.get_mut(email).and_then(Value::as_object_mut) else {
        return Ok(None);
    };
    if util::truthy(account.get("must_change_password").unwrap_or(&Value::Null)) {
        return Ok(None);
    }
    if let Some(id) = account.get("factory_owner_id").and_then(Value::as_str) {
        return Ok(Some(id.to_owned()));
    }
    let id = util::uuid_hex();
    account.insert("factory_owner_id".into(), json!(id));
    write(&users)?;
    Ok(Some(id))
}

pub(crate) fn active_factory_owner(id: &str) -> Result<bool, UserError> {
    let _guard = lock()
        .lock()
        .map_err(|_| UserError::Runtime("accounts unavailable".into()))?;
    Ok(read()?.values().any(|account| {
        account["factory_owner_id"].as_str() == Some(id)
            && !util::truthy(&account["must_change_password"])
    }))
}

pub fn list_users() -> Vec<Value> {
    let mut emails: Vec<String> = load()
        .map(|u| u.keys().cloned().collect())
        .unwrap_or_default();
    emails.sort();
    emails.iter().filter_map(|e| public_view(e)).collect()
}

pub fn validate_password(password: &Value, email: &str) -> Result<String, UserError> {
    let p = password
        .as_str()
        .filter(|p| util::char_len(p) >= MIN_PASSWORD_LENGTH)
        .ok_or_else(|| {
            UserError::Value(format!(
                "Password must be at least {} characters",
                MIN_PASSWORD_LENGTH
            ))
        })?;
    if util::char_len(p) > MAX_PASSWORD_LENGTH {
        return Err(UserError::Value("Password is too long".into()));
    }
    if !email.is_empty() && p.trim().to_lowercase() == email {
        return Err(UserError::Value(
            "Password must differ from the e-mail address".into(),
        ));
    }
    Ok(p.to_string())
}

pub fn change_password(email: &str, current: &Value, new: &Value) -> Result<(), UserError> {
    let mut users = load()?;
    let _g = lock().lock();
    let current = match current {
        Value::String(s) => s.clone(),
        v if !util::truthy(v) => String::new(),
        v => v.to_string(),
    };
    let user = users
        .get(email)
        .cloned()
        .filter(|u| check_password(&current, util::str_or(u, "hash", "")));
    let Some(mut user) = user else {
        return Err(UserError::Permission(
            "Current password is incorrect".into(),
        ));
    };
    let new = validate_password(new, email)?;
    if check_password(&new, util::str_or(&user, "hash", "")) {
        return Err(UserError::Value(
            "New password must differ from the current one".into(),
        ));
    }
    if let Some(m) = user.as_object_mut() {
        m.insert("hash".into(), json!(hash_password(&new)));
        m.insert("must_change_password".into(), json!(false));
        m.insert("password_changed_at".into(), json!(util::now_i()));
    }
    users.insert(email.into(), user);
    write(&users)
}

pub fn add_user(email: &Value, password: &Value) -> Result<Option<Value>, UserError> {
    let email = normalize_email(email);
    if !valid_email(&email) {
        return Err(UserError::Value("Enter a valid e-mail address".into()));
    }
    let password = validate_password(password, &email)?;
    {
        let mut users = load()?;
        let _g = lock().lock();
        if users.contains_key(&email) {
            return Err(UserError::Value(
                "An account with this e-mail already exists".into(),
            ));
        }
        if users.len() >= MAX_USERS {
            return Err(UserError::Value(format!(
                "At most {} accounts are allowed",
                MAX_USERS
            )));
        }
        users.insert(email.clone(), json!({"hash": hash_password(&password), "must_change_password": true,
                                           "created_at": util::now_i(), "password_changed_at": null}));
        write(&users)?;
    }
    Ok(public_view(&email))
}

pub fn reset_password(email: &Value, password: &Value) -> Result<Option<Value>, UserError> {
    let email = normalize_email(email);
    let password = validate_password(password, &email)?;
    {
        let mut users = load()?;
        let _g = lock().lock();
        let Some(user) = users.get_mut(&email).and_then(Value::as_object_mut) else {
            return Err(UserError::Value("No such account".into()));
        };
        user.insert("hash".into(), json!(hash_password(&password)));
        user.insert("must_change_password".into(), json!(true));
        user.insert("password_changed_at".into(), json!(util::now_i()));
        write(&users)?;
    }
    Ok(public_view(&email))
}

pub fn remove_user(email: &Value, acting: &str) -> Result<(), UserError> {
    let email = normalize_email(email);
    let mut users = load()?;
    let _g = lock().lock();
    if !users.contains_key(&email) {
        return Err(UserError::Value("No such account".into()));
    }
    if email == acting {
        return Err(UserError::Value(
            "You cannot remove the account you are signed in with".into(),
        ));
    }
    if users.len() <= 1 {
        return Err(UserError::Value("At least one account must remain".into()));
    }
    users.remove(&email);
    write(&users)
}

/// Failed sign-ins: at most `limit` per e-mail and `global_limit` overall per window.
pub struct LoginThrottle {
    limit: usize,
    global_limit: usize,
    window: f64,
    failures: Mutex<HashMap<String, Vec<f64>>>,
}

impl Default for LoginThrottle {
    fn default() -> Self {
        LoginThrottle {
            limit: 5,
            global_limit: 30,
            window: 300.0,
            failures: Mutex::new(HashMap::new()),
        }
    }
}

impl LoginThrottle {
    fn recent(map: &mut HashMap<String, Vec<f64>>, key: &str, now: f64, window: f64) -> usize {
        let kept: Vec<f64> = map
            .get(key)
            .map(|v| v.iter().copied().filter(|t| now - t < window).collect())
            .unwrap_or_default();
        let n = kept.len();
        if kept.is_empty() {
            map.remove(key);
        } else {
            map.insert(key.into(), kept);
        }
        n
    }

    pub fn blocked(&self, email: &str) -> bool {
        let now = util::now();
        let Ok(mut m) = self.failures.lock() else {
            return false;
        };
        Self::recent(&mut m, email, now, self.window) >= self.limit
            || Self::recent(&mut m, "*", now, self.window) >= self.global_limit
    }

    pub fn fail(&self, email: &str) {
        let now = util::now();
        if let Ok(mut m) = self.failures.lock() {
            for key in [email, "*"] {
                m.entry(key.into()).or_default().push(now);
            }
        }
    }

    pub fn succeed(&self, email: &str) {
        if let Ok(mut m) = self.failures.lock() {
            m.remove(email);
        }
    }
}

/// `routewise dashboard-user list | set-password EMAIL [--password-stdin] [--keep-change-flag]`.
pub fn cli(argv: &[String]) -> i32 {
    let usage = "usage: routewise dashboard-user {list,set-password} ...";
    match argv.first().map(String::as_str) {
        Some("list") => {
            for u in list_users() {
                let flag = if util::truthy(&u["must_change_password"]) {
                    "(must change password)"
                } else {
                    ""
                };
                println!("{} {}", util::str_or(&u, "email", ""), flag);
            }
            0
        }
        Some("set-password") => {
            let Some(email) = argv.get(1) else {
                eprintln!("{}\nerror: email is required", usage);
                return 2;
            };
            let from_stdin = argv.iter().any(|a| a == "--password-stdin");
            let keep = argv.iter().any(|a| a == "--keep-change-flag");
            let email = normalize_email(&json!(email));
            let password = if from_stdin {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line.trim_end_matches('\n').to_string()
            } else {
                eprint!("New password: ");
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line.trim_end_matches('\n').to_string()
            };
            if let Err(UserError::Value(m)) = validate_password(&json!(password), &email) {
                eprintln!("{}", m);
                return 1;
            }
            if !valid_email(&email) {
                eprintln!("invalid e-mail");
                return 1;
            }
            let mut users = if users_file().exists() {
                load().unwrap_or_default()
            } else {
                Map::new()
            };
            let _g = lock().lock();
            let now = util::now_i();
            let mut entry = users
                .get(&email)
                .cloned()
                .unwrap_or_else(|| json!({"created_at": now}));
            if let Some(m) = entry.as_object_mut() {
                m.insert("hash".into(), json!(hash_password(&password)));
                m.insert("must_change_password".into(), json!(keep));
                m.insert("password_changed_at".into(), json!(now));
            }
            users.insert(email.clone(), entry);
            if write(&users).is_err() {
                eprintln!("could not write users file");
                return 1;
            }
            println!("password set for {}", email);
            0
        }
        _ => {
            eprintln!("{}", usage);
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_roundtrip_and_python_compat() {
        let h = hash_with("secret-pass", 1000, b"0123456789abcdef");
        assert!(check_password("secret-pass", &h));
        assert!(!check_password("other", &h));
        // RFC 7914 / well-known PBKDF2-HMAC-SHA256 vector (same as Python hashlib).
        assert_eq!(
            util::hex(&derive("password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn email_validation() {
        assert!(valid_email("ops@example.com"));
        assert!(!valid_email("nope"));
    }

    #[test]
    fn throttle_blocks_after_limit() {
        let t = LoginThrottle::default();
        for _ in 0..5 {
            t.fail("a@b.co");
        }
        assert!(t.blocked("a@b.co"));
        t.succeed("a@b.co");
        assert!(!t.blocked("a@b.co"));
    }
}

//! Headless subscription sign-in started from the dashboard (device-code flows).
//! Only the verification URL, the short code and the final state are exposed.

use crate::{persistence::paths, {util}};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const TIMEOUT_SECONDS: u64 = 15 * 60;

struct Spec {
    binary: &'static str,
    args: &'static [&'static str],
    credential_file: Option<&'static str>,
}

fn spec(provider: &str) -> Option<Spec> {
    match provider {
        "openai-codex" => Some(Spec {
            binary: "codex",
            args: &["login", "--device-auth"],
            credential_file: Some(".codex/auth.json"),
        }),
        "opencode-go" => Some(Spec {
            binary: "opencode-console",
            args: &["login"],
            credential_file: None,
        }),
        _ => None,
    }
}

#[derive(Clone, Default)]
struct Job {
    state: String,
    url: Option<String>,
    code: Option<String>,
    started_at: i64,
    finished_at: Option<i64>,
    message: Option<String>,
}

struct Registry {
    jobs: HashMap<String, Job>,
    procs: HashMap<String, Arc<Mutex<Child>>>,
}

fn registry() -> &'static Mutex<Registry> {
    static R: OnceLock<Mutex<Registry>> = OnceLock::new();
    R.get_or_init(|| {
        Mutex::new(Registry {
            jobs: HashMap::new(),
            procs: HashMap::new(),
        })
    })
}

fn executable(name: &str) -> Option<String> {
    util::which(name).or_else(|| {
        [
            paths::home().join(".local/bin"),
            PathBuf::from("/usr/local/bin"),
        ]
        .iter()
        .map(|b| b.join(name))
        .find(|c| util::is_executable(c))
        .map(|c| c.to_string_lossy().into_owned())
    })
}

pub fn available(provider: &str) -> bool {
    spec(provider)
        .map(|s| executable(s.binary).is_some())
        .unwrap_or(false)
}

fn parse(text: &str) -> (Option<String>, Option<String>) {
    static R: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (url_re, code_re, ansi_re) = R.get_or_init(|| {
        (
            Regex::new(r#"https://[^\s"'<>]+"#).expect("regex"),
            Regex::new(r"\b[A-Z0-9]{4}-[A-Z0-9]{4,5}\b").expect("regex"),
            Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("regex"),
        )
    });
    let clean = ansi_re.replace_all(text, "");
    let urls: Vec<&str> = url_re.find_iter(&clean).map(|m| m.as_str()).collect();
    let url = urls
        .iter()
        .find(|u| u.contains("device"))
        .or(urls.first())
        .map(|s| s.to_string());
    let code = code_re.find(&clean).map(|m| m.as_str().to_string());
    (url, code)
}

fn public(job: Option<&Job>) -> Value {
    match job {
        None => json!({"state": "idle"}),
        Some(j) => {
            json!({"state": j.state, "url": j.url, "code": j.code, "started_at": j.started_at,
                          "finished_at": j.finished_at, "message": j.message})
        }
    }
}

pub fn status(provider: &str) -> Value {
    registry()
        .lock()
        .map(|r| public(r.jobs.get(provider)))
        .unwrap_or_else(|_| json!({"state": "idle"}))
}

pub fn start(provider: &str) -> Result<Value, String> {
    let Some(sp) = spec(provider) else {
        return Err(format!("Device sign-in is not supported for {}", provider));
    };
    let exe = executable(sp.binary)
        .ok_or_else(|| format!("{} is not installed on the router host", sp.binary))?;
    let backup: Option<(PathBuf, PathBuf)>;
    {
        let mut reg = registry()
            .lock()
            .map_err(|_| "registry poisoned".to_string())?;
        if let Some(j) = reg.jobs.get(provider) {
            if j.state == "waiting" {
                return Ok(public(Some(j)));
            }
        }
        backup = sp.credential_file.and_then(|rel| {
            let target = paths::home().join(rel);
            if !target.is_file() {
                return None;
            }
            let name = format!("{}.routewise-bak", target.file_name()?.to_string_lossy());
            let bak = target.with_file_name(name);
            std::fs::copy(&target, &bak).ok()?;
            let _ = std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o600));
            Some((target, bak))
        });
        reg.jobs.insert(
            provider.into(),
            Job {
                state: "starting".into(),
                started_at: util::now_i(),
                ..Default::default()
            },
        );
    }
    let mut child = Command::new(&exe)
        .args(sp.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(child));
    if let Ok(mut reg) = registry().lock() {
        reg.procs.insert(provider.into(), Arc::clone(&child));
    }
    let ready = Arc::new((Mutex::new(false), Condvar::new()));
    let provider_s = provider.to_string();
    // stderr is merged into the same text, as `stderr=STDOUT` did.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    for pipe in [
        stdout.map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        stderr.map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if tx.send(line + "\n").is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let ready_t = Arc::clone(&ready);
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(TIMEOUT_SECONDS);
        let mut text = String::new();
        let signal = || {
            let (l, cv) = &*ready_t;
            if let Ok(mut r) = l.lock() {
                *r = true;
            }
            cv.notify_all();
        };
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(line) => {
                    text.push_str(&line);
                    let (url, code) = parse(&text);
                    if let Ok(mut reg) = registry().lock() {
                        if let Some(job) = reg.jobs.get_mut(&provider_s) {
                            if job.url.is_none() {
                                job.url = url;
                            }
                            if job.code.is_none() {
                                job.code = code;
                            }
                            if job.url.is_some() && job.code.is_some() && job.state == "starting" {
                                job.state = "waiting".into();
                                signal();
                            }
                        }
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {
                    continue
                }
                _ => break,
            }
        }
        let rc = loop {
            let status = child
                .lock()
                .ok()
                .and_then(|mut c| c.try_wait().ok().flatten());
            if let Some(s) = status {
                break s.code().unwrap_or(-1);
            }
            if Instant::now() >= deadline {
                if let Ok(mut c) = child.lock() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                break -1;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        if let Ok(mut reg) = registry().lock() {
            reg.procs.remove(&provider_s);
            if let Some(job) = reg.jobs.get_mut(&provider_s) {
                job.finished_at = Some(util::now_i());
                if job.state != "cancelled" {
                    if rc == 0 {
                        job.state = "complete".into();
                        job.message =
                            Some("Signed in. Routing picks it up on the next request".into());
                    } else {
                        job.state = "failed".into();
                        job.message = Some("Sign-in did not complete".into());
                    }
                }
                if let Some((target, bak)) = &backup {
                    if rc != 0
                        && !target.exists()
                        && bak.exists()
                        && std::fs::copy(bak, target).is_ok()
                    {
                        let _ = std::fs::set_permissions(
                            target,
                            std::fs::Permissions::from_mode(0o600),
                        );
                        let m = job.message.take().unwrap_or_default();
                        job.message = Some(format!("{}; the previous sign-in was restored", m));
                    }
                    let _ = std::fs::remove_file(bak);
                }
            }
        }
        signal();
    });
    let (l, cv) = &*ready;
    if let Ok(g) = l.lock() {
        let _ = cv.wait_timeout_while(g, Duration::from_secs(20), |r| !*r);
    }
    Ok(status(provider))
}

/// Stop a pending sign-in; for Codex the previous credentials are restored.
pub fn cancel(provider: &str) -> Value {
    let Ok(mut reg) = registry().lock() else {
        return json!({"state": "idle"});
    };
    let proc_ = reg.procs.get(provider).cloned();
    if let Some(job) = reg.jobs.get_mut(provider) {
        if job.state == "starting" || job.state == "waiting" {
            job.state = "cancelled".into();
            job.message = Some("Sign-in cancelled".into());
            if let Some(p) = proc_ {
                if let Ok(mut c) = p.lock() {
                    let _ = c.kill();
                }
            }
        }
    }
    public(reg.jobs.get(provider))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_code_output() {
        let (url, code) =
            parse("\x1b[1mOpen https://auth.openai.com/codex/device and enter ABCD-12345\x1b[0m");
        assert_eq!(url.as_deref(), Some("https://auth.openai.com/codex/device"));
        assert_eq!(code.as_deref(), Some("ABCD-12345"));
    }
}

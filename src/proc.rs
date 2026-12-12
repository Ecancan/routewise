//! `subprocess.run(..., capture_output=True, timeout=...)` for std::process.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

#[derive(Debug)]
pub enum RunError {
    /// The executable could not be started (Python `OSError`).
    Spawn(std::io::Error),
    /// The deadline passed; the child was killed (Python `TimeoutExpired`).
    Timeout,
}

pub struct Spec<'a> {
    pub program: &'a str,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub cwd: Option<&'a Path>,
    pub env: Option<Vec<(String, String)>>,
    pub timeout: Duration,
}

impl<'a> Spec<'a> {
    pub fn new(program: &'a str, args: &[&str], timeout_secs: f64) -> Self {
        Spec {
            program,
            args: args.iter().map(|s| s.to_string()).collect(),
            stdin: None,
            cwd: None,
            env: None,
            timeout: Duration::from_secs_f64(timeout_secs),
        }
    }
}

pub fn run(spec: Spec<'_>) -> Result<Output, RunError> {
    let mut cmd = Command::new(spec.program);
    cmd.args(&spec.args)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = spec.cwd {
        cmd.current_dir(cwd);
    }
    if let Some(env) = &spec.env {
        cmd.env_clear();
        cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    let mut child = cmd.spawn().map_err(RunError::Spawn)?;
    if let (Some(input), Some(mut pipe)) = (spec.stdin, child.stdin.take()) {
        thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
    }
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_t = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let err_t = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + spec.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    match status {
        None => Err(RunError::Timeout),
        Some(status) => Ok(Output {
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }),
    }
}

/// Convenience: run with a timeout, `None` on any failure to start or finish.
pub fn quick(program: &str, args: &[&str], timeout_secs: f64) -> Option<Output> {
    run(Spec::new(program, args, timeout_secs)).ok()
}

/// Like `run`, but invokes `on_line` for every completed stdout line while the
/// child is still running. `stdin` is written as in `run`.
pub fn run_live(
    spec: Spec<'_>,
    on_line: &mut (dyn FnMut(&str) + Send),
) -> Result<Output, RunError> {
    let mut cmd = Command::new(spec.program);
    cmd.args(&spec.args)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = spec.cwd {
        cmd.current_dir(cwd);
    }
    if let Some(env) = &spec.env {
        cmd.env_clear();
        cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    let mut child = cmd.spawn().map_err(RunError::Spawn)?;
    if let (Some(input), Some(mut pipe)) = (spec.stdin, child.stdin.take()) {
        thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
    }
    let (lines, stderr) = std::thread::scope(|s| {
        let out_pipe = child.stdout.take();
        let mut err_pipe = child.stderr.take();
        let err_t = s.spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = err_pipe.as_mut() {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        });
        let line_t = s.spawn(move || {
            let mut lines: Vec<String> = Vec::new();
            if let Some(p) = out_pipe {
                let reader = std::io::BufReader::new(p);
                for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
                    on_line(&line);
                    lines.push(line);
                }
            }
            lines
        });
        (line_t.join().unwrap_or_default(), err_t.join().unwrap_or_default())
    });
    let deadline = Instant::now() + spec.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    match status {
        None => Err(RunError::Timeout),
        Some(status) => Ok(Output {
            code: status.code(),
            stdout: lines.join("\n"),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }),
    }
}

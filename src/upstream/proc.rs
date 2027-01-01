//! `subprocess.run(..., capture_output=True, timeout=...)` for std::process.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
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
    /// The inference clock won over the process cap. Keep its state at expiry.
    ProgressTimeout(crate::upstream::inference::Clock),
    /// A started child could not be polled; its outcome is unknown.
    Wait,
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

// Only one reader owns each pipe. Wait for data or EOF without letting a
// descendant that inherited the write end hold the reader past the deadline.
struct LivePipe<R> {
    pipe: R,
    deadline: Instant,
    progress: Option<ProgressClock>,
}

pub type ProgressClock = std::sync::Arc<std::sync::Mutex<crate::upstream::inference::Clock>>;

fn live_deadline(cap: Instant, progress: Option<&ProgressClock>) -> Instant {
    progress.map(|clock| clock.lock().unwrap_or_else(|e| e.into_inner()).deadline().min(cap)).unwrap_or(cap)
}

impl<R: Read + AsRawFd> Read for LivePipe<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let remaining = live_deadline(self.deadline, self.progress.as_ref()).saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            let millis = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut fd = libc::pollfd {
                fd: self.pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd points to one initialized pollfd whose pipe is owned by self.
            match unsafe { libc::poll(&mut fd, 1, millis) } {
                n if n > 0 => return self.pipe.read(buf), // Includes HUP (possibly with data).
                0 => continue,
                _ => {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                }
            }
        }
    }
}

#[test]
fn deadline_bounds_slow_callback() {
    let start = Instant::now();
    let result = run_live(Spec::new("/bin/echo", &["line"], 0.3), |_, _| thread::sleep(Duration::from_secs(3)));
    assert!(matches!(result, Err(RunError::Timeout)));
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// Like `run`, but invokes `on_line` for every completed stdout line while the
/// child is still running. One timeout covers child exit and output reads.
/// `stdin` is written as in `run`.
pub fn run_live(
    spec: Spec<'_>,
    on_line: impl FnMut(&str, Instant) + Send + 'static,
) -> Result<Output, RunError> {
    run_live_with_deadline(spec, None, on_line)
}

/// Also cap the subprocess by a caller's already-running time budget.
pub fn run_live_with_deadline(
    spec: Spec<'_>,
    latest: Option<Instant>,
    on_line: impl FnMut(&str, Instant) + Send + 'static,
) -> Result<Output, RunError> {
    run_live_with_start(spec, latest, None, || {}, on_line)
}

pub fn run_live_with_start(
    spec: Spec<'_>,
    latest: Option<Instant>,
    progress: Option<ProgressClock>,
    on_start: impl FnOnce(),
    mut on_line: impl FnMut(&str, Instant) + Send + 'static,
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
    cmd.process_group(0);
    let now = Instant::now();
    let mut deadline = now + spec.timeout;
    if let Some(latest) = latest {
        deadline = deadline.min(latest);
        if now >= deadline {
            return Err(RunError::Timeout);
        }
    }
    let mut child = cmd.spawn().map_err(RunError::Spawn)?;
    on_start();
    if let (Some(input), Some(mut pipe)) = (spec.stdin, child.stdin.take()) {
        thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
    }
    thread::scope(|s| {
        let out_pipe = child.stdout.take();
        let err_pipe = child.stderr.take();
        let err_progress = progress.clone();
        let err_t = s.spawn(move || {
            let mut buf = Vec::new();
            if let Some(pipe) = err_pipe {
                let _ = LivePipe { pipe, deadline, progress: err_progress }.read_to_end(&mut buf);
            }
            buf
        });
        // A stalled journal callback must not hold the caller past the deadline.
        let line_progress = progress.clone();
        let line_t = thread::spawn(move || {
            let mut lines: Vec<String> = Vec::new();
            if let Some(pipe) = out_pipe {
                let reader = std::io::BufReader::new(LivePipe { pipe, deadline, progress: line_progress.clone() });
                for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
                    let current = live_deadline(deadline, line_progress.as_ref());
                    if Instant::now() >= current { break; }
                    on_line(&line, current);
                    lines.push(line);
                }
            }
            lines
        });
        let status = loop {
            let guard = progress.as_ref().map(|c| c.lock().unwrap_or_else(|e| e.into_inner()));
            let clock = guard.as_deref().copied();
            // Compare the deadline and record its cause from the same snapshot,
            // before cleanup or late stdout can change the progress clock.
            let winner = clock.filter(|clock| clock.deadline() < deadline);
            let remaining = winner.map_or(deadline, |clock| clock.deadline()).saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Err(winner.map_or(RunError::Timeout, RunError::ProgressTimeout));
            }
            drop(guard);
            // Don't reap the group leader while its pipes are still open. That
            // keeps its PID (our process group ID) reserved for timeout cleanup.
            if line_t.is_finished() && err_t.is_finished() {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) => {}
                    Err(_) => break Err(RunError::Wait),
                }
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        };
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                // SAFETY: spawn made the unreaped child the leader of its own group.
                unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Output {
            code: status.code(),
            stdout: line_t.join().unwrap_or_default().join("\n"),
            stderr: String::from_utf8_lossy(&err_t.join().unwrap_or_default()).into_owned(),
        })
    })
}

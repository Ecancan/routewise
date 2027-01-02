//! Fixed-executable, no-shell process boundary. Nonblocking pipes keep both
//! the cancellation check and the single absolute deadline independent of EOF.

use super::{Job, Project, ResultOf};
use serde_json::{json, Value};
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) enum ResultCode {
    BeforeStart(&'static str),
    Stopped(&'static str),
    Reply(String),
    Published(Publication),
    Role(super::roles::Outcome),
}

pub(super) struct Publication {
    pub pr_url: String,
    pub commit_sha: String,
}

pub(super) fn parse(out: &[u8], job: &Job) -> Option<ResultCode> {
    let v: Value = serde_json::from_slice(out).ok()?;
    let size = v.as_object()?.len();
    let outcome = v["outcome"].as_str()?;
    if outcome != "published" {
        return (size == 1).then(|| ResultCode::Reply(outcome.into()));
    }
    let url = v["pr_url"].as_str()?;
    let sha = v["commit_sha"].as_str()?;
    let suffix = url.strip_prefix(&job.pin.pr_url_prefix)?;
    let number = suffix.parse::<u64>().ok()?;
    if size != 3
        || number == 0
        || suffix != number.to_string()
        || !super::lower_hex(sha, job.pin.revision.len())
        || sha.bytes().all(|b| b == b'0')
    {
        return None;
    }
    Some(ResultCode::Published(Publication {
        pr_url: url.into(),
        commit_sha: sha.into(),
    }))
}

fn nonblocking(fd: &impl AsRawFd) -> bool {
    let fd = fd.as_raw_fd();
    // SAFETY: owned, live pipe fd; F_SETFL takes a flags integer.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    }
}

fn drain(
    pipe: &mut Option<impl Read>,
    remaining: &mut usize,
    mut keep: impl FnMut(&[u8]),
) -> io::Result<()> {
    let mut buf = [0; 4096];
    if let Some(open) = pipe {
        match open.read(&mut buf) {
            Ok(0) => {
                *pipe = None;
            }
            Ok(n) if n <= *remaining => {
                *remaining -= n;
                keep(&buf[..n]);
            }
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn stop(mut child: Child, state: &'static str) -> ResultCode {
    // SAFETY: an unreaped leader reserves this pid/pgid. Negative pid targets
    // only our worker's group; never signal a pid loaded from storage.
    let pgid = -(child.id() as libc::pid_t);
    drop(child.stdin.take());
    unsafe {
        libc::kill(pgid, libc::SIGTERM);
    }
    thread::sleep(Duration::from_millis(500));
    unsafe {
        libc::kill(pgid, libc::SIGKILL);
    }
    if !matches!(child.try_wait(), Ok(Some(_))) {
        // An uninterruptible child must not hold the state transition open.
        // The slot remains quarantined regardless of the eventual reap result.
        let _ = thread::Builder::new()
            .name("factory-reap".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
    ResultCode::Stopped(state)
}

pub(super) fn run(
    job: &Job,
    stage: &str,
    attempt: u32,
    deadline: Instant,
    token: Option<&str>,
    cancelled: impl FnMut() -> ResultOf<bool>,
) -> ResultCode {
    let mut input = job.bind(json!({"version":1,"job_id":job.id,"project":job.project,
        "revision":job.pin.revision,"task":job.task,"stage":stage,"attempt":attempt}));
    if let Some(token) = token {
        input["publisher_token"] = json!(token);
    }
    invoke(&job.pin.worker, &input, deadline, None, cancelled, |out| {
        parse(out, job)
    })
}

pub(super) fn preflight(
    pin: &Project,
    project: &str,
    binding: &super::registry::Binding,
    token: Option<&str>,
) -> bool {
    let mut input = json!({"version":if pin.role_targets.is_some() { 2 } else { 1 }, "stage":"preflight",
        "project":project, "revision":pin.revision, "repository_binding":binding});
    if let Some(token) = token {
        input["publisher_token"] = json!(token);
    }
    matches!(
        invoke(
            &pin.worker,
            &input,
            Instant::now() + Duration::from_secs(20),
            None,
            || Ok(false),
            |output| {
                let reply: Value = serde_json::from_slice(output).ok()?;
                (reply == json!({"outcome":"preflight_ready"}))
                    .then(|| ResultCode::Reply("preflight_ready".into()))
            }
        ),
        ResultCode::Reply(_)
    )
}

pub(super) fn invoke(
    executable: &Path,
    input: &Value,
    deadline: Instant,
    write_lease: Option<BorrowedFd<'_>>,
    mut cancelled: impl FnMut() -> ResultOf<bool>,
    parse: impl FnOnce(&[u8]) -> Option<ResultCode>,
) -> ResultCode {
    use ResultCode::*;
    let mut input = input.to_string().into_bytes();
    input.push(b'\n');
    match cancelled() {
        Ok(false) => {}
        Ok(true) => return BeforeStart("cancelled"),
        Err(_) => return BeforeStart("interrupted"),
    }
    if Instant::now() >= deadline {
        return BeforeStart("timed_out");
    }
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(lease) = write_lease {
        let fd = lease.as_raw_fd();
        // SAFETY: the lock fd is live through spawn. fcntl is async-signal-safe;
        // clearing CLOEXEC in the child lets the kernel keep the flock held
        // through adapter exit even if the parent server dies first.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let Ok(mut child) = command.spawn() else {
        return BeforeStart("failed");
    };
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return stop(child, "interrupted");
    };
    if !nonblocking(&stdin) || !nonblocking(&stdout) || !nonblocking(&stderr) {
        return stop(child, "interrupted");
    }
    let (mut stdin, mut stdout, mut stderr) = (Some(stdin), Some(stdout), Some(stderr));
    let mut sent = 0;
    let mut out = Vec::new();
    let (mut out_limit, mut err_limit) = (4096, 16 * 1024);
    loop {
        let reason = match cancelled() {
            Ok(true) => Some("cancelled"),
            Err(_) => Some("interrupted"),
            Ok(false) if Instant::now() >= deadline => Some("timed_out"),
            _ => None,
        };
        if let Some(state) = reason {
            drop(stdin);
            return stop(child, state);
        }
        if let Some(pipe) = stdin.as_mut() {
            match pipe.write(&input[sent..]) {
                Ok(n) => {
                    sent += n;
                    if sent == input.len() {
                        stdin = None;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => {
                    drop(stdin);
                    return stop(child, "interrupted");
                }
            }
        }
        if drain(&mut stdout, &mut out_limit, |b| out.extend_from_slice(b)).is_err()
            || drain(&mut stderr, &mut err_limit, |_| {}).is_err()
        {
            drop(stdin);
            return stop(child, "interrupted");
        }
        if stdin.is_none() && stdout.is_none() && stderr.is_none() {
            // Don't reap while descendants may still hold inherited pipes.
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return Stopped("interrupted");
                    }
                    return parse(&out).unwrap_or(Stopped("interrupted"));
                }
                Ok(None) => {}
                Err(_) => return stop(child, "interrupted"),
            }
        }
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(15)),
        );
    }
}

//! Process-local diagnostics. Never log paths, IDs, payloads or error text.
use serde_json::{json, Value};
use std::io::{self, Write};
use std::sync::Mutex;

struct Counter {
    total: u64,
    last: &'static str,
}

pub struct Failures(&'static str, Mutex<Counter>);

impl Failures {
    const fn new(op: &'static str) -> Self {
        Self(op, Mutex::new(Counter { total: 0, last: "" }))
    }

    pub fn record(&self, err: io::Error) {
        let class = match err.raw_os_error() {
            Some(libc::ENOSPC) => "ENOSPC",
            Some(libc::EROFS) => "EROFS",
            Some(libc::EACCES | libc::EPERM) => "permission",
            _ if err.kind() == io::ErrorKind::InvalidData => "invalid_data",
            _ => "io",
        };
        let mut c = self.1.lock().unwrap_or_else(|e| e.into_inner());
        c.total += 1;
        // Avoid a log storm when every event fails. Count every failure.
        if class != c.last || c.total.is_power_of_two() {
            c.last = class;
            let _ = writeln!(io::stderr().lock(),
                "WARN routewise.storage op={} error={} total={}", self.0, class, c.total);
        }
    }

    fn total(&self) -> u64 {
        self.1.lock().unwrap_or_else(|e| e.into_inner()).total
    }
}

pub static SESSION_READ: Failures = Failures::new("session_read");
pub static SESSION_WRITE: Failures = Failures::new("session_write");
pub static JOURNAL_WRITE: Failures = Failures::new("journal_write");
pub static JOURNAL_PRUNE: Failures = Failures::new("journal_prune");

static PROBE: Failures = Failures::new("disk_probe");
static DISK: Mutex<(&str, u64)> = Mutex::new(("unknown", 0));
const GIB: u128 = 1 << 30;

fn capacity(path: &std::path::Path) -> io::Result<(u128, u128)> {
    use std::os::unix::ffi::OsStrExt;
    // On a fresh install var/ may not exist yet. Probe its nearest existing parent.
    for dir in path.ancestors() {
        let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
        let name = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        let mut buf = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: name is NUL-terminated; statvfs initializes buf on success.
        if unsafe { libc::statvfs(name.as_ptr(), buf.as_mut_ptr()) } == 0 {
            let stat = unsafe { buf.assume_init() };
            let size = stat.f_frsize as u128;
            if size == 0 || stat.f_blocks == 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok((stat.f_bavail as u128 * size, stat.f_blocks as u128 * size));
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn observe(sample: io::Result<(u128, u128)>) {
    let state = match sample {
        Ok((free, total)) if free <= GIB || free <= total / 20 => "low",
        Ok(_) => "ok",
        Err(e) => {
            PROBE.record(e);
            "unknown"
        }
    };
    let mut disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    if state != disk.0 {
        if state == "low" {
            disk.1 += 1;
            let _ = writeln!(io::stderr().lock(),
                "WARN routewise.storage disk=low threshold=1GiB_or_5pct total={}", disk.1);
        } else if state == "ok" && disk.0 == "low" {
            let _ = writeln!(io::stderr().lock(), "INFO routewise.storage disk=recovered");
        }
        disk.0 = state;
    }
}

pub async fn monitor() {
    loop {
        let sample = tokio::task::spawn_blocking(|| capacity(&crate::persistence::paths::var_dir())).await;
        observe(sample.unwrap_or_else(|_| Err(io::ErrorKind::Other.into())));
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

pub fn health() -> Value {
    let (state, alerts) = *DISK.lock().unwrap_or_else(|e| e.into_inner());
    json!({
        "disk_state": state,
        "disk_alerts_total": alerts,
        "disk_probe_errors_total": PROBE.total(),
        "session_read_errors_total": SESSION_READ.total(),
        "session_write_errors_total": SESSION_WRITE.total(),
        "journal_write_errors_total": JOURNAL_WRITE.total(),
        "journal_prune_errors_total": JOURNAL_PRUNE.total(),
    })
}

#[cfg(test)]
#[test]
fn disk_alarm() {
    assert_eq!(health()["disk_state"], "unknown");
    assert_eq!(health()["disk_alerts_total"], 0);
    let dir = tempfile::tempdir().unwrap();
    let (_, total) = capacity(dir.path()).unwrap();
    assert_eq!(capacity(&dir.path().join("new")).unwrap().1, total);
    observe(Ok((GIB + 1, 10 * GIB)));
    assert_eq!(health()["disk_state"], "ok");
    observe(Ok((GIB, 10 * GIB)));
    assert_eq!(health()["disk_state"], "low");
    observe(Ok((476 << 20, 23985 << 20)));
    assert_eq!(health()["disk_alerts_total"], 1);
    observe(Ok((2 * GIB + 1, 40 * GIB)));
    assert_eq!(health()["disk_state"], "ok");
    observe(Ok((2 * GIB, 40 * GIB)));
    assert_eq!(health()["disk_alerts_total"], 2);
    observe(Err(io::ErrorKind::PermissionDenied.into()));
    assert_eq!(health()["disk_state"], "unknown");
    assert_eq!(health()["disk_probe_errors_total"], 1);
}

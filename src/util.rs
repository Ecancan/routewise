//! Small shared helpers: time, hashing, randomness, Python-compatible JSON
//! rendering and number formatting, atomic 0600 file writes, logging.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the epoch as a float (Python `time.time()`).
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Whole seconds since the epoch (Python `int(time.time())`).
pub fn now_i() -> i64 {
    now() as i64
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex(&digest)
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    getrandom::getrandom(&mut buf).expect("operating system RNG unavailable");
    buf
}

/// `uuid.uuid4().hex` equivalent: 32 random lowercase hex characters.
pub fn uuid_hex() -> String {
    let mut b = random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    hex(&b)
}

/// `secrets.token_urlsafe(n)`.
pub fn token_urlsafe(n: usize) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(n))
}

/// Constant-time string comparison (`hmac.compare_digest`).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

// ------------------------------------------------------------------ JSON helpers

pub static NULL: Value = Value::Null;

/// `obj.get(key)` that tolerates non-objects (returns `null`).
pub fn get<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&NULL)
}

pub fn get_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub fn str_or<'a>(v: &'a Value, key: &str, default: &'a str) -> &'a str {
    get_str(v, key).unwrap_or(default)
}

/// Python truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A real JSON number (booleans excluded, as `isinstance(x, (int, float))` minus bool).
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Shallow merge `{**base, **extra}` of two objects.
pub fn merged(base: &Value, extra: Vec<(&str, Value)>) -> Value {
    let mut m = base.as_object().cloned().unwrap_or_default();
    for (k, v) in extra {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

pub fn round_to(x: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    let r = (x * p).round() / p;
    // Python uses banker's-free correct rounding of the decimal repr; this is close enough
    // for display values and keeps -0.0 out of the output.
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

pub fn f64v(x: f64) -> Value {
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// `json.dumps(value, ensure_ascii=..., sort_keys=...)` with Python's default separators.
/// Used where the exact text feeds a hash, so ids stay compatible with the Python service.
pub fn py_dumps(v: &Value, ensure_ascii: bool, sort_keys: bool) -> String {
    let mut out = String::new();
    write_py(v, ensure_ascii, sort_keys, &mut out);
    out
}

fn write_py(v: &Value, ascii: bool, sort: bool, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
                out.push_str(&py_float_repr(f));
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => write_py_str(s, ascii, out),
        Value::Array(a) => {
            out.push('[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py(item, ascii, sort, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut keys: Vec<&String> = o.keys().collect();
            if sort {
                keys.sort();
            }
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_str(k, ascii, out);
                out.push_str(": ");
                write_py(&o[k.as_str()], ascii, sort, out);
            }
            out.push('}');
        }
    }
}

fn write_py_str(s: &str, ascii: bool, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ascii && (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python `repr(float)`.
pub fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if f == f.trunc() && f.abs() < 1e16 {
        return format!("{:.1}", f);
    }
    let s = format!("{}", f);
    if s.contains('e') || f.abs() >= 1e16 || (f != 0.0 && f.abs() < 1e-4) {
        // Python switches to exponent notation for these magnitudes.
        let e = format!("{:e}", f);
        let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        return format!(
            "{}e{}{:02}",
            mant,
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        );
    }
    s
}

/// Python `format(x, "g")`: 6 significant digits, trailing zeros stripped.
pub fn fmt_g(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    let precision = 6i32;
    let exp = format!("{:.*e}", (precision - 1) as usize, x);
    let (mant, e) = exp.split_once('e').unwrap_or((&exp, "0"));
    let e: i32 = e.parse().unwrap_or(0);
    if e < -4 || e >= precision {
        let mant = strip_zeros(mant);
        format!("{}e{}{:02}", mant, if e < 0 { '-' } else { '+' }, e.abs())
    } else {
        let decimals = (precision - 1 - e).max(0) as usize;
        strip_zeros(&format!("{:.*}", decimals, x))
    }
}

fn strip_zeros(s: &str) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s.to_string()
    }
}

/// Python `format(x, ".0%")`.
pub fn fmt_pct0(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

// ------------------------------------------------------------------ files

/// Atomic JSON write with mode 0600 (tempfile in the same directory, fsync, rename).
pub fn atomic_json(path: &Path, value: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".into()) + "\n";
    atomic_write(path, text.as_bytes(), true)
}

#[cfg(test)]
thread_local! {
    pub static WRITE_FAULT: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

#[test]
fn expired_write_preserves_existing_journal() {
    let path = std::env::temp_dir().join(uuid_hex());
    fs::write(&path, b"existing").unwrap();
    let result = atomic_write_until(&path, b"late", false, Some(std::time::Instant::now()));
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    assert!(result.is_err());
    assert_eq!(bytes, b"existing");
}

pub fn atomic_write(path: &Path, data: &[u8], private_dir: bool) -> std::io::Result<()> {
    atomic_write_until(path, data, private_dir, None)
}

pub fn atomic_write_until(path: &Path, data: &[u8], private_dir: bool, deadline: Option<std::time::Instant>) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent)?;
        if private_dir {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".{}{}", name, uuid_hex()));
    use std::os::unix::fs::OpenOptionsExt;
    // Never clean up someone else's file on a failed exclusive create.
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let result = (|| {
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        #[cfg(test)]
        if let Some(errno) = WRITE_FAULT.with(|v| v.take()) {
            f.write_all(&data[..data.len() / 2])?;
            return Err(std::io::Error::from_raw_os_error(errno));
        }
        f.write_all(data)?;
        f.sync_all()?;
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// `tmp = path.with_suffix(".tmp"); tmp.write_text(...); tmp.replace(path)`.
pub fn replace_write(path: &Path, data: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data)?;
    if let Some(mode) = mode {
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    }
    fs::rename(&tmp, path)
}

pub fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buf is a valid writable buffer of the given length; gethostname writes a
    // NUL-terminated name (possibly truncated) and never more than `len` bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// `shutil.which`.
pub fn which(name: &str) -> Option<String> {
    if name.contains('/') {
        return is_executable(Path::new(name)).then(|| name.to_string());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Collapse whitespace like `" ".join(text.split())`.
pub fn squash_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// First `n` characters (Python slicing is by code point, not byte).
pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Logging in the Python service's `asctime name message` shape.
pub fn log(level: &str, name: &str, message: &str) {
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    if level == "DEBUG" && std::env::var_os("ROUTEWISE_DEBUG").is_none() {
        return;
    }
    eprintln!("{} {} {}", ts, name, message);
}

#[macro_export]
macro_rules! info {
    ($name:expr, $($arg:tt)*) => { $crate::util::log("INFO", $name, &format!($($arg)*)) };
}
#[macro_export]
macro_rules! warn {
    ($name:expr, $($arg:tt)*) => { $crate::util::log("WARNING", $name, &format!($($arg)*)) };
}
#[macro_export]
macro_rules! debug {
    ($name:expr, $($arg:tt)*) => { $crate::util::log("DEBUG", $name, &format!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn g_format_matches_python() {
        assert_eq!(fmt_g(1.0), "1");
        assert_eq!(fmt_g(0.5), "0.5");
        assert_eq!(fmt_g(1234.5), "1234.5");
        assert_eq!(fmt_g(1234567.0), "1.23457e+06");
        assert_eq!(fmt_g(0.00001), "1e-05");
        assert_eq!(fmt_g(0.15), "0.15");
        assert_eq!(fmt_g(72.4), "72.4");
    }

    #[test]
    fn py_dumps_matches_python() {
        let v = json!({"b": [1, 2.5, "ı"], "a": null});
        assert_eq!(
            py_dumps(&v, false, false),
            "{\"b\": [1, 2.5, \"ı\"], \"a\": null}"
        );
        assert_eq!(
            py_dumps(&v, true, true),
            "{\"a\": null, \"b\": [1, 2.5, \"\\u0131\"]}"
        );
        assert_eq!(py_dumps(&json!(1.0), true, false), "1.0");
    }

    #[test]
    fn percent_format() {
        assert_eq!(fmt_pct0(0.333), "33%");
        assert_eq!(fmt_pct0(0.0), "0%");
    }
}

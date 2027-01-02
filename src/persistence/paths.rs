//! Single source of truth for every on-disk location the router touches.
//!
//! The state locations (`var/`, `~/.config/routewise`, `$HERMES_HOME`) are the
//! same ones the pre-0.4 Python service used, so upgrades keep every file.
//! The project root is found from `ROUTEWISE_ROOT`, else by walking up from the
//! executable (then the working directory) to the checkout that contains
//! `data/routes.example.json`.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn home() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

const LEGACY_ENV: &[(&str, &str)] = &[
    ("ROUTEWISE_API_KEY", "JEV_AUTO_API_KEY"),
    ("ROUTEWISE_GO_CONSOLE", "JEV_GO_CONSOLE"),
];

/// `ROUTEWISE_*` wins; the pre-rename `JEV_*` spelling is still honoured.
pub fn env_var(name: &str) -> Option<String> {
    if let Ok(v) = env::var(name) {
        return Some(v);
    }
    let legacy = LEGACY_ENV
        .iter()
        .find(|(new, _)| *new == name)
        .map(|(_, old)| old.to_string())
        .or_else(|| {
            name.strip_prefix("ROUTEWISE_")
                .map(|rest| format!("JEV_ROUTER_{}", rest))
        });
    legacy.and_then(|l| env::var(l).ok())
}

fn prefer(new: PathBuf, old: PathBuf) -> PathBuf {
    if !new.exists() && old.exists() {
        old
    } else {
        new
    }
}

pub fn hermes_home() -> PathBuf {
    env::var_os("HERMES_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".hermes"))
}

fn xdg_config() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
}

pub fn config_dir() -> PathBuf {
    let base = xdg_config();
    prefer(base.join("routewise"), base.join("jev-router"))
}

fn looks_like_root(dir: &Path) -> bool {
    dir.join("data/routes.example.json").is_file()
}

pub fn repo_root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(root) = env::var_os("ROUTEWISE_ROOT") {
            return PathBuf::from(root);
        }
        let mut starts = Vec::new();
        if let Ok(exe) = env::current_exe() {
            starts.push(exe.canonicalize().unwrap_or(exe));
        }
        if let Ok(cwd) = env::current_dir() {
            starts.push(cwd);
        }
        for start in &starts {
            for dir in start.ancestors() {
                if looks_like_root(dir) {
                    return dir.to_path_buf();
                }
            }
        }
        env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    })
    .clone()
}

/// Where very old installs kept machine files, next to the former Python modules.
fn legacy_package_dir() -> PathBuf {
    repo_root().join("src").join("routewise")
}

/// Tracked defaults: `routes.example.json` and the React dashboard build.
pub fn data_dir() -> PathBuf {
    repo_root().join("data")
}

pub fn var_dir() -> PathBuf {
    env_var("ROUTEWISE_VAR_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("var"))
}

pub fn routes_file() -> PathBuf {
    maybe_var("routes.json", "ROUTEWISE_CONFIG")
}

pub fn routes_example() -> PathBuf {
    data_dir().join("routes.example.json")
}

pub fn dashboard_dir() -> PathBuf {
    data_dir().join("dashboard")
}

pub fn dashboard_index() -> PathBuf {
    dashboard_dir().join("index.html")
}

pub fn dashboard_host() -> PathBuf {
    maybe_var("dashboard-host.json", "ROUTEWISE_DASHBOARD_HOST")
}

pub fn matrix_json() -> PathBuf {
    maybe_var("capability_matrix.json", "ROUTEWISE_MATRIX")
}

pub fn matrix_markdown() -> PathBuf {
    matrix_json().with_extension("md")
}

pub fn state_dir() -> PathBuf {
    let hh = hermes_home();
    if env::var_os("HERMES_HOME").is_some()
        || ["routewise-token", "jev-auto-token"]
            .iter()
            .any(|n| hh.join(n).exists())
    {
        return hh;
    }
    config_dir()
}

pub fn orchestration_runs_file() -> PathBuf {
    state_dir().join("routewise-dag.sqlite3")
}

pub(crate) fn factory_state_dir() -> PathBuf {
    state_dir().join("factory-pilot")
}

pub(crate) fn factory_projects_file() -> Option<PathBuf> {
    env::var_os("ROUTEWISE_FACTORY_PROJECTS").map(PathBuf::from)
}

pub(crate) fn factory_credentials_file() -> Option<PathBuf> {
    env::var_os("ROUTEWISE_FACTORY_CREDENTIALS").map(PathBuf::from)
}

pub(crate) fn factory_connections_file() -> Option<PathBuf> {
    env::var_os("ROUTEWISE_FACTORY_CONNECTIONS").map(PathBuf::from)
}

pub(crate) fn factory_test_policies_file() -> Option<PathBuf> {
    env::var_os("ROUTEWISE_FACTORY_TEST_POLICIES").map(PathBuf::from)
}

pub fn client_tokens_file() -> PathBuf {
    state_dir().join("routewise-clients.json")
}

pub fn ledger_file() -> PathBuf {
    let s = state_dir();
    prefer(
        s.join("routewise-usage.sqlite3"),
        s.join("jev-auto-usage.sqlite3"),
    )
}

pub fn token_file() -> PathBuf {
    let s = state_dir();
    prefer(s.join("routewise-token"), s.join("jev-auto-token"))
}

/// Env file holding `ROUTEWISE_API_KEY` (and optionally API keys): `$HERMES_HOME/.env` when
/// that layout is in use, otherwise `<config dir>/env`. Routewise never needs Hermes to read it.
pub fn env_file() -> PathBuf {
    let s = state_dir();
    let name = if s == hermes_home() { ".env" } else { "env" };
    s.join(name)
}

pub fn session_state() -> PathBuf {
    env_var("ROUTEWISE_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| config_dir().join("sessions.json"))
}

pub fn credentials_store() -> PathBuf {
    config_dir().join("credentials.json")
}

pub fn auth_health_cache() -> PathBuf {
    config_dir().join("auth_health.json")
}

pub fn opencode_config() -> PathBuf {
    xdg_config().join("opencode").join("opencode.json")
}

/// `env_var` wins; otherwise `var_dir()/name`, falling back (read-only) to the
/// pre-restructure location next to the former Python modules when only that exists.
pub fn maybe_var(name: &str, env_name: &str) -> PathBuf {
    if let Some(over) = env_var(env_name).filter(|v| !v.is_empty()) {
        return PathBuf::from(over);
    }
    let path = var_dir().join(name);
    if path.exists() {
        return path;
    }
    let legacy = legacy_package_dir().join(name);
    if legacy.exists() {
        legacy
    } else {
        path
    }
}

pub fn ensure_var_dir() -> PathBuf {
    let path = var_dir();
    let _ = std::fs::create_dir_all(&path);
    path
}

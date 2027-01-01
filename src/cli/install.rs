//! `routewise install`: register the provider with Hermes and/or OpenCode
//! without changing defaults, plus the local-token setup it relies on.

use crate::{
    persistence::paths,
    upstream::proc,
    {util},
};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub const PORT: u16 = 8766;

/// Keep the private installation file separate from panel-issued client keys.
pub fn setup_token() -> Result<(), String> {
    let token_file = paths::token_file();
    let io = |e: std::io::Error| e.to_string();
    if !token_file.exists() {
        if let Some(parent) = token_file.parent() {
            fs::create_dir_all(parent).map_err(io)?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&token_file)
            .map_err(io)?;
        writeln!(f, "{}", util::token_urlsafe(36)).map_err(io)?;
    } else if fs::read_to_string(&token_file).map_err(io)?.trim().is_empty() {
        return Err("Empty installation token".into());
    }
    fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600)).map_err(io)?;
    println!("Private installation file ready; use dashboard API Keys for client access");
    Ok(())
}

pub fn main(argv: &[String]) -> i32 {
    let hermes = argv.iter().any(|a| a == "--hermes");
    let opencode = argv.iter().any(|a| a == "--opencode");
    if let Some(bad) = argv.iter().find(|a| *a != "--hermes" && *a != "--opencode") {
        eprintln!("routewise install: error: unrecognized arguments: {}", bad);
        return 2;
    }
    if !hermes && !opencode {
        eprintln!("usage: routewise install [--hermes] [--opencode]\nroutewise install: error: Choose --hermes, --opencode, or both");
        return 2;
    }
    match run(hermes, opencode) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("routewise install: {}", e);
            1
        }
    }
}

fn run(hermes: bool, opencode: bool) -> Result<(), String> {
    setup_token()?;
    let root = paths::repo_root();
    let io = |e: std::io::Error| e.to_string();
    if hermes {
        let dest = paths::hermes_home()
            .join("plugins")
            .join("model-providers")
            .join("routewise");
        fs::create_dir_all(&dest).map_err(io)?;
        for name in ["__init__.py", "plugin.yaml"] {
            fs::copy(
                root.join("integrations/hermes/routewise").join(name),
                dest.join(name),
            )
            .map_err(io)?;
        }
        let alias = json!({"provider": "routewise", "model": "auto",
                           "base_url": format!("http://127.0.0.1:{}/v1", PORT), "key_env": "ROUTEWISE_API_KEY"});
        let exe = util::which("hermes").ok_or("hermes CLI not found")?;
        let alias = util::py_dumps(&alias, true, false);
        let out = proc::run(proc::Spec::new(
            &exe,
            &["config", "set", "model.aliases.hermes-auto", &alias],
            60.0,
        ))
        .map_err(|_| "hermes config set failed".to_string())?;
        if !out.success() {
            return Err("hermes config set failed".into());
        }
        println!("Hermes: /model hermes-auto (default unchanged)");
    }
    if opencode {
        let path = paths::opencode_config();
        let mut cfg = if path.exists() {
            serde_json::from_str::<Value>(&fs::read_to_string(&path).map_err(io)?)
                .map_err(|e| e.to_string())?
        } else {
            json!({})
        };
        let obj = cfg
            .as_object_mut()
            .ok_or("OpenCode config is not a JSON object")?;
        let providers = obj.entry("providers").or_insert_with(|| json!({}));
        let providers = providers
            .as_object_mut()
            .ok_or("OpenCode providers is not an object")?;
        providers.insert(
            "routewise".into(),
            json!({
                "name": "Routewise", "package": "@opencode/ai/providers/openai-compatible",
                "settings": {"baseURL": format!("http://127.0.0.1:{}/v1", PORT),
                             "apiKey": "{env:ROUTEWISE_API_KEY}"},
                "models": {"auto": {"modelID": "auto", "name": "Auto",
                                    "attachment": true,
                                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                                    "capabilities": {"tools": true, "input": ["text", "image"], "output": ["text"]},
                                    "limit": {"context": 100000, "output": 8192}}},
            }),
        );
        // An earlier auto-switching plugin fights the provider model; leave unrelated plugins.
        let legacy = root
            .join("integrations/opencode")
            .to_string_lossy()
            .into_owned();
        if let Some(plugins) = obj.get_mut("plugins").and_then(Value::as_array_mut) {
            plugins.retain(|p| util::get_str(p, "package") != Some(legacy.as_str()));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())? + "\n";
        fs::write(&path, text).map_err(io)?;
        println!("OpenCode: routewise/auto (default unchanged)");
    }
    println!(
        "Start the local server: {}",
        root.join("scripts/serve.sh").display()
    );
    Ok(())
}

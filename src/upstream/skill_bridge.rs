//! Install the harness's skills for the Claude Code worker, on demand.
//!
//! When a skill is named and this host lacks it, Routewise asks the harness
//! for it (an ordinary `tool_calls` reply), writes it to the Claude Code skills
//! directory and hands Claude only the skill's name, never its content.
//! Understood harness tools: Hermes `skill_view` (JSON, linked files) and
//! OpenCode `skill` (`<skill_content>` text, SKILL.md only).

use crate::{{info, util, warn}, persistence::paths};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

const LOG: &str = "routewise.skill_bridge";
pub const CALL_PREFIX: &str = "rwskill_";
const MARKER: &str = ".routewise";
const BATCH: usize = 8;
const MAX_MENTIONS: usize = 5;

fn arg_for(tool: &str) -> Option<&'static str> {
    match tool {
        "skill_view" => Some("name"),
        "skill" => Some("id"),
        _ => None,
    }
}

struct Res {
    name: Regex,
    opencode: Regex,
    block: Regex,
    hermes_line: Regex,
    opencode_entry: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        name: Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}$").expect("regex"),
        opencode: Regex::new(
            r#"(?s)<skill_content name="[^"]*">\n(?:# Skill: [^\n]*\n\n)?(.*?)\n\nBase directory for this skill: "#,
        )
        .expect("regex"),
        block: Regex::new(r"(?s)<available_skills>(.*?)</available_skills>").expect("regex"),
        hermes_line: Regex::new(r"(?m)^\s*- ([a-z0-9][a-z0-9._-]*):[ \t]*(.*)$").expect("regex"),
        opencode_entry: Regex::new(
            r"<id>([^<]+)</id>\s*<name>[^<]*</name>\s*<description>([^<]*)</description>",
        )
        .expect("regex"),
    })
}

fn root(wcfg: &Value) -> PathBuf {
    let dir = util::str_or(wcfg, "skills_dir", "");
    if dir.is_empty() {
        paths::home().join(".claude").join("skills")
    } else {
        expand_user(dir)
    }
}

pub fn expand_user(p: &str) -> PathBuf {
    if p == "~" {
        paths::home()
    } else if let Some(rest) = p.strip_prefix("~/") {
        paths::home().join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// `category/name` -> `name`; anything unsafe as a directory name -> "".
fn short(name: &Value) -> String {
    let s = match name {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let last = s
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    if res().name.is_match(&last) {
        last
    } else {
        String::new()
    }
}

fn installed(root: &Path, name: &str) -> bool {
    if root.join(name).join("SKILL.md").is_file() {
        return true;
    }
    let synced = root.join("synced");
    fs::read_dir(&synced)
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.path().join(name).join("SKILL.md").is_file())
        })
        .unwrap_or(false)
}

fn text(message: &Value) -> String {
    match util::get(message, "content") {
        Value::Array(parts) => parts
            .iter()
            .filter(|p| util::get_str(p, "type") == Some("text"))
            .map(|p| util::str_or(p, "text", "").to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn hermes_result(message: &Value) -> Option<Value> {
    let t = text(message);
    let data = serde_json::Deserializer::from_str(t.trim_start())
        .into_iter::<Value>()
        .next()?
        .ok()?;
    (data.is_object() && util::truthy(util::get(&data, "success"))).then_some(data)
}

fn opencode_body(message: &Value) -> Option<String> {
    let t = text(message);
    let body = res()
        .opencode
        .captures(t.trim_start())
        .map(|c| c[1].trim().to_string())
        .unwrap_or_default();
    (!body.is_empty()).then_some(body)
}

/// tool_call_id -> (skill name, file path or "", skill tool name).
fn calls(messages: &[Value]) -> HashMap<String, (String, String, String)> {
    let mut out = HashMap::new();
    for m in messages {
        for call in util::get(m, "tool_calls").as_array().into_iter().flatten() {
            let func = util::get(call, "function");
            let tool = util::str_or(func, "name", "");
            let Some(arg) = arg_for(tool) else { continue };
            let raw = match util::get(func, "arguments") {
                Value::String(s) if !s.is_empty() => s.clone(),
                Value::Null => "{}".into(),
                Value::String(_) => "{}".into(),
                _ => continue,
            };
            let Ok(args) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if !args.is_object() {
                continue;
            }
            let name = short(util::get(&args, arg));
            if !name.is_empty() {
                let path = if tool == "skill_view" {
                    match util::get(&args, "file_path") {
                        Value::String(s) => s.clone(),
                        v if !util::truthy(v) => String::new(),
                        v => v.to_string(),
                    }
                } else {
                    String::new()
                };
                let id = util::get_str(call, "id").unwrap_or("").to_string();
                out.insert(id, (name, path, tool.to_string()));
            }
        }
    }
    out
}

/// skill name -> description, from the harness's skill list in the system prompt.
fn known(messages: &[Value]) -> Vec<(String, String)> {
    let system = messages
        .iter()
        .filter(|m| matches!(util::str_or(m, "role", ""), "system" | "developer"))
        .map(text)
        .collect::<Vec<_>>()
        .join("\n");
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for block in res().block.captures_iter(&system) {
        let block = &block[1];
        for c in res().hermes_line.captures_iter(block) {
            if seen.insert(c[1].to_string()) {
                out.push((c[1].to_string(), c[2].trim().to_string()));
            }
        }
        for c in res().opencode_entry.captures_iter(block) {
            let key = short(&json!(c[1].trim()));
            if !key.is_empty() && seen.insert(key.clone()) {
                out.push((key, c[2].trim().to_string()));
            }
        }
    }
    out
}

fn frontmatter(content: &str, name: &str, description: Option<&str>) -> String {
    if content.trim_start().starts_with("---") {
        return content.to_string();
    }
    let desc = description.filter(|d| !d.is_empty()).unwrap_or(name);
    format!(
        "---\nname: {}\ndescription: {}\n---\n\n{}\n",
        name,
        util::py_dumps(&json!(desc), false, false),
        content.trim()
    )
}

fn deepest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|a| a.exists())
        .and_then(|a| a.canonicalize().ok())
}

/// Write one file of a Routewise-owned skill; never touches other skills.
fn write(root: &Path, name: &str, file_path: &str, content: &str) -> std::io::Result<()> {
    let folder = root.join(name);
    if folder.exists() && !folder.join(MARKER).is_file() {
        return Ok(());
    }
    let rel = Path::new(file_path);
    let target = folder.join(if file_path.is_empty() {
        "SKILL.md"
    } else {
        file_path
    });
    if rel.is_absolute()
        || rel.components().any(|c| matches!(c, Component::ParentDir))
        || target.file_name().and_then(|n| n.to_str()) == Some(MARKER)
    {
        return Ok(());
    }
    fs::create_dir_all(&folder)?;
    let marker = folder.join(MARKER);
    if !marker.exists() {
        fs::write(&marker, b"")?;
    }
    let base = folder.canonicalize()?;
    match deepest_existing(&target) {
        Some(existing)
            if existing.starts_with(&base)
                && (existing != base || target.parent() == Some(&folder) || !target.exists()) => {}
        _ => return Ok(()),
    }
    if target.exists()
        && target
            .canonicalize()
            .map(|t| !t.starts_with(&base) || t == base)
            .unwrap_or(true)
    {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let current = fs::read(&target)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    if current.as_deref() != Some(content) {
        fs::write(&target, content)?;
        info!(
            LOG,
            "skill installed: {}/{}",
            name,
            if file_path.is_empty() {
                "SKILL.md"
            } else {
                file_path
            }
        );
    }
    Ok(())
}

/// Known skills named in the latest user message.
fn mentioned(messages: &[Value], known: &[(String, String)]) -> Vec<String> {
    let latest = messages
        .iter()
        .rev()
        .find(|m| util::get_str(m, "role") == Some("user"))
        .map(text)
        .unwrap_or_default()
        .to_lowercase();
    let mut found = Vec::new();
    for (name, _) in known {
        let n = regex::escape(name);
        let pattern = if name.contains('-') {
            format!(r"(?<![\w./-])/?{}(?![\w-])", n)
        } else {
            format!(r"(?<!\S)/{n}(?![\w/-])|\b{n} skill|\bskill {n}\b", n = n)
        };
        if fancy_regex::Regex::new(&pattern)
            .ok()
            .and_then(|re| re.is_match(&latest).ok())
            .unwrap_or(false)
        {
            found.push(name.clone());
        }
    }
    found.truncate(MAX_MENTIONS);
    found
}

fn request(wanted: &[(String, String)], tool: &str) -> Value {
    let arg = arg_for(tool).unwrap_or("name");
    let calls: Vec<Value> = wanted
        .iter()
        .take(BATCH)
        .map(|(name, path)| {
            let mut args = Map::new();
            args.insert(arg.into(), json!(name));
            if !path.is_empty() && tool == "skill_view" {
                args.insert("file_path".into(), json!(path));
            }
            json!({"id": format!("{}{}", CALL_PREFIX, &util::uuid_hex()[..20]), "type": "function",
                   "function": {"name": tool, "arguments": util::py_dumps(&Value::Object(args), true, false)}})
        })
        .collect();
    json!({"id": format!("chatcmpl-rw-{}", util::uuid_hex()), "object": "chat.completion",
           "created": util::now_i(), "model": "auto",
           "choices": [{"index": 0, "message": {"role": "assistant", "content": null, "tool_calls": calls},
                        "finish_reason": "tool_calls"}],
           // Only this locally constructed reply bypasses inference. Never infer it from a call ID.
           "_local_no_inference": true,
           "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}})
}

/// The history as Claude should see it: skill names only (deterministic across turns).
fn strip(
    messages: &[Value],
    calls: &HashMap<String, (String, String, String)>,
    root: &Path,
) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut fetched: Vec<(usize, Vec<String>)> = Vec::new();
    let mut last_user: Option<usize> = None;
    for m in messages {
        let tool_calls = util::get(m, "tool_calls")
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !tool_calls.is_empty()
            && tool_calls
                .iter()
                .all(|c| util::str_or(c, "id", "").starts_with(CALL_PREFIX))
        {
            for c in &tool_calls {
                let name = calls
                    .get(util::str_or(c, "id", ""))
                    .map(|t| t.0.clone())
                    .unwrap_or_default();
                if let (false, Some(lu)) = (name.is_empty(), last_user) {
                    if installed(root, &name) {
                        let idx = match fetched.iter().position(|(i, _)| *i == lu) {
                            Some(i) => i,
                            None => {
                                fetched.push((lu, Vec::new()));
                                fetched.len() - 1
                            }
                        };
                        if !fetched[idx].1.contains(&name) {
                            fetched[idx].1.push(name);
                        }
                    }
                }
            }
            continue;
        }
        let call_id = match util::get(m, "tool_call_id") {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        let role = util::str_or(m, "role", "");
        if role == "tool" && call_id.starts_with(CALL_PREFIX) {
            continue;
        }
        let mut m = m.clone();
        if role == "tool" {
            if let Some((name, _, _)) = calls.get(&call_id) {
                if installed(root, name) {
                    m = util::merged(&m, vec![(
                        "content",
                        json!(format!("[skill '{}' is installed on this machine; load it with your Skill tool]", name)),
                    )]);
                }
            }
        }
        if role == "user" {
            last_user = Some(out.len());
        }
        out.push(m);
    }
    for (i, names) in fetched {
        let note = format!(
            "\n\n[Skills installed on this machine for this request (use your Skill tool): {}]",
            names.join(", ")
        );
        let content = util::get(&out[i], "content").clone();
        let new_content = match content {
            Value::Array(mut parts) => {
                parts.push(json!({"type": "text", "text": note}));
                Value::Array(parts)
            }
            Value::String(s) => json!(format!("{}{}", s, note)),
            _ => json!(note),
        };
        out[i] = util::merged(&out[i], vec![("content", new_content)]);
    }
    out
}

/// `(reply, body)`: a reply asks the harness for missing skills instead of running Claude.
pub fn prepare(body: &Value, wcfg: &Value) -> (Option<Value>, Value) {
    if !wcfg.get("install_skills").map(util::truthy).unwrap_or(true) {
        return (None, body.clone());
    }
    let messages: Vec<Value> = util::get(body, "messages")
        .as_array()
        .cloned()
        .unwrap_or_default();
    let root = root(wcfg);
    let calls = calls(&messages);
    let offered: HashSet<String> = util::get(body, "tools")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| util::get_str(util::get(t, "function"), "name").map(str::to_string))
        .collect();
    let tool = ["skill_view", "skill"]
        .into_iter()
        .find(|t| offered.contains(*t));
    let known = known(&messages);
    let describe = |name: &str| {
        known
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, d)| d.as_str())
    };
    let result: std::io::Result<(Option<Value>, Value)> = (|| {
        let mut linked: Vec<(String, Vec<String>)> = Vec::new();
        for m in &messages {
            if util::get_str(m, "role") != Some("tool") {
                continue;
            }
            let Some((name, path, kind)) = calls.get(util::str_or(m, "tool_call_id", "")) else {
                continue;
            };
            if kind == "skill" {
                if let Some(body_text) = opencode_body(m) {
                    write(
                        &root,
                        name,
                        "",
                        &frontmatter(&body_text, name, describe(name)),
                    )?;
                }
                continue;
            }
            let Some(data) = hermes_result(m) else {
                continue;
            };
            if util::truthy(util::get(&data, "is_binary"))
                || util::truthy(util::get(&data, "dedup"))
            {
                continue;
            }
            let Some(content) = util::get_str(&data, "content") else {
                continue;
            };
            let mut content = content.to_string();
            if path.is_empty() {
                if let Some(dir) = data.get("skill_dir").filter(|d| util::truthy(d)) {
                    let dir = dir
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| dir.to_string());
                    content = content.replace(&dir, &root.join(name).to_string_lossy());
                }
                if let Some(files) = util::get(&data, "linked_files").as_object() {
                    let list: Vec<String> = files
                        .values()
                        .filter_map(Value::as_array)
                        .flatten()
                        .filter_map(|f| f.as_str().map(str::to_string))
                        .collect();
                    linked.retain(|(n, _)| n != name);
                    linked.push((name.clone(), list));
                }
                content = frontmatter(&content, name, describe(name));
            }
            write(&root, name, path, &content)?;
        }
        if let Some(tool) = tool {
            let asked: HashSet<(String, String)> = calls
                .values()
                .map(|(n, p, _)| (n.clone(), p.clone()))
                .collect();
            let tried: HashSet<String> = asked
                .iter()
                .filter(|(_, p)| p.is_empty())
                .map(|(n, _)| n.clone())
                .collect();
            let mut names: Vec<String> = Vec::new();
            // dict.fromkeys(...) over call order then mentions; HashMap order differs from Python's
            // insertion order, so sort call names for a deterministic request.
            let mut call_names: Vec<String> = calls.values().map(|(n, _, _)| n.clone()).collect();
            call_names.sort();
            for n in call_names.into_iter().chain(mentioned(&messages, &known)) {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            let mut wanted: Vec<(String, String)> = names
                .into_iter()
                .filter(|n| !tried.contains(n) && !installed(&root, n))
                .map(|n| (n, String::new()))
                .collect();
            if tool == "skill_view" {
                for (n, files) in &linked {
                    if !root.join(n).join(MARKER).is_file() {
                        continue;
                    }
                    for f in files {
                        if !asked.contains(&(n.clone(), f.clone()))
                            && !root.join(n).join(f).is_file()
                        {
                            wanted.push((n.clone(), f.clone()));
                        }
                    }
                }
            }
            if !wanted.is_empty() {
                return Ok((Some(request(&wanted, tool)), body.clone()));
            }
        }
        let stripped = strip(&messages, &calls, &root);
        Ok((
            None,
            util::merged(body, vec![("messages", Value::Array(stripped))]),
        ))
    })();
    match result {
        Ok(r) => r,
        Err(e) => {
            warn!(LOG, "skill install failed ({:?})", e.kind());
            (None, body.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wcfg(dir: &Path) -> Value {
        json!({"install_skills": true, "skills_dir": dir.to_string_lossy()})
    }

    #[test]
    fn asks_for_a_mentioned_missing_skill_then_installs_it() {
        let dir = tempfile::tempdir().unwrap();
        let system = "<available_skills>\n- ponytail-mode: lazy dev\n</available_skills>";
        let body = json!({
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": "use /ponytail-mode please"}],
            "tools": [{"type": "function", "function": {"name": "skill_view"}}]
        });
        let (reply, _) = prepare(&body, &wcfg(dir.path()));
        let reply = reply.expect("asks the harness");
        let call = &reply["choices"][0]["message"]["tool_calls"][0];
        assert_eq!(call["function"]["name"], "skill_view");
        let id = call["id"].as_str().unwrap().to_string();
        let result = json!({"success": true, "content": "Be lazy."}).to_string();
        let body2 = json!({
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": "use /ponytail-mode please"},
                {"role": "assistant", "content": null, "tool_calls": [call]},
                {"role": "tool", "tool_call_id": id, "content": result}
            ],
            "tools": [{"type": "function", "function": {"name": "skill_view"}}]
        });
        let (reply2, stripped) = prepare(&body2, &wcfg(dir.path()));
        assert!(reply2.is_none());
        let skill = std::fs::read_to_string(dir.path().join("ponytail-mode/SKILL.md")).unwrap();
        assert!(skill.starts_with("---\nname: ponytail-mode\ndescription: \"lazy dev\""));
        let msgs = stripped["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("ponytail-mode]"));
    }
}

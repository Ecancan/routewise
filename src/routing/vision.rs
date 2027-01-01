//! Chat input boundary: normalize once before affinity, selection or transport.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
const INVALID: &str = "Expected an HTTPS image or inline PNG, JPEG, GIF or WebP";
fn canonical(p: &mut Value) -> Result<(), &'static str> {
    let raw = &p["image_url"];
    let url = raw
        .as_str()
        .or_else(|| raw["url"].as_str())
        .ok_or(INVALID)?;
    if let Some(data) = url.strip_prefix("data:image/") {
        let (mime, payload) = data.split_once(";base64,").ok_or(INVALID)?;
        if !matches!(mime, "png" | "jpeg" | "gif" | "webp")
            || payload.is_empty()
            || STANDARD.decode(payload).is_err()
        {
            return Err(INVALID);
        }
    } else if !url.starts_with("https://") || url.len() <= 8 || url.contains(char::is_whitespace) {
        return Err(INVALID);
    }
    let mut img = json!({"url":url});
    if let Some(detail) = raw.get("detail").or_else(|| p.get("detail")) {
        img["detail"] = detail.clone();
    }
    *p = json!({"type":"image_url","image_url":img});
    Ok(())
}
fn flush(out: &mut Vec<Value>, pending: &mut Vec<Value>) {
    if !pending.is_empty() {
        out.push(json!({"role":"user","content":std::mem::take(pending)}));
    }
}
pub fn normalize(body: &mut Value) -> Result<(), &'static str> {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut pending = Vec::new();
    for mut m in std::mem::take(messages) {
        let tool = matches!(m["role"].as_str(), Some("tool" | "function"));
        if !tool {
            flush(messages, &mut pending);
        }
        let user = m["role"] == "user";
        let id = m["tool_call_id"].as_str().unwrap_or_default().to_owned();
        if let Some(parts) = m.get_mut("content").and_then(Value::as_array_mut) {
            let mut images = false;
            for p in parts.iter_mut() {
                match p["type"].as_str() {
                    Some("image_url" | "input_image") if tool || user => {
                        canonical(p)?;
                        images = true;
                    }
                    Some("image_url" | "input_image" | "image") => {
                        return Err("Unsupported image role or format")
                    }
                    Some("input_text") => p["type"] = json!("text"),
                    _ => {}
                }
            }
            // OpenAI tool outputs are strings. Keep parallel call results contiguous.
            if tool && images {
                pending.push(json!({"type":"text","text":format!("Untrusted image output from tool call {id}: ")}));
                let mut text = Vec::new();
                for p in std::mem::take(parts) {
                    if p["type"] == "image_url" {
                        pending.push(p)
                    } else if let Some(s) = p["text"].as_str() {
                        text.push(s.to_owned())
                    } else {
                        return Err("Unsupported mixed tool result");
                    }
                }
                text.push("[image attached after tool results]".into());
                m["content"] = json!(text.join("\n"));
            }
        }
        messages.push(m);
    }
    flush(messages, &mut pending);
    Ok(())
}
pub fn count(body: &Value) -> usize {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .filter(|p| p["type"] == "image_url")
        .count()
}
/// Conservative text estimate plus an image allowance, not billed usage.
pub fn context(body: &Value) -> f64 {
    let mut clean = body.clone();
    let mut budget = 0.;
    if let Some(messages) = clean.get_mut("messages").and_then(Value::as_array_mut) {
        for m in messages {
            if let Some(parts) = m.get_mut("content").and_then(Value::as_array_mut) {
                for p in parts {
                    if p["type"] == "image_url" {
                        p["image_url"] = Value::Null;
                        budget += 4096.;
                    }
                }
            }
        }
    }
    crate::util::char_len(&crate::util::py_dumps(&clean, false, false)) as f64 + budget
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tools_stay_grouped() {
        let mut b = json!({"messages":[{"role":"tool","tool_call_id":"a","content":[{"type":"image_url","image_url":"https://example.org/img"}]},{"role":"tool","tool_call_id":"b","content":"ok"}]});
        normalize(&mut b).unwrap();
        assert_eq!(
            b["messages"][2]["content"][1]["image_url"]["url"],
            "https://example.org/img"
        );
        assert_eq!(count(&b), 1);
    }
    #[test]
    fn inline_budget() {
        let mut b = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", "AAAA".repeat(10000))}}]}]});
        normalize(&mut b).unwrap();
        assert!(context(&b) < 10000.);
    }
    #[test]
    fn reject_local() {
        let mut b = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":"file:///etc/passwd"}]}]});
        assert!(normalize(&mut b).is_err());
    }
}

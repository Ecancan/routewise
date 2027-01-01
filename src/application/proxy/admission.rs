//! Blocking adapters stay on the dispatch thread until teardown. Never race a
//! detached transport against cancellation: only the queue wait is interruptible.
use super::{Failure, Kind, Sink};
use crate::application::orchestration_scheduler::{Agent, Operation, Outcome, Permit, Usage};
use serde_json::{json, Value};

pub(super) fn denied() -> Failure {
    let mut f = Failure::new("AdmissionDenied", Kind::Other, "Inference admission denied");
    f.status = Some(429);
    f
}
pub(super) fn open(agent: &Agent) -> Result<Operation, Failure> {
    agent.open(1).map_err(|_| denied())
}

pub(super) fn cap(body: &mut Value) -> Result<(), Failure> {
    if !body.is_object() {
        return Err(Failure::value("Expected chat object"));
    }
    if body["max_tokens"].is_null() && body["max_completion_tokens"].is_null() {
        body["max_tokens"] = json!(4096);
    }
    for k in ["max_tokens", "max_completion_tokens"] {
        if !body[k].is_null() && !body[k].as_u64().is_some_and(|v| v > 0) {
            return Err(Failure::value("Invalid token limit"));
        }
    }
    if body.get("n").is_some_and(|n| n != 1) {
        return Err(Failure::value("Only a single completion is supported"));
    }
    Ok(())
}

pub(super) fn reserve(body: &Value, provider: &str, covered: bool, row: &Value) -> Usage {
    let output = body["max_tokens"]
        .as_u64()
        .unwrap_or_default()
        .max(body["max_completion_tokens"].as_u64().unwrap_or_default());
    // Serialized bytes bound byte-level tokenization. Reserve framing and handle
    // image expansion and multi-turn workers separately from plain text chat.
    let mut tokens = (body.to_string().len() as u64)
        .saturating_add(256)
        .saturating_add(output);
    if super::vision::count(body) > 0 || matches!(provider, "claude-code" | "openai-codex") {
        tokens = tokens.max(row["context_length"].as_u64().unwrap_or(100_000))
    }
    let cost_microusd = if covered {
        0
    } else if let Some(rate) = row["max_usd_per_m"].as_f64().filter(|r| *r > 0.) {
        (rate * tokens as f64).ceil() as u64
    } else {
        1_000_000
    };
    Usage {
        tokens,
        cost_microusd,
    }
}
fn measured(u: &Value, bound: Usage) -> Usage {
    let prompt = u["prompt_tokens"].as_u64().or_else(|| {
        let mut total = u["input_tokens"].as_u64()?;
        for (a, b) in [
            ("cache_read_tokens", "cache_read_input_tokens"),
            ("cache_write_tokens", "cache_creation_input_tokens"),
        ] {
            total =
                total.saturating_add(u[a].as_u64().or_else(|| u[b].as_u64()).unwrap_or_default());
        }
        Some(total)
    });
    let output = u["completion_tokens"]
        .as_u64()
        .or_else(|| u["output_tokens"].as_u64());
    let tokens = u["total_tokens"]
        .as_u64()
        .or_else(|| Some(prompt?.saturating_add(output?)))
        .unwrap_or(bound.tokens);
    let cost_microusd = u["cost"]
        .as_f64()
        .or_else(|| u["cost"].as_str()?.parse().ok())
        .filter(|v| v.is_finite() && *v >= 0.)
        .map(|v| (v * 1e6).ceil() as u64)
        .unwrap_or(bound.cost_microusd);
    Usage {
        tokens,
        cost_microusd,
    }
}
pub(super) struct Send<'a> {
    permit: Permit<'a>,
    bound: Usage,
}
pub(super) fn begin<'a>(
    op: &'a mut Operation,
    sink: &Sink,
    provider: &str,
    bound: Usage,
) -> Result<Send<'a>, Failure> {
    let cancel = op.cancellation();
    let provider = if provider == "opencode-console" {
        "opencode-go"
    } else {
        provider
    };
    let mut permit = tokio::runtime::Handle::current().block_on(async {
        tokio::select! {biased;
        _=sink.closed()=>{cancel.cancel();Err(denied())},
        result=op.acquire(provider,bound)=>result.map_err(|_|denied())}
    })?;
    if sink.disconnected() {
        cancel.cancel();
    }
    permit.begin().map_err(|_| denied())?;
    Ok(Send { permit, bound })
}
impl Send<'_> {
    pub(super) fn finish(
        self,
        usage: Option<&Value>,
        err: Option<&Failure>,
        retry: bool,
    ) -> Result<(), Failure> {
        let outcome = if retry {
            Outcome::RetrySafe
        } else {
            Outcome::Terminal
        };
        let usage = usage.or_else(|| err.and_then(|e| e.usage.as_deref()));
        let actual = if retry && usage.is_none() {
            Usage::default()
        } else {
            measured(usage.unwrap_or(&Value::Null), self.bound)
        };
        let limited = err.is_some_and(|e| e.status == Some(429) && e.retry_after.is_some());
        self.permit
            .finish(outcome, actual, limited)
            .map_err(|_| denied())?;
        Ok(())
    }
}
pub(super) fn safe(e: &Failure) -> bool {
    e.kind == Kind::WorkerNotStarted
        || (e.kind == Kind::Http && matches!(e.status, Some(401 | 403 | 429)) && e.usage.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_dimensions_and_cache() {
        let b = Usage {
            tokens: 100,
            cost_microusd: 300,
        };
        assert_eq!(
            measured(&json!({"total_tokens":5,"cache_read_tokens":4}), b),
            Usage {
                tokens: 5,
                cost_microusd: 300
            }
        );
        assert_eq!(
            measured(&json!({"cost":0.0000015}), b),
            Usage {
                tokens: 100,
                cost_microusd: 2
            }
        );
    }
}

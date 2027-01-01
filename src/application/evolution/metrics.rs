//! Aggregate first-pass acceptance metrics grouped by provider/model/workload. No I/O.

use crate::util;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const DEFAULT_MIN_SAMPLE: i64 = 10;

struct Stats {
    accepted: i64,
    rejected: i64,
    positive: i64,
    unknown: i64,
    unattributed: i64,
    coverage: Option<f64>,
    rate: Option<f64>,
    sample: i64,
}

fn stats<'a>(rows: impl Iterator<Item = &'a Value>) -> Stats {
    let (mut a, mut r, mut p, mut u, mut un) = (0, 0, 0, 0, 0);
    for row in rows {
        match util::str_or(row, "label", "") {
            "accepted" => a += 1,
            "rejected_rework" => r += 1,
            "unknown" | "abstain" => u += 1,
            "unattributed" => un += 1,
            _ => {}
        }
        if util::truthy(util::get(row, "positive_reasoning")) {
            p += 1;
        }
    }
    let sample = a + r;
    let attributable = sample + u;
    Stats {
        accepted: a,
        rejected: r,
        positive: p,
        unknown: u,
        unattributed: un,
        coverage: (attributable > 0).then(|| sample as f64 / attributable as f64),
        rate: (sample > 0).then(|| a as f64 / sample as f64),
        sample,
    }
}

fn payload(s: &Stats, start: i64, end: i64) -> Value {
    json!({"accepted": s.accepted, "rejected_rework": s.rejected, "positive_reasoning": s.positive,
           "unknown": s.unknown, "unattributed": s.unattributed, "coverage": s.coverage,
           "first_pass_rate": s.rate, "window_start": start, "window_end": end})
}

fn key(r: &Value) -> (String, String, String) {
    let s = |k: &str| match util::get(r, k) {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    (s("provider"), s("model"), s("workload"))
}

pub fn compute_aggregate(
    rows: &[Value],
    ws: i64,
    we: i64,
    pws: i64,
    pwe: i64,
    min_sample: i64,
) -> Vec<Value> {
    let ts = |r: &Value| util::num(util::get(r, "answer_ts")).unwrap_or(0.0) as i64;
    let cur: Vec<&Value> = rows.iter().filter(|r| ws <= ts(r) && ts(r) < we).collect();
    let prior: Vec<&Value> = rows
        .iter()
        .filter(|r| pws <= ts(r) && ts(r) < pwe)
        .collect();
    let groups: BTreeSet<(String, String, String)> =
        cur.iter().chain(prior.iter()).map(|r| key(r)).collect();
    groups
        .into_iter()
        .map(|g| {
            let c = stats(cur.iter().copied().filter(|r| key(r) == g));
            let p = stats(prior.iter().copied().filter(|r| key(r) == g));
            let delta = match (c.rate, p.rate) {
                (Some(cr), Some(pr)) if c.sample >= min_sample && p.sample >= min_sample => {
                    Some(util::round_to((cr - pr) * 100.0, 1))
                }
                _ => None,
            };
            let mut row = payload(&c, ws, we);
            let m = row.as_object_mut().expect("object");
            let mut out = serde_json::Map::new();
            out.insert("provider".into(), json!(g.0));
            out.insert("model".into(), json!(g.1));
            out.insert("workload".into(), json!(g.2));
            out.extend(m.clone());
            out.insert("prior_window".into(), payload(&p, pws, pwe));
            out.insert("delta_pp".into(), json!(delta));
            out.insert("min_sample".into(), json!(min_sample));
            Value::Object(out)
        })
        .collect()
}

//! Subscription-pool model selection: capability x quota cost x subscription balance.
//! Pure scoring; every external input is passed in.

use crate::upstream::http::Failure;
use crate::util;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

pub const DAY: i64 = 86400;
pub const WINDOWS: [i64; 2] = [5 * 3600, 24 * 3600];

pub fn defaults() -> Value {
    json!({
        "target_share": {"openai-codex": 1.0 / 3.0, "anthropic": 1.0 / 3.0, "opencode-console": 1.0 / 3.0},
        "cost_weight": {"simple": 0.35, "moderate": 0.15, "hard": 0.03},
        "share_alpha": 0.6,
        "share_prior_tokens": 20000,
        "limit_used_soft": 0.6,
        "limit_used_hard": 0.95,
        "limit_alpha": 0.8,
        "pace_alpha": 0.15,
        "recency_window": 8,
        "recency_penalty": 0.03,
        "imputed_penalty": 0.05,
        "shortlist_size": 5,
        "per_subscription": 2,
    })
}

fn window_seconds(label: &str) -> Option<f64> {
    match label {
        "session" | "current session" | "5h" | "rolling window" => Some(5.0 * 3600.0),
        "weekly" | "current week" => Some(7.0 * 86400.0),
        "monthly" => Some(30.0 * 86400.0),
        _ => None,
    }
}

pub fn label(provider: &str) -> &str {
    match provider {
        "openai-codex" => "OpenAI Codex",
        "anthropic" => "Claude",
        "opencode-console" | "opencode-go" => "OpenCode Go",
        other => other,
    }
}

fn recent() -> &'static Mutex<VecDeque<(String, String)>> {
    static R: OnceLock<Mutex<VecDeque<(String, String)>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(VecDeque::with_capacity(32)))
}

/// Resolved pool settings (user `pool` over the defaults).
#[derive(Clone, Debug)]
pub struct Settings {
    pub raw: Value,
    /// target_share in configuration order.
    pub target_share: Vec<(String, f64)>,
    pub cost_weight: HashMap<String, f64>,
}

impl Settings {
    pub fn n(&self, key: &str) -> f64 {
        util::num(util::get(&self.raw, key)).unwrap_or(0.0)
    }

    pub fn providers(&self) -> Vec<String> {
        self.target_share.iter().map(|(p, _)| p.clone()).collect()
    }

    fn target(&self, provider: &str) -> f64 {
        self.target_share
            .iter()
            .find(|(p, _)| p == provider)
            .map(|(_, v)| *v)
            .unwrap_or(0.0)
    }
}

pub fn settings(cfg: &Value) -> Settings {
    let user = util::get(cfg, "pool");
    let mut merged = defaults();
    if let (Some(m), Some(u)) = (merged.as_object_mut(), user.as_object()) {
        for (k, v) in u {
            m.insert(k.clone(), v.clone());
        }
    }
    let share_src = match user.get("target_share") {
        Some(v) if util::truthy(v) => v.clone(),
        _ => defaults()["target_share"].clone(),
    };
    let target_share: Vec<(String, f64)> = share_src
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), util::num(v).unwrap_or(0.0)))
                .collect()
        })
        .unwrap_or_default();
    let mut cost_weight: HashMap<String, f64> = HashMap::new();
    for src in [&defaults()["cost_weight"], util::get(user, "cost_weight")] {
        for (k, v) in src.as_object().into_iter().flatten() {
            cost_weight.insert(k.clone(), util::num(v).unwrap_or(0.0));
        }
    }
    if let Some(m) = merged.as_object_mut() {
        let mut ts = Map::new();
        for (k, v) in &target_share {
            ts.insert(k.clone(), util::f64v(*v));
        }
        m.insert("target_share".into(), Value::Object(ts));
    }
    Settings {
        raw: merged,
        target_share,
        cost_weight,
    }
}

pub fn load_matrix(path: &Path) -> Result<Vec<Value>, Failure> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Failure::new("OSError", crate::upstream::http::Kind::Other, e.to_string()))?;
    let data: Value = serde_json::from_str(&text).map_err(|e| Failure::value(e.to_string()))?;
    data.get("models")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| Failure::new("KeyError", crate::upstream::http::Kind::Other, "'models'"))
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub provider: String,
    pub model: String,
    pub score: f64,
    pub quality: f64,
    pub quota_cost: f64,
    #[allow(dead_code)] // diagnostic, as in Python
    pub breakdown: Vec<(&'static str, f64)>,
}

impl Candidate {
    pub fn as_dict(&self) -> Value {
        json!({"provider": self.provider, "model": self.model, "score": util::round_to(self.score, 3)})
    }

    pub fn ident(&self) -> String {
        format!("{}::{}", self.provider, self.model)
    }
}

pub type Shares = Vec<(i64, HashMap<String, f64>)>;

/// rows: (ts, provider, model, input_tokens, output_tokens) for completed inference.
pub fn usage_shares(
    rows: &[(f64, String, String, f64, f64)],
    matrix: &[Value],
    now: f64,
    prior: f64,
    providers: &[String],
) -> Shares {
    let cost: HashMap<(String, String), f64> = matrix
        .iter()
        .map(|m| {
            (
                (
                    util::str_or(m, "provider", "").to_string(),
                    util::str_or(m, "model", "").to_string(),
                ),
                util::num(util::get(m, "quota_cost")).unwrap_or(0.5),
            )
        })
        .collect();
    let mut out = Vec::new();
    for window in WINDOWS {
        let mut used: HashMap<String, f64> = providers.iter().map(|p| (p.clone(), prior)).collect();
        for (ts, provider, model, tin, tout) in rows {
            if let Some(u) = used.get_mut(provider) {
                if *ts >= now - window as f64 {
                    let weight = 0.25
                        + cost
                            .get(&(provider.clone(), model.clone()))
                            .copied()
                            .unwrap_or(0.5);
                    *u += (tin + 4.0 * tout) * weight;
                }
            }
        }
        let total: f64 = used.values().sum();
        let total = if total == 0.0 { 1.0 } else { total };
        out.push((
            window,
            providers
                .iter()
                .map(|p| (p.clone(), used[p] / total))
                .collect(),
        ));
    }
    out
}

pub fn share_at(shares: &Shares, window: i64) -> Option<&HashMap<String, f64>> {
    shares.iter().find(|(w, _)| *w == window).map(|(_, m)| m)
}

/// Real limit windows -> (max_used_fraction, max_pace).
pub fn window_pressure(windows: Option<&Value>, now: f64) -> (f64, f64) {
    let (mut max_used, mut max_pace) = (0.0f64, 0.0f64);
    for w in windows.and_then(Value::as_array).into_iter().flatten() {
        let Some(used) = util::get(w, "used_percent")
            .as_f64()
            .or_else(|| util::get_str(w, "used_percent").and_then(|s| s.parse().ok()))
        else {
            continue;
        };
        let used = (used / 100.0).clamp(0.0, 1.0);
        max_used = max_used.max(used);
        let label = match util::get(w, "label") {
            Value::String(s) => s.trim().to_lowercase(),
            other => other.to_string().trim().to_lowercase(),
        };
        let reset = util::get(w, "reset_at");
        let reset = util::num(reset).or_else(|| reset.as_str().and_then(|s| s.parse().ok()));
        if let (Some(length), Some(reset_at)) =
            (window_seconds(&label), reset.filter(|r| *r != 0.0))
        {
            let remaining = (reset_at - now).max(0.0);
            let elapsed = (1.0 - remaining / length).clamp(0.1, 1.0);
            max_pace = max_pace.max(used / elapsed);
        }
    }
    (max_used, max_pace)
}

pub(crate) fn pool_family_ok(provider: &str, model: &str) -> bool {
    // A custom gateway serves whatever its operator configured, any vendor included.
    if crate::upstream::custom::is_custom_id(provider) {
        return true;
    }
    let low = model.to_lowercase();
    let bare = low.split_once('/').map(|(_, b)| b).unwrap_or(&low);
    if low.contains("claude") && provider != "anthropic" {
        return false;
    }
    if (bare.starts_with("gpt-") || low.contains("/gpt-") || low.contains("chatgpt"))
        && provider != "openai-codex"
    {
        return false;
    }
    true
}

/// Missing or malformed capability metadata must never authorize image input.
pub fn supports_vision(row: &Value) -> bool {
    row.get("vision").and_then(Value::as_bool) == Some(true)
}

pub(crate) fn hard_limited(settings: &Settings, used: f64) -> bool {
    used >= settings.n("limit_used_hard")
}

/// Quota-cost weight while the Budget route toggle (`budget_enabled`) is on:
/// the ranking may give up at most this much benchmark quality for a cheaper
/// model, so the cheapest adequate option wins instead of the best one.
pub const BUDGET_COST_WEIGHT: f64 = 0.5;

/// Every eligible Candidate, best first.
pub fn rank(
    workload: &str,
    difficulty: &str,
    matrix: &[Value],
    needs_vision: bool,
    cfg: &Value,
    shares: &Shares,
    limits: &Map<String, Value>,
    available: &dyn Fn(&str) -> bool,
    now: f64,
) -> Vec<Candidate> {
    let s = settings(cfg);
    let pool: HashSet<String> = s.providers().into_iter().collect();
    let difficulty = if s.cost_weight.contains_key(difficulty) {
        difficulty
    } else {
        "moderate"
    };
    let cost_weight = if util::truthy(util::get(cfg, "budget_enabled")) {
        BUDGET_COST_WEIGHT
    } else {
        s.cost_weight.get(difficulty).copied().unwrap_or(0.15)
    };
    let window = s.n("recency_window").max(0.0) as usize;
    let recent: Vec<(String, String)> = recent()
        .lock()
        .map(|r| {
            let v: Vec<_> = r.iter().cloned().collect();
            let start = v.len().saturating_sub(window);
            // Python's list[-0:] is the whole list.
            if window == 0 {
                v
            } else {
                v[start..].to_vec()
            }
        })
        .unwrap_or_default();
    let mut share_pen: HashMap<String, f64> = HashMap::new();
    let mut limit_pen: HashMap<String, f64> = HashMap::new();
    let mut excluded: HashSet<String> = HashSet::new();
    for provider in &pool {
        let overs: Vec<f64> = shares
            .iter()
            .map(|(_, by_p)| {
                (by_p.get(provider).copied().unwrap_or(0.0) - s.target(provider)).max(0.0)
            })
            .collect();
        let mean = if overs.is_empty() {
            0.0
        } else {
            overs.iter().sum::<f64>() / overs.len() as f64
        };
        share_pen.insert(provider.clone(), s.n("share_alpha") * mean);
        let (used, pace) = window_pressure(limits.get(provider), now);
        if hard_limited(&s, used) || !available(provider) {
            excluded.insert(provider.clone());
        }
        limit_pen.insert(
            provider.clone(),
            s.n("limit_alpha") * (used - s.n("limit_used_soft")).max(0.0)
                + s.n("pace_alpha") * (pace.min(3.0) - 1.0).max(0.0),
        );
    }
    let mut ranked = Vec::new();
    for row in matrix {
        let provider = util::str_or(row, "provider", "");
        let model = util::str_or(row, "model", "");
        if needs_vision && !supports_vision(row) {
            continue;
        }
        if !pool.contains(provider) || excluded.contains(provider) {
            continue;
        }
        if !row.get("available").map(util::truthy).unwrap_or(true) {
            continue;
        }
        if !pool_family_ok(provider, model) {
            continue;
        }
        let q = util::get(row, "quality");
        let quality = util::num(util::get(q, workload))
            .or_else(|| util::num(util::get(q, "general")))
            .unwrap_or(0.4);
        let quota_cost = util::num(util::get(row, "quota_cost")).unwrap_or(0.5);
        let recency = s.n("recency_penalty")
            * recent
                .iter()
                .filter(|(p, m)| p == provider && m == model)
                .count() as f64;
        let imputed = util::get(row, "imputed")
            .as_array()
            .map(|a| a.iter().any(|w| w.as_str() == Some(workload)))
            .unwrap_or(false);
        let uncertain = if imputed { s.n("imputed_penalty") } else { 0.0 };
        let parts = vec![
            ("quality", quality),
            ("cost", -cost_weight * quota_cost),
            ("share", -share_pen[provider]),
            ("limit", -limit_pen[provider]),
            ("recency", -recency),
            ("imputed", -uncertain),
        ];
        let score = parts.iter().map(|(_, v)| v).sum();
        ranked.push(Candidate {
            provider: provider.into(),
            model: model.into(),
            score,
            quality,
            quota_cost,
            breakdown: parts
                .into_iter()
                .map(|(k, v)| (k, util::round_to(v, 3)))
                .collect(),
        });
    }
    // Stable sort, best first (Python sort(reverse=True) keeps equal items in order).
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    ranked
}

pub fn shortlist(ranked: &[Candidate], cfg: &Value) -> Vec<Candidate> {
    let s = settings(cfg);
    let per_max = s.n("per_subscription") as usize;
    let size = s.n("shortlist_size") as usize;
    let mut picked = Vec::new();
    let mut per: HashMap<&str, usize> = HashMap::new();
    for cand in ranked {
        let count = per.entry(cand.provider.as_str()).or_insert(0);
        if *count >= per_max {
            continue;
        }
        *count += 1;
        picked.push(cand.clone());
        if picked.len() >= size {
            break;
        }
    }
    picked
}

pub fn describe(cand: &Candidate, workload: &str, shares: &Shares) -> String {
    let lbl = label(&cand.provider);
    let load = share_at(shares, DAY)
        .and_then(|m| m.get(&cand.provider))
        .map(|share| format!("; {} share of last 24h use {}", lbl, util::fmt_pct0(*share)))
        .unwrap_or_default();
    format!(
        "{} subscription; {} benchmark percentile {:.2}; relative quota cost {:.2}{}; router score {:.2}",
        lbl, workload, cand.quality, cand.quota_cost, load, cand.score
    )
}

/// Profile pools name models as client-facing `provider/model` IDs; a candidate is
/// identified by its matrix row (`provider`, `model`), where the model may itself
/// contain a slash (e.g. `openrouter/google/gemma-...`).
pub fn pool_members(ids: &[String]) -> Vec<(String, String)> {
    ids.iter()
        .filter_map(|id| {
            id.split_once('/')
                .map(|(provider, model)| (provider.to_string(), model.to_string()))
        })
        .collect()
}

/// Speed of a matrix row for latency-first ranking (the `auto-fast` strategy):
/// measured latency when the matrix carries it, otherwise a quota-cost proxy.
pub fn speed_score(row: Option<&Value>, quota_cost: f64) -> f64 {
    row.and_then(|r| util::num(util::get(r, "latency_ms")))
        .map_or(1.0 / (1.0 + quota_cost.max(0.0)), |ms| {
            1000.0 / (1000.0 + ms.max(0.0))
        })
}

/// Fastest eligible member of a quick-action pool, or `None` when nothing in the
/// pool qualified. Equal speeds keep the quality ranking order.
pub fn quick_pick(
    ranked: &[Candidate],
    matrix: &[Value],
    members: &[(String, String)],
) -> Option<Candidate> {
    let row = |c: &Candidate| {
        matrix.iter().find(|r| {
            util::str_or(r, "provider", "") == c.provider && util::str_or(r, "model", "") == c.model
        })
    };
    let mut best: Option<(f64, &Candidate)> = None;
    for cand in ranked
        .iter()
        .filter(|c| members.iter().any(|(p, m)| *p == c.provider && *m == c.model))
    {
        let speed = speed_score(row(cand), cand.quota_cost);
        if best.is_none_or(|(b, _)| speed > b) {
            best = Some((speed, cand));
        }
    }
    best.map(|(_, c)| c.clone())
}

pub fn remember(provider: &str, model: &str) {
    if let Ok(mut r) = recent().lock() {
        if r.len() == 32 {
            r.pop_front();
        }
        r.push_back((provider.to_string(), model.to_string()));
    }
}

/// Seconds to bench a credential after a quota error, from Retry-After or a reset hint.
pub fn backoff_from_error(err: &Failure, default: f64) -> f64 {
    if let Some(ra) = &err.retry_after {
        let ra = ra.trim();
        if !ra.is_empty() && ra.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(v) = ra.parse::<f64>() {
                return v.max(60.0);
            }
        }
    }
    static RES: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (hm, h, m) = RES.get_or_init(|| {
        (
            Regex::new(r"(?i)in\s+(\d+)\s*h(?:ours?)?\s*(\d+)\s*m").expect("regex"),
            Regex::new(r"(?i)in\s+(\d+)\s*h(?:ours?)?\b").expect("regex"),
            Regex::new(r"(?i)in\s+(\d+)\s*m(?:in(?:ute)?s?)?\b").expect("regex"),
        )
    });
    let text = &err.message;
    let num = |s: &str| s.parse::<f64>().unwrap_or(0.0);
    if let Some(c) = hm.captures(text) {
        return (num(&c[1]) * 3600.0 + num(&c[2]) * 60.0).max(60.0);
    }
    if let Some(c) = h.captures(text) {
        return (num(&c[1]) * 3600.0).max(60.0);
    }
    if let Some(c) = m.captures(text) {
        return (num(&c[1]) * 60.0).max(60.0);
    }
    default
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix() -> Vec<Value> {
        vec![
            json!({"provider": "openai-codex", "model": "gpt-a", "quality": {"coding": 0.9, "general": 0.8}, "quota_cost": 0.9}),
            json!({"provider": "openai-codex", "model": "gpt-b", "quality": {"coding": 0.7, "general": 0.6}, "quota_cost": 0.2}),
            json!({"provider": "anthropic", "model": "claude-x", "quality": {"coding": 0.85}, "quota_cost": 0.5}),
            json!({"provider": "opencode-go", "model": "claude-fake", "quality": {"coding": 0.99}, "quota_cost": 0.1}),
        ]
    }

    fn cfg() -> Value {
        json!({"pool": {"target_share": {"openai-codex": 0.5, "anthropic": 0.25, "opencode-go": 0.25}}})
    }

    #[test]
    fn vision_filters_before_ranking_and_failover() {
        let mut rows = matrix();
        rows[0]["vision"] = json!("true");
        rows[1]["vision"] = json!(true);
        rows[2]["vision"] = json!(false);
        let ranked = rank("coding", "hard", &rows, true, &cfg(), &Vec::new(),
                          &Map::new(), &|_| true, 0.0);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].model, "gpt-b");
        assert!(!supports_vision(&json!({})));
    }

    #[test]
    fn ranks_and_enforces_family_rule() {
        let ranked = rank(
            "coding",
            "hard",
            &matrix(),
            false,
            &cfg(),
            &Vec::new(),
            &Map::new(),
            &|_| true,
            0.0,
        );
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].model, "gpt-a");
        assert!(ranked.iter().all(|c| c.model != "claude-fake"));
    }

    #[test]
    fn exhausted_provider_is_excluded() {
        let mut limits = Map::new();
        limits.insert(
            "openai-codex".into(),
            json!([{"label": "weekly", "used_percent": 99}]),
        );
        let ranked = rank(
            "coding",
            "moderate",
            &matrix(),
            false,
            &cfg(),
            &Vec::new(),
            &limits,
            &|_| true,
            0.0,
        );
        assert!(ranked.iter().all(|c| c.provider != "openai-codex"));
    }

    #[test]
    fn shortlist_caps_per_subscription() {
        let mut c = cfg();
        c["pool"]["per_subscription"] = json!(1);
        let ranked = rank(
            "coding",
            "hard",
            &matrix(),
            false,
            &c,
            &Vec::new(),
            &Map::new(),
            &|_| true,
            0.0,
        );
        let short = shortlist(&ranked, &c);
        assert_eq!(short.len(), 2);
    }

    #[test]
    fn budget_toggle_weighs_quota_cost_more() {
        let rows = vec![
            json!({"provider": "openai-codex", "model": "gpt-best", "quality": {"general": 0.95}, "quota_cost": 0.95}),
            json!({"provider": "opencode-go", "model": "glm-flash", "quality": {"general": 0.70}, "quota_cost": 0.10}),
        ];
        let mut c = cfg();
        // Off: quality decides, the best model wins despite its quota cost.
        let ranked = rank("general", "moderate", &rows, false, &c, &Vec::new(), &Map::new(), &|_| true, 0.0);
        assert_eq!(ranked[0].model, "gpt-best");
        // On: the cheapest model whose quality is within reach wins.
        c["budget_enabled"] = json!(true);
        let ranked = rank("general", "moderate", &rows, false, &c, &Vec::new(), &Map::new(), &|_| true, 0.0);
        assert_eq!(ranked[0].model, "glm-flash");
    }

    #[test]
    fn quick_pick_takes_fastest_member_of_the_quick_pool_only() {
        let rows = vec![
            json!({"provider": "openai-codex", "model": "gpt-a", "quality": {"general": 0.9}, "quota_cost": 0.9}),
            json!({"provider": "opencode-go", "model": "glm-5.3-flash", "quality": {"general": 0.26}, "quota_cost": 0.06}),
            json!({"provider": "opencode-go", "model": "deepseek-v4.1-flash", "quality": {"general": 0.24}, "quota_cost": 0.02}),
            json!({"provider": "opencode-go", "model": "qwen3.8-flash", "quality": {"general": 0.65}, "quota_cost": 0.18}),
        ];
        let c = cfg();
        let ranked = rank("general", "simple", &rows, false, &c, &Vec::new(), &Map::new(), &|_| true, 0.0);
        assert!(ranked.iter().any(|c| c.model == "gpt-a"));
        let members = pool_members(&[
            "opencode-go/glm-5.3-flash".into(),
            "opencode-go/deepseek-v4.1-flash".into(),
            "opencode-go/qwen3.8-flash".into(),
        ]);
        let pick = quick_pick(&ranked, &rows, &members).unwrap();
        assert_eq!(pick.model, "deepseek-v4.1-flash");
        // A measured latency overrides the cost proxy.
        let mut measured = rows.clone();
        measured[3]["latency_ms"] = json!(10);
        let pick = quick_pick(&ranked, &measured, &members).unwrap();
        assert_eq!(pick.model, "qwen3.8-flash");
        // Nothing from the pool qualified: the caller falls back to ordinary ranking.
        let absent = pool_members(&["opencode-go/not-served".into()]);
        assert!(quick_pick(&ranked, &rows, &absent).is_none());
        assert!(pool_members(&["missing-provider-slash".into()]).is_empty());
    }

    #[test]
    fn backoff_hints() {
        let f = Failure::runtime("Limit resets at 03:00 (in 1h 40m)");
        assert_eq!(backoff_from_error(&f, 900.0), 6000.0);
        let mut f = Failure::runtime("x");
        f.retry_after = Some("30".into());
        assert_eq!(backoff_from_error(&f, 900.0), 60.0);
    }

    #[test]
    fn shares_sum_to_one() {
        let providers = vec!["a".to_string(), "b".to_string()];
        let rows = vec![(100.0, "a".to_string(), "m".to_string(), 1000.0, 100.0)];
        let s = usage_shares(&rows, &[], 100.0, 20000.0, &providers);
        let day = share_at(&s, DAY).unwrap();
        assert!((day["a"] + day["b"] - 1.0).abs() < 1e-9);
        assert!(day["a"] > day["b"]);
    }
}

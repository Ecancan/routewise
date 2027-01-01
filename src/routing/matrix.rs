//! Capability matrix: native builder (port of `scripts/build_matrix.py`) and the
//! lazy, on-request refresh (port of `matrix_refresh.py`).
//!
//! Live availability probes went through Hermes's provider stack in Python;
//! the Rust builder always keeps the previous matrix's availability flags
//! (the `--no-probe` behaviour the service refresh already used).

use crate::upstream::http::Failure;
use crate::{
    routing::catalog,
    upstream::{codex, custom},
    access::credentials,
    persistence::paths,
    {util, warn},
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

const LOG: &str = "routewise.matrix";
pub const WORKLOADS: [&str; 9] = [
    "coding",
    "agentic",
    "science",
    "engineering",
    "multilingual",
    "finance",
    "legal",
    "medical",
    "general",
];
const OPENCODE_PROVIDERS: [&str; 2] = ["opencode-console", "opencode-go"];

/// model id as the subscription serves it -> OpenRouter benchmark permaslug(s).
fn subscriptions() -> Vec<(&'static str, Vec<(&'static str, Vec<&'static str>)>)> {
    vec![
        (
            "openai-codex",
            vec![
                ("gpt-6.2-sol", vec!["openai/gpt-6.2-sol-20261117"]),
                ("gpt-6.2-astra", vec!["openai/gpt-6.2-astra-20261117"]),
                ("gpt-6.1-terra", vec!["openai/gpt-6.1-terra-20261026"]),
                ("gpt-6.1-sol", vec!["openai/gpt-6.1-sol-20260929"]),
                ("gpt-6-astra", vec!["openai/gpt-6-astra-20260903"]),
                ("gpt-6-sol", vec!["openai/gpt-6-sol-20260922"]),
                ("gpt-6-luna", vec!["openai/gpt-6-luna-20260922"]),
                ("gpt-5.6-sol", vec!["openai/gpt-5.6-sol-20260709"]),
                ("gpt-5.6-terra", vec!["openai/gpt-5.6-terra-20260709"]),
                ("gpt-5.6-luna", vec!["openai/gpt-5.6-luna-20260709"]),
            ],
        ),
        (
            "anthropic",
            vec![
                (
                    "claude-opus-5-5",
                    vec!["anthropic/claude-opus-5.5-20260921"],
                ),
                (
                    "claude-sonnet-5-5",
                    vec!["anthropic/claude-sonnet-5.5-20260928"],
                ),
                (
                    "claude-sonnet-5",
                    vec!["anthropic/claude-sonnet-5-20260630"],
                ),
                (
                    "claude-haiku-5-5",
                    vec!["anthropic/claude-haiku-5.5-20261007"],
                ),
            ],
        ),
        (
            "opencode-console",
            vec![
                (
                    "opencode-go/gemini-4-argon",
                    vec!["google/gemini-4-argon-20261013"],
                ),
                ("opencode-go/grok-4.7", vec!["x-ai/grok-4.7-20260916"]),
                (
                    "opencode-go/glm-5.3",
                    vec!["z-ai/glm-5.3-20260816", "z-ai/glm-5.3"],
                ),
                (
                    "opencode-go/glm-5.3-flash",
                    vec!["z-ai/glm-5.3-flash-20260826", "z-ai/glm-5.3-flash"],
                ),
                ("opencode-go/kimi-k3", vec!["moonshotai/kimi-k3-20260715"]),
                (
                    "opencode-go/kimi-k3.1-pro",
                    vec!["moonshotai/kimi-k3.1-pro-20261023"],
                ),
                (
                    "opencode-go/kimi-k2.7-code",
                    vec!["moonshotai/kimi-k2.7-code-20260612"],
                ),
                ("opencode-go/qwen4-max", vec!["qwen/qwen4-max-20261115"]),
                (
                    "opencode-go/qwen3.8-max",
                    vec!["qwen/qwen3.8-max-20260902", "qwen/qwen3.8-max-20260803"],
                ),
                (
                    "opencode-go/qwen3.8-flash",
                    vec!["qwen/qwen3.8-flash-20260826"],
                ),
                (
                    "opencode-go/qwen3.7-plus",
                    vec!["qwen/qwen3.7-plus-20260602"],
                ),
                (
                    "opencode-go/minimax-m3",
                    vec!["minimax/minimax-m3-20260531"],
                ),
                (
                    "opencode-go/minimax-m3.1-flash",
                    vec!["minimax/minimax-m3.1-flash-20261019"],
                ),
                (
                    "opencode-go/mimo-v2.6-pro",
                    vec!["xiaomi/mimo-v2.6-pro-20260921"],
                ),
                (
                    "opencode-go/mimo-v2.6-flash",
                    vec!["xiaomi/mimo-v2.6-flash-20260921"],
                ),
                ("opencode-go/hy4", vec!["tencent/hy4-20261104"]),
                (
                    "opencode-go/hy4-preview",
                    vec!["tencent/hy4-preview-20260827"],
                ),
                (
                    "opencode-go/hy4-flash-free",
                    vec!["tencent/hy4-flash-20261116"],
                ),
                ("opencode-go/hy3", vec!["tencent/hy3-20260706"]),
                (
                    "opencode-go/step-5-preview",
                    vec!["stepfun/step-5-preview-20261008"],
                ),
                (
                    "opencode-go/beam-free",
                    vec!["reflection/beam-1.0-501b-a23b-20261016"],
                ),
                (
                    "opencode-go/deepseek-v4-pro",
                    vec![
                        "deepseek/deepseek-v4-pro-20260813",
                        "deepseek/deepseek-v4-pro-20260423",
                    ],
                ),
                (
                    "opencode-go/deepseek-v4.1-flash",
                    vec![
                        "deepseek/deepseek-v4.1-flash-20261017",
                        "deepseek/deepseek-v4.1-flash-20260910",
                    ],
                ),
            ],
        ),
    ]
}

type Subs = Vec<(String, Vec<(String, Vec<String>)>)>;

/// SUBSCRIPTIONS re-keyed for this machine's pool (OpenCode provider naming, pool membership).
fn pool_subscriptions() -> Subs {
    let names: Vec<String> = util::read_json(&paths::routes_file())
        .map(|cfg| {
            util::get(util::get(&cfg, "pool"), "subscriptions")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| util::get_str(s, "provider").map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let opencode = names
        .iter()
        .find(|n| OPENCODE_PROVIDERS.contains(&n.as_str()))
        .cloned()
        .unwrap_or_else(|| "opencode-console".into());
    let mut out = Vec::new();
    for (provider, models) in subscriptions() {
        let models: Vec<(String, Vec<String>)> = models
            .into_iter()
            .map(|(m, s)| (m.to_string(), s.into_iter().map(str::to_string).collect()))
            .collect();
        if provider == "opencode-console" && opencode == "opencode-go" {
            let bare = models
                .into_iter()
                .map(|(m, s)| (m.strip_prefix("opencode-go/").unwrap_or(&m).to_string(), s))
                .collect();
            out.push(("opencode-go".to_string(), bare));
        } else if !names.is_empty()
            && !names.iter().any(|n| n == provider)
            && provider != "opencode-console"
        {
            continue;
        } else {
            out.push((provider.to_string(), models));
        }
    }
    out
}

/// slug -> percentile in [0,1] within this benchmark population (ties share a rank).
pub fn percentiles(scores: &HashMap<String, f64>) -> HashMap<String, f64> {
    let mut values: Vec<f64> = scores.values().copied().collect();
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len();
    if n < 2 {
        return scores.keys().map(|k| (k.clone(), 0.5)).collect();
    }
    scores
        .iter()
        .map(|(slug, v)| {
            let below = values.iter().filter(|x| *x < v).count() as f64;
            let equal = values.iter().filter(|x| *x == v).count() as f64;
            (
                slug.clone(),
                (below + 0.5 * (equal - 1.0)) / (n as f64 - 1.0),
            )
        })
        .collect()
}

/// Fail closed on live OpenRouter monetary metadata.
pub fn is_free_text_model(model: &Value) -> bool {
    let id = util::str_or(model, "id", "");
    if id.is_empty() || id.starts_with("openrouter/") {
        return false;
    }
    let mods = util::get(util::get(model, "architecture"), "output_modalities");
    if !mods
        .as_array()
        .map(|a| a.iter().any(|m| m.as_str() == Some("text")))
        .unwrap_or(false)
    {
        return false;
    }
    let Some(prices) = util::get(model, "pricing").as_object() else {
        return false;
    };
    if !prices.contains_key("prompt") || !prices.contains_key("completion") {
        return false;
    }
    prices.values().all(|v| {
        let f = match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        matches!(f, Some(x) if x.is_finite() && x == 0.0)
    })
}

// Resolve only exact Codex identities. Batch/free variants can share a
// canonical slug with a differently priced endpoint.
fn link_codex(subs: &mut Subs, catalog: &Value) {
    let Some((_, rows)) = subs.iter_mut().find(|(p, _)| p == "openai-codex") else {
        return;
    };
    for (name, slugs) in rows {
        let id = format!("openai/{name}");
        let entry = catalog["data"].as_array().into_iter().flatten()
            .find(|m| m["id"] == id);
        if let Some(m) = entry {
            let slug = m["canonical_slug"].as_str()
                .filter(|s| catalog::strip_date(s) == id).unwrap_or(&id);
            *slugs = vec![slug.to_owned()];
        }
    }
}

/// `anthropic/claude-opus-5.6` -> `claude-opus-5-6` for opus/sonnet/haiku 5+ only
/// (plain ids: no `:batch`/`:free` variants, no retired 4.x families).
fn anthropic_model_name(id: &str) -> Option<String> {
    let name = id.strip_prefix("anthropic/")?;
    let rest = name.strip_prefix("claude-")?;
    let (family, version) = rest.split_once('-')?;
    if !matches!(family, "opus" | "sonnet" | "haiku") {
        return None;
    }
    let major = version.split('.').next()?.parse::<u32>().ok()?;
    let plain = version.chars().all(|c| c.is_ascii_digit() || c == '.');
    (major >= 5 && plain).then(|| format!("claude-{family}-{}", version.replace('.', "-")))
}

/// Add Anthropic models the live OpenRouter catalog lists but the static table lacks,
/// so a new release (e.g. Opus 5.6) joins the matrix without a code change.
fn discover_anthropic(subs: &mut Subs, catalog: &Value) {
    let Some((_, rows)) = subs.iter_mut().find(|(p, _)| p == "anthropic") else {
        return;
    };
    for m in catalog["data"].as_array().into_iter().flatten() {
        let Some(id) = m["id"].as_str() else { continue };
        let Some(name) = anthropic_model_name(id) else { continue };
        let slug = m["canonical_slug"].as_str()
            .filter(|s| catalog::strip_date(s) == id).unwrap_or(id).to_owned();
        match rows.iter_mut().find(|(n, _)| *n == name) {
            Some((_, slugs)) if slugs.is_empty() => *slugs = vec![slug],
            Some(_) => {}
            None => rows.push((name, vec![slug])),
        }
    }
}

fn exact_score(scores: &HashMap<String, f64>, slug: &str) -> Option<f64> {
    scores.get(slug).or_else(|| scores.get(&catalog::strip_date(slug))).copied()
}

fn refresh_codex_models(subs: &mut Subs) {
    let Some(pos) = subs.iter().position(|(p, _)| p == "openai-codex") else {
        return;
    };
    match codex::fetch_catalog("") {
        Ok(live) => {
            let known: HashMap<String, Vec<String>> = subs[pos].1.iter().cloned().collect();
            subs[pos].1 = live
                .keys()
                .filter(|k| !k.is_empty())
                .map(|name| (name.clone(), known.get(name).cloned().unwrap_or_default()))
                .collect();
        }
        Err(e) => {
            warn!(
                LOG,
                "Codex live catalog unavailable ({}); exclude stale candidates", e.type_name
            );
            subs[pos].1.clear();
        }
    }
}

// Keep provider namespaces and variants intact: benchmark normalization can
// conflate a free endpoint with a different paid model.
fn row_vision(
    index: &HashMap<&str, bool>,
    provider: &str,
    model: &str,
    slugs: &[String],
) -> bool {
    if provider == "openai-codex" {
        // Newly discovered Codex IDs may not have benchmark slugs yet.
        if let Some(&vision) = index.get(format!("openai/{model}").as_str()) {
            return vision;
        }
    } else if let Some(&vision) = index.get(model) {
        return vision;
    }
    slugs.iter().find_map(|slug| {
        index.get(slug.as_str())
            .or_else(|| index.get(catalog::strip_date(slug).as_str()))
            .copied()
    }).unwrap_or(false)
}

/// Build `capability_matrix.{json,md}` from live OpenRouter benchmarks and pricing.
pub fn build(key: &str) -> Result<Value, Failure> {
    if key.is_empty() {
        return Err(Failure::runtime(
            "OpenRouter key unavailable: benchmarks cannot be fetched",
        ));
    }
    let base = credentials::base_url(credentials::Api::OpenRouter);
    let mut bench: Vec<(&str, &str, &str, HashMap<String, f64>, usize)> = Vec::new();
    for workload in WORKLOADS {
        let (query, metric) = catalog::benchmark(workload);
        let payload = catalog::fetch(&format!("{base}/benchmarks?{query}"), key)?;
        let mut raw: HashMap<String, f64> = HashMap::new();
        for entry in util::get(&payload, "data").as_array().into_iter().flatten() {
            let slug = util::str_or(entry, "model_permaslug", "");
            if let (Some(score), false) = (util::num(util::get(entry, metric)), slug.is_empty()) {
                let e = raw.entry(slug.to_string()).or_insert(f64::NEG_INFINITY);
                *e = e.max(score);
            }
        }
        let pct = percentiles(&raw);
        let pop = raw.len();
        bench.push((workload, metric, query, pct, pop));
    }
    let mut pricing: HashMap<String, f64> = HashMap::new();
    let mut free_ids: BTreeSet<String> = BTreeSet::new();
    let models = catalog::fetch(&format!("{base}/models"), key)?;
    let mut vision = HashMap::new();
    let openrouter_caps: HashMap<&str, &Value> = models["data"].as_array().into_iter().flatten()
        .filter_map(|model| Some((model["id"].as_str()?, model))).collect();
    let openrouter_ids: Vec<String> = util::get(&models, "data")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| util::get_str(m, "id").map(str::to_string))
        .collect();
    for model in util::get(&models, "data").as_array().into_iter().flatten() {
        if let Some(id) = util::get_str(model, "id").filter(|id| !id.is_empty()) {
            vision.insert(id, catalog::accepts_images(model));
        }
        let (p, c) = catalog::price(model);
        if p.is_finite() && p >= 0.0 && c >= 0.0 {
            let id = util::str_or(model, "id", "").to_string();
            pricing.insert(id.clone(), (3.0 * p + c) / 4.0);
            if is_free_text_model(model) {
                free_ids.insert(id.clone());
                pricing.insert(id, 0.0);
            }
        }
    }
    let out_json = paths::matrix_json();
    let previous: HashMap<(String, String), Value> = util::read_json(&out_json)
        .and_then(|d| d.get("models").and_then(Value::as_array).cloned())
        .map(|rows| {
            rows.into_iter()
                .map(|m| {
                    (
                        (
                            util::str_or(&m, "provider", "").into(),
                            util::str_or(&m, "model", "").into(),
                        ),
                        m,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut subs = pool_subscriptions();
    refresh_codex_models(&mut subs);
    link_codex(&mut subs, &models);
    discover_anthropic(&mut subs, &models);
    if !free_ids.is_empty() {
        let pos = match subs.iter().position(|(p, _)| p == "openrouter") {
            Some(p) => p,
            None => {
                subs.push(("openrouter".into(), Vec::new()));
                subs.len() - 1
            }
        };
        for id in &free_ids {
            if !subs[pos].1.iter().any(|(m, _)| m == id) {
                subs[pos].1.push((id.clone(), vec![id.clone()]));
            }
        }
    }
    // Dashboard-defined custom APIs: their models, benchmark slugs and explicit prices.
    let routes_cfg = util::read_json(&paths::routes_file()).unwrap_or(Value::Null);
    let mut custom_price: HashMap<(String, String), f64> = HashMap::new();
    for (provider, model, slugs, price) in custom::matrix_models(&routes_cfg, &openrouter_ids) {
        if let Some(p) = price {
            custom_price.insert((provider.clone(), model.clone()), p);
        }
        match subs.iter().position(|(p, _)| *p == provider) {
            Some(i) => subs[i].1.push((model, slugs)),
            None => subs.push((provider, vec![(model, slugs)])),
        }
    }
    let mut rows: Vec<Value> = Vec::new();
    for (provider, models) in &subs {
        for (model, slugs) in models {
            let mut measured: Vec<(&str, f64)> = Vec::new();
            for (workload, _, _, pct, _) in &bench {
                let by_key: HashMap<String, f64> = pct
                    .iter()
                    .map(|(s, p)| (catalog::normalize_model_key(s), *p))
                    .collect();
                let hits: Vec<f64> = slugs
                    .iter()
                    .filter_map(|s| {
                        if provider == "openai-codex" {
                            exact_score(pct, s)
                        } else {
                            by_key.get(&catalog::normalize_model_key(s)).copied()
                        }
                    })
                    .collect();
                if let Some(best) = hits.into_iter().reduce(f64::max) {
                    measured.push((workload, best));
                }
            }
            let mean = (!measured.is_empty())
                .then(|| measured.iter().map(|(_, v)| v).sum::<f64>() / measured.len() as f64);
            let mut quality = Map::new();
            let mut imputed = Vec::new();
            for w in WORKLOADS {
                if let Some((_, v)) = measured.iter().find(|(mw, _)| *mw == w) {
                    quality.insert(w.into(), util::f64v(util::round_to(*v, 3)));
                } else {
                    quality.insert(
                        w.into(),
                        util::f64v(mean.map(|m| util::round_to(0.9 * m, 3)).unwrap_or(0.40)),
                    );
                    imputed.push(w);
                }
            }
            let price = custom_price
                .get(&(provider.clone(), model.clone()))
                .copied()
                .or_else(|| slugs.iter().find_map(|s| pricing.get(&catalog::strip_date(s)).copied()));
            let prev = previous.get(&(provider.clone(), model.clone()));
            let ok = prev
                .and_then(|p| p.get("available"))
                .map(util::truthy)
                .unwrap_or(true);
            let err = prev
                .map(|p| util::get(p, "probe_error").clone())
                .filter(|e| !e.is_null())
                .unwrap_or(json!(""));
            let mut row = json!({
                "provider": provider, "model": model, "available": ok, "probe_error": err,
                "vision": row_vision(&vision, provider, model, slugs),
                "benchmark_slugs": slugs, "quality": quality, "imputed": imputed,
                "blended_usd_per_m": price.map(|p| util::round_to(p, 4)),
            });
            if let Some(caps) = (provider == "openrouter").then(|| openrouter_caps.get(model.as_str())).flatten() {
                row["tools"] = json!(caps["supported_parameters"].as_array().is_some_and(|p| p.iter().any(|v| v == "tools")));
                for name in ["input_modalities", "output_modalities"] {
                    if caps["architecture"][name].is_array() {
                        row[name] = caps["architecture"][name].clone();
                    }
                }
                if let Some(limit) = caps["context_length"].as_u64() {
                    row["context_length"] = json!(limit);
                }
            }
            rows.push(row);
        }
    }
    let mut known: Vec<f64> = rows
        .iter()
        .filter_map(|r| util::num(&r["blended_usd_per_m"]))
        .filter(|p| *p != 0.0)
        .collect();
    known.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (lo, hi) = if known.is_empty() {
        (0.0, 1.0)
    } else {
        (known[0].ln(), known[known.len() - 1].ln())
    };
    let median = known.get(known.len() / 2).copied();
    for r in rows.iter_mut() {
        let is_free =
            r["provider"] == "openrouter" && free_ids.contains(r["model"].as_str().unwrap_or(""));
        // A custom model priced at 0 (e.g. a local server) burns no quota.
        let zero_cost = !is_free
            && custom::is_custom_id(r["provider"].as_str().unwrap_or(""))
            && util::num(&r["blended_usd_per_m"]) == Some(0.0);
        let blended = util::num(&r["blended_usd_per_m"]).filter(|p| *p != 0.0);
        let m = r.as_object_mut().expect("row object");
        m.insert("free".into(), json!(is_free));
        if zero_cost {
            m.insert("quota_cost".into(), json!(0.0));
            m.insert("cost_imputed".into(), json!(false));
        } else if is_free {
            m.insert("quota_cost".into(), json!(0.0));
            m.insert("cost_imputed".into(), json!(false));
        } else {
            let price = blended.or(median);
            let cost = match price {
                Some(p) if p != 0.0 && hi > lo => util::round_to((p.ln() - lo) / (hi - lo), 3),
                _ => 0.5,
            };
            m.insert("quota_cost".into(), util::f64v(cost));
            m.insert(
                "cost_imputed".into(),
                json!(m
                    .get("blended_usd_per_m")
                    .map(Value::is_null)
                    .unwrap_or(true)),
            );
        }
    }
    let mut benchmarks = Map::new();
    for (w, metric, query, _, pop) in &bench {
        benchmarks.insert(
            w.to_string(),
            json!({"metric": metric, "source": query, "population": pop}),
        );
    }
    let matrix = json!({"generated_at": util::now_i(), "workloads": WORKLOADS, "benchmarks": benchmarks, "models": rows});
    paths::ensure_var_dir();
    let io = |e: std::io::Error| Failure::new("OSError", crate::upstream::http::Kind::Other, e.to_string());
    std::fs::write(
        &out_json,
        serde_json::to_string_pretty(&matrix).unwrap_or_default() + "\n",
    )
    .map_err(io)?;
    std::fs::write(paths::matrix_markdown(), render_md(&matrix)).map_err(io)?;
    Ok(matrix)
}

pub fn render_md(matrix: &Value) -> String {
    let workloads: Vec<String> = matrix["workloads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(str::to_string))
        .collect();
    let generated =
        chrono::DateTime::from_timestamp(matrix["generated_at"].as_i64().unwrap_or(0), 0)
            .map(|d| {
                d.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
    let mut lines = vec![
        "# Capability matrix".to_string(),
        String::new(),
        format!("Generated {}. Quality = percentile within each OpenRouter benchmark population (1.00 = best). `*` = no published score, imputed. Cost = relative quota burn (0 cheap .. 1 expensive).", generated),
        String::new(),
        format!("| Sub | Model | OK | {} | Cost |", workloads.join(" | ")),
        format!("|---|---|---|{}---|", "---|".repeat(workloads.len())),
    ];
    let short = |p: &str| match p {
        "openai-codex" => "Codex",
        "anthropic" => "Claude",
        "opencode-console" | "opencode-go" => "OpenCode",
        "openrouter" => "OpenRouter",
        _ if custom::is_custom_id(p) => "Custom",
        _ => "?",
    };
    let mut rows: Vec<&Value> = matrix["models"].as_array().into_iter().flatten().collect();
    rows.sort_by(|a, b| {
        let ka = (
            util::str_or(a, "provider", ""),
            -util::num(&a["quality"]["general"]).unwrap_or(0.0),
        );
        let kb = (
            util::str_or(b, "provider", ""),
            -util::num(&b["quality"]["general"]).unwrap_or(0.0),
        );
        ka.0.cmp(kb.0)
            .then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    for r in rows {
        let imputed: Vec<&str> = r["imputed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let cells: Vec<String> = workloads
            .iter()
            .map(|w| {
                format!(
                    "{:.2}{}",
                    util::num(&r["quality"][w]).unwrap_or(0.0),
                    if imputed.contains(&w.as_str()) {
                        "*"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        lines.push(format!(
            "| {} | {} | {} | {} | {:.2}{} |",
            short(util::str_or(r, "provider", "")),
            util::str_or(r, "model", ""),
            if util::truthy(&r["available"]) {
                "✅"
            } else {
                "❌"
            },
            cells.join(" | "),
            util::num(&r["quota_cost"]).unwrap_or(0.0),
            if util::truthy(&r["cost_imputed"]) {
                "*"
            } else {
                ""
            }
        ));
    }
    lines.join("\n") + "\n"
}

// ------------------------------------------------------------- lazy refresh

pub const DEFAULT_MAX_AGE_SECONDS: i64 = 24 * 3600;
const FAILURE_COOLDOWN_SECONDS: f64 = 300.0;

static RUNNING: AtomicBool = AtomicBool::new(false);
/// A rebuild was requested while one was running: run again with the newer config.
static PENDING: AtomicBool = AtomicBool::new(false);

fn last_attempt() -> &'static Mutex<f64> {
    static L: OnceLock<Mutex<f64>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(0.0))
}

fn stamp_file() -> PathBuf {
    paths::ensure_var_dir().join(".matrix_last_build")
}

pub fn last_build_at() -> f64 {
    std::fs::read_to_string(stamp_file())
        .ok()
        .and_then(|t| {
            let t = t.trim();
            if t.is_empty() {
                Some(0.0)
            } else {
                t.parse().ok()
            }
        })
        .unwrap_or(0.0)
}

pub fn record_build() {
    let _ = util::replace_write(
        &stamp_file(),
        format!("{:.0}\n", util::now()).as_bytes(),
        None,
    );
}

pub fn needs_refresh(cfg: &Value) -> bool {
    let age_limit = util::get(cfg, "matrix_refresh")
        .get("max_age_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_MAX_AGE_SECONDS);
    if age_limit <= 0 {
        return false;
    }
    util::now() - last_build_at() >= age_limit as f64
}

fn spawn_build(key: String) {
    std::thread::spawn(move || loop {
        match build(&key) {
            Ok(_) => record_build(),
            Err(e) => warn!(
                LOG,
                "matrix refresh failed ({}); stale matrix keeps serving", e.type_name
            ),
        }
        if PENDING.swap(false, Ordering::SeqCst) {
            continue;
        }
        RUNNING.store(false, Ordering::SeqCst);
        // A request that slipped in between the two checks above still gets its rebuild.
        if PENDING.swap(false, Ordering::SeqCst) && !RUNNING.swap(true, Ordering::SeqCst) {
            continue;
        }
        break;
    });
}

/// Start a background rebuild if the matrix is stale. Never blocks or fails a request.
pub fn maybe_refresh(cfg: &Value, key: &str) -> bool {
    if !needs_refresh(cfg) {
        return false;
    }
    let Ok(mut last) = last_attempt().lock() else {
        return false;
    };
    if RUNNING.load(Ordering::SeqCst) {
        return true;
    }
    if *last > 0.0 && util::now() - *last < FAILURE_COOLDOWN_SECONDS {
        return false;
    }
    *last = util::now();
    RUNNING.store(true, Ordering::SeqCst);
    spawn_build(key.to_string());
    true
}

/// Operator-requested rebuild: ignores age and cooldown, still single-flight. When one is
/// already running another run is queued, so the result always reflects the current
/// configuration (e.g. a custom API saved mid-build). Returns false only when the
/// request could not be registered at all.
pub fn force_refresh(key: &str) -> bool {
    let Ok(mut last) = last_attempt().lock() else {
        return false;
    };
    if RUNNING.load(Ordering::SeqCst) {
        PENDING.store(true, Ordering::SeqCst);
        return true;
    }
    *last = util::now();
    RUNNING.store(true, Ordering::SeqCst);
    spawn_build(key.to_string());
    true
}

pub fn matrix_status(cfg: &Value) -> Value {
    let last = last_build_at();
    json!({
        "matrix_last_build_at": if last != 0.0 { json!(last as i64) } else { Value::Null },
        "matrix_age_seconds": if last != 0.0 { json!((util::now() - last) as i64) } else { Value::Null },
        "matrix_refresh_running": RUNNING.load(Ordering::SeqCst),
        "matrix_stale": needs_refresh(cfg),
    })
}

/// `routewise build-matrix [--no-probe]`.
pub fn cli(argv: &[String], key: &str) -> i32 {
    if argv.iter().any(|a| a == "--probe") {
        eprintln!("live availability probes are not supported by the Rust builder; previous flags are kept");
    }
    match build(key) {
        Ok(result) => {
            record_build();
            let rows = result["models"].as_array().cloned().unwrap_or_default();
            let ok = rows
                .iter()
                .filter(|r| util::truthy(&r["available"]))
                .count();
            println!(
                "wrote {} ({}/{} available) and {}",
                paths::matrix_json().display(),
                ok,
                rows.len(),
                paths::matrix_markdown().display()
            );
            0
        }
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_codex_identity_uses_exact_live_catalog() {
        let mut subs = vec![("openai-codex".into(), vec![("future".into(), vec![]), ("future-mini".into(), vec![])])];
        let models = json!({"data":[
            {"id":"openai/future:batch","canonical_slug":"openai/future-20260101"},
            {"id":"other/future-mini"},
            {"id":"openai/future","canonical_slug":"openai/future-20261201"}
        ]});
        link_codex(&mut subs, &models);
        assert_eq!(subs[0].1[0].1, ["openai/future-20261201"]);
        assert!(subs[0].1[1].1.is_empty());
        let slug = &subs[0].1[0].1[0];
        let mut scores = HashMap::from([("openai/future-20260101".into(), 0.5)]);
        assert_eq!(exact_score(&scores, slug), None);
        scores.insert(slug.clone(), 0.9);
        assert_eq!(exact_score(&scores, slug), Some(0.9));
    }

    #[test]
    fn anthropic_discovery_adds_new_releases_only() {
        let mut subs = vec![("anthropic".into(), vec![("claude-opus-5-5".into(), vec!["anthropic/claude-opus-5.5-20260921".into()])])];
        let models = json!({"data":[
            {"id":"anthropic/claude-opus-5.6","canonical_slug":"anthropic/claude-opus-5.6-20261221"},
            {"id":"anthropic/claude-opus-5.6:batch","canonical_slug":"anthropic/claude-opus-5.6-20261221"},
            {"id":"anthropic/claude-opus-5.5","canonical_slug":"anthropic/claude-opus-5.5-20260921"},
            {"id":"anthropic/claude-opus-4.8"},
            {"id":"anthropic/claude-mythos-5.2"},
            {"id":"anthropic/claude-sonnet-5.6","canonical_slug":"anthropic/claude-sonnet-5.6-20261221"}
        ]});
        discover_anthropic(&mut subs, &models);
        let names: Vec<&str> = subs[0].1.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["claude-opus-5-5", "claude-opus-5-6", "claude-sonnet-5-6"]);
        assert_eq!(subs[0].1[1].1, ["anthropic/claude-opus-5.6-20261221"]);
    }

    #[test]
    fn vision_matches_catalog_identity_not_family() {
        let index = HashMap::from([
            ("openai/new", true),
            ("anthropic/claude-5.5", true),
            ("vendor/go", true),
            ("vendor/go:free", false),
        ]);
        assert!(row_vision(&index, "openai-codex", "new", &[]));
        assert!(row_vision(&index, "anthropic", "claude-5-5", &["anthropic/claude-5.5-20260921".into()]));
        for provider in ["opencode-go", "opencode-console"] {
            assert!(row_vision(&index, provider, "go", &["vendor/go-20261013".into()]));
        }
        assert!(!row_vision(&index, "openrouter", "vendor/go:free", &[]));
        assert!(!row_vision(&index, "openai-codex", "new-mini", &[]));
    }

    #[test]
    fn percentile_ranks() {
        let mut s = HashMap::new();
        s.insert("a".to_string(), 1.0);
        s.insert("b".to_string(), 2.0);
        s.insert("c".to_string(), 3.0);
        let p = percentiles(&s);
        assert_eq!(p["a"], 0.0);
        assert_eq!(p["b"], 0.5);
        assert_eq!(p["c"], 1.0);
    }

    #[test]
    fn free_model_detection() {
        let m = json!({"id": "x/y:free", "architecture": {"output_modalities": ["text"]},
                       "pricing": {"prompt": "0", "completion": "0"}});
        assert!(is_free_text_model(&m));
        let paid = json!({"id": "x/y", "architecture": {"output_modalities": ["text"]},
                          "pricing": {"prompt": "0", "completion": "0.1"}});
        assert!(!is_free_text_model(&paid));
    }
}

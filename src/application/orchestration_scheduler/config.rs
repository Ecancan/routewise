use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

const MAX_EXACT_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Budget {
    pub tokens: u64,
    pub cost: u64,
    pub depth: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProviderPolicy {
    pub concurrent: usize,
    pub rpm: usize,
    pub cooldown: Duration,
}

impl Default for ProviderPolicy {
    fn default() -> Self {
        Self { concurrent: 4, rpm: 60, cooldown: Duration::from_secs(30) }
    }
}

/// Validated `config.orchestration.scheduler` object. Use `default()` only if absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SchedulerConfig {
    pub(super) concurrent: usize,
    pub(super) root_reserve: usize,
    pub(super) max_queue: usize,
    pub(super) queue_timeout: Duration,
    pub(super) agent: Budget,
    pub(super) orchestration: Budget,
    pub(super) providers: BTreeMap<String, ProviderPolicy>,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            concurrent: 8,
            root_reserve: 1,
            max_queue: 128,
            queue_timeout: Duration::from_secs(30),
            agent: Budget { tokens: 100_000, cost: 1_000_000, depth: 8 },
            orchestration: Budget { tokens: 1_000_000, cost: 10_000_000, depth: 8 },
            providers: BTreeMap::new(),
        }
    }
}

fn object<'a>(value: &'a Value, path: &str, fields: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let obj = value.as_object().ok_or_else(|| format!("{path}: expected object"))?;
    if obj.keys().any(|key| !fields.contains(&key.as_str())) {
        // Do not echo arbitrary input keys or values into management errors.
        return Err(format!("{path}: unknown field"));
    }
    Ok(obj)
}

fn int(obj: &Map<String, Value>, path: &str, key: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    match obj.get(key) {
        None => Ok(default),
        Some(v) => v.as_u64().filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("{path}.{key}: expected integer in {min}..={max}")),
    }
}

fn budget(value: &Value, path: &str, d: &Budget) -> Result<Budget, String> {
    let o = object(value, path, &["max_tokens", "max_cost_microusd", "max_depth"])?;
    Ok(Budget {
        tokens: int(o, path, "max_tokens", d.tokens, 0, MAX_EXACT_INTEGER)?,
        cost: int(o, path, "max_cost_microusd", d.cost, 0, MAX_EXACT_INTEGER)?,
        depth: int(o, path, "max_depth", d.depth.into(), 0, 64)? as u8,
    })
}

impl SchedulerConfig {
    pub(crate) fn parse(value: &Value) -> Result<Self, String> {
        let path = "config.orchestration.scheduler";
        let o = object(value, path, &["max_concurrent", "root_reserve", "max_queue", "queue_timeout_ms", "auto_max_tokens", "agent", "orchestration", "providers"])?;
        // Applied from the request snapshot, not the startup queue policy.
        int(o, path, "auto_max_tokens", 0, 0, MAX_EXACT_INTEGER)?;
        let mut c = Self::default();
        c.concurrent = int(o, path, "max_concurrent", c.concurrent as u64, 1, 1024)? as usize;
        c.root_reserve = int(o, path, "root_reserve", c.root_reserve as u64, 0, 1023)? as usize;
        if c.root_reserve >= c.concurrent {
            return Err(format!("{path}.root_reserve: must be less than max_concurrent"));
        }
        c.max_queue = int(o, path, "max_queue", c.max_queue as u64, 0, 10_000)? as usize;
        c.queue_timeout = Duration::from_millis(int(o, path, "queue_timeout_ms", 30_000, 1, 3_600_000)?);
        if let Some(v) = o.get("agent") { c.agent = budget(v, "config.orchestration.scheduler.agent", &c.agent)?; }
        if let Some(v) = o.get("orchestration") { c.orchestration = budget(v, "config.orchestration.scheduler.orchestration", &c.orchestration)?; }
        if let Some(v) = o.get("providers") {
            let path = "config.orchestration.scheduler.providers";
            for (id, val) in v.as_object().ok_or_else(|| format!("{path}: expected object"))? {
                if id.is_empty() {
                    return Err(format!("{path}: empty provider ID"));
                }
                // Catalog membership is checked separately at runtime construction.
                let o = object(val, path, &["max_concurrent", "requests_per_minute", "cooldown_ms"])?;
                c.providers.insert(id.clone(), ProviderPolicy {
                    concurrent: int(o, path, "max_concurrent", 4, 1, 1024)? as usize,
                    rpm: int(o, path, "requests_per_minute", 60, 1, 1_000_000)? as usize,
                    cooldown: Duration::from_millis(int(o, path, "cooldown_ms", 30_000, 0, 3_600_000)?),
                });
            }
        }
        Ok(c)
    }

    pub(crate) fn to_json(&self) -> Value {
        let budget = |b: &Budget| json!({"max_tokens":b.tokens,"max_cost_microusd":b.cost,"max_depth":b.depth});
        let providers: Map<String, Value> = self.providers.iter().map(|(id, p)| (id.clone(), json!({
            "max_concurrent":p.concurrent,"requests_per_minute":p.rpm,"cooldown_ms":p.cooldown.as_millis() as u64
        }))).collect();
        json!({"max_concurrent":self.concurrent,"root_reserve":self.root_reserve,"max_queue":self.max_queue,
            "queue_timeout_ms":self.queue_timeout.as_millis() as u64,"agent":budget(&self.agent),
            "orchestration":budget(&self.orchestration),"providers":providers})
    }
}

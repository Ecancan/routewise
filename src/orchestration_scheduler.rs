//! Process-local admission control; deliberately not connected to the proxy yet.
//! See `docs/orchestration-scheduler.md` for the integration contract.
#![allow(dead_code)] // The integration branch supplies the first production callers.

mod config;
#[cfg(test)]
mod tests;

pub(crate) use config::SchedulerConfig;
use config::{Budget, ProviderPolicy};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const RATE_WINDOW: Duration = Duration::from_secs(60);
const PRIORITY_AGE: Duration = Duration::from_secs(1);
const MAX_AGENTS_PER_ORCHESTRATION: usize = 65_536;
const MAX_KEYS_PER_ORCHESTRATION: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    UnknownProvider,
    UnknownConfiguredProvider,
    BadProviderId,
    Capacity,
    DepthLimit,
    BudgetLimit,
    Duplicate,
    Cancelled,
    QueueFull,
    QueueTimeout,
    Cooldown,
    Terminal,
    WrongPhase,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub tokens: u64,
    pub cost_microusd: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Transport proved no irreversible effects or client-visible output; attempt has stopped.
    RetrySafe,
    /// All other outcomes, including success, interrupted workers and ambiguous failures.
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settlement {
    pub over_budget: bool,
    pub exceeded_estimate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub active: usize,
    pub active_children: usize,
    pub queued: usize,
    pub providers: BTreeMap<String, ProviderSnapshot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProviderSnapshot {
    pub active: usize,
    pub recent_requests: usize,
    pub reserved_requests: usize,
    pub cooldown_remaining_ms: u64,
}

#[derive(Clone)]
pub(crate) struct Scheduler(Arc<Inner>);

struct Inner {
    config: SchedulerConfig,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: usize,
    active_children: usize,
    serial: u64,
    providers: BTreeMap<String, Provider>,
    orchestrations: BTreeMap<u64, OrchestrationScopeState>,
    queue: BTreeMap<u64, Pending>,
}

struct Provider {
    policy: ProviderPolicy,
    active: usize,
    pending_starts: usize,
    starts: VecDeque<Instant>,
    cooldown_until: Option<Instant>,
}

impl Provider {
    fn new(policy: ProviderPolicy) -> Self {
        Self { policy, active: 0, pending_starts: 0, starts: VecDeque::new(), cooldown_until: None }
    }

    fn blocked_until(&self, now: Instant) -> Option<Instant> {
        if self.pending_starts >= self.policy.rpm {
            return None; // event-driven: an existing undispatched permit must start or drop
        }
        let cooldown = self.cooldown_until.filter(|until| *until > now);
        let rate = (self.starts.len() + self.pending_starts).checked_sub(self.policy.rpm)
            .and_then(|index| self.starts.get(index)).map(|t| *t + RATE_WINDOW)
            .filter(|until| *until > now);
        cooldown.max(rate)
    }
}

#[derive(Default)]
struct OrchestrationScopeState {
    root_budget: Option<Budget>,
    ledger: Ledger,
    agents: Vec<Ledger>,
    // Active and completed logical keys. Completed keys remain until scope close.
    keys: BTreeSet<(usize, u64)>,
}

#[derive(Default)]
struct Ledger {
    reserved_tokens: u128,
    reserved_cost: u128,
    spent_tokens: u128,
    spent_cost: u128,
}

impl OrchestrationScopeState {
    fn agent_budget<'a>(&'a self, cfg: &'a SchedulerConfig, agent: usize) -> &'a Budget {
        if agent == 0 { self.root_budget.as_ref().unwrap_or(&cfg.agent) } else { &cfg.agent }
    }
}

impl Ledger {
    fn fits(&self, limit: &Budget, amount: Usage, include_reserved: bool) -> bool {
        let (rt, rc) = if include_reserved { (self.reserved_tokens, self.reserved_cost) } else { (0, 0) };
        self.spent_tokens.saturating_add(rt).saturating_add(amount.tokens.into()) <= limit.tokens.into()
            && self.spent_cost.saturating_add(rc).saturating_add(amount.cost_microusd.into()) <= limit.cost.into()
    }

    fn reserve(&mut self, amount: Usage) {
        self.reserved_tokens += u128::from(amount.tokens);
        self.reserved_cost += u128::from(amount.cost_microusd);
    }

    fn settle(&mut self, reserved: Usage, used: Usage) {
        self.reserved_tokens -= u128::from(reserved.tokens);
        self.reserved_cost -= u128::from(reserved.cost_microusd);
        self.spent_tokens = self.spent_tokens.saturating_add(used.tokens.into());
        self.spent_cost = self.spent_cost.saturating_add(used.cost_microusd.into());
    }
}

/// Opaque, server-minted identity. Never construct a scope from client metadata.
#[derive(Clone)]
pub(crate) struct Agent {
    orchestration: Arc<Scope>,
    id: usize,
    depth: u8,
}

struct Scope {
    scheduler: Scheduler,
    id: u64,
}

impl Drop for Scope {
    fn drop(&mut self) {
        // Operations (and thus all permits/queue futures) own this scope, too.
        self.scheduler.lock().orchestrations.remove(&self.id);
    }
}

/// Owns the logical idempotency claim across attempts; cannot be cloned.
#[must_use]
pub(crate) struct Operation {
    agent: Agent,
    key: u64,
    cancelled: Arc<AtomicBool>,
    cancel_wake: Arc<Notify>,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase { Idle, Reserved, Dispatched, Retryable, Terminal }

#[derive(Clone)]
pub(crate) struct Cancellation {
    scheduler: Scheduler,
    cancelled: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

#[derive(Clone, Copy)]
struct Claim {
    orchestration: u64,
    agent: usize,
    root: bool,
    amount: Usage,
}

struct Pending {
    claim: Claim,
    provider: String,
    since: Instant,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Pending {
    fn priority(&self, now: Instant) -> u8 {
        // Once promoted, aged children tie roots and win against later arrivals by FIFO.
        u8::from(self.claim.root || now.duration_since(self.since) >= PRIORITY_AGE)
    }
}

struct WaitGuard {
    scheduler: Scheduler,
    ticket: Option<u64>,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket {
            let mut state = self.scheduler.lock();
            state.queue.remove(&ticket);
            self.scheduler.wake(&state, Instant::now());
        }
    }
}

/// Owns one provider attempt, both budget reservations and both concurrency slots.
#[must_use]
pub(crate) struct Permit<'a> {
    op: &'a mut Operation,
    provider: String,
    claim: Claim,
    previous_phase: Phase,
    released: bool,
}

enum Eligibility { Ready, Blocked(Option<Instant>), BudgetLimit }
enum Admission { Granted, Wait(Instant) }

impl Scheduler {
    pub(crate) fn new<I, S>(config: SchedulerConfig, trusted_providers: I) -> Result<Self, Error>
    where I: IntoIterator<Item = S>, S: AsRef<str> {
        let mut state = State::default();
        for id in trusted_providers {
            let id = id.as_ref();
            if id.is_empty() || id.len() > 128 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)) {
                return Err(Error::BadProviderId);
            }
            state.providers.insert(id.into(), Provider::new(config.providers.get(id).cloned().unwrap_or_default()));
        }
        if config.providers.keys().any(|p| !state.providers.contains_key(p)) {
            return Err(Error::UnknownConfiguredProvider);
        }
        Ok(Self(Arc::new(Inner { config, state: Mutex::new(state) })))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // No caller/transport code executes under this mutex. Recover for RAII on unwind.
        self.0.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn new_orchestration(&self) -> Result<Agent, Error> {
        self.new_scope(None)
    }

    // Unconfigured standalone Auto has one root, not a team sharing the
    // request budget. Keep byte reservations intact, including across retries.
    pub(crate) fn new_standalone_auto(&self, limit: Option<u64>) -> Result<Agent, Error> {
        let cfg = &self.0.config;
        if limit.is_none() && cfg != &SchedulerConfig::default() {
            return self.new_orchestration();
        }
        self.new_scope(Some(Budget { tokens: limit.unwrap_or(cfg.orchestration.tokens), ..cfg.agent.clone() }))
    }

    fn new_scope(&self, root_budget: Option<Budget>) -> Result<Agent, Error> {
        let mut state = self.lock();
        let id = state.next_id()?;
        state.orchestrations.insert(id, OrchestrationScopeState { root_budget, agents: vec![Ledger::default()], ..OrchestrationScopeState::default() });
        Ok(Agent { orchestration: Arc::new(Scope { scheduler: self.clone(), id }), id: 0, depth: 0 })
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let state = self.lock();
        let now = Instant::now();
        Snapshot {
            active: state.active,
            active_children: state.active_children,
            queued: state.queue.values().filter(|p| p.deadline > now && !p.cancelled.load(Ordering::Acquire)).count(),
            providers: state.providers.iter().map(|(id, p)| (id.clone(), ProviderSnapshot {
                active: p.active,
                recent_requests: p.starts.len() - p.starts.partition_point(|t| *t + RATE_WINDOW <= now),
                reserved_requests: p.pending_starts,
                cooldown_remaining_ms: p.cooldown_until.map_or(0, |end| end.saturating_duration_since(now).as_nanos().div_ceil(1_000_000) as u64),
            })).collect(),
        }
    }

    fn eligibility(&self, state: &State, provider: &Provider, claim: Claim, now: Instant) -> Eligibility {
        let cfg = &self.0.config;
        let orchestration = &state.orchestrations[&claim.orchestration];
        let agent = &orchestration.agents[claim.agent];
        let budget = orchestration.agent_budget(cfg, claim.agent);
        let fits = |reserved| orchestration.ledger.fits(&cfg.orchestration, claim.amount, reserved) && agent.fits(budget, claim.amount, reserved);
        if !fits(false) { return Eligibility::BudgetLimit; }
        if !fits(true) || state.active >= cfg.concurrent
            || (!claim.root && state.active_children >= cfg.concurrent - cfg.root_reserve)
            || provider.active >= provider.policy.concurrent || provider.pending_starts >= provider.policy.rpm {
            return Eligibility::Blocked(None);
        }
        match provider.blocked_until(now) {
            Some(t) => Eligibility::Blocked(Some(t)),
            None => Eligibility::Ready,
        }
    }

    // Scan once per state change to wake the best runnable ticket, plus terminal waiters.
    // The selected waiter rechecks admission under the same lock before spending anything.
    fn best<'a>(&self, state: &'a State, now: Instant, refresh_timers: bool) -> Option<(u64, &'a Pending)> {
        let mut best: Option<(u64, &Pending)> = None;
        for (&id, pending) in &state.queue {
            if pending.cancelled.load(Ordering::Acquire) || now >= pending.deadline {
                pending.wake.notify_one();
                continue;
            }
            match self.eligibility(state, &state.providers[&pending.provider], pending.claim, now) {
                Eligibility::Ready if best.map_or(true, |(_, p)| pending.priority(now) > p.priority(now)) => best = Some((id, pending)),
                Eligibility::BudgetLimit => pending.wake.notify_one(),
                // Re-compute deadlines after a reservation becomes an RPM event or a cooldown begins.
                Eligibility::Blocked(Some(_)) if refresh_timers => pending.wake.notify_one(),
                _ => {},
            }
        }
        best
    }

    fn wake(&self, state: &State, now: Instant) {
        if let Some((_, pending)) = self.best(state, now, true) { pending.wake.notify_one(); }
    }

    fn admit(&self, request: &Pending, ticket: &mut Option<u64>) -> Result<Admission, Error> {
        let mut state = self.lock();
        let now = Instant::now();
        if request.cancelled.load(Ordering::Acquire) { return Err(Error::Cancelled); }
        if ticket.is_some() && now >= request.deadline { return Err(Error::QueueTimeout); }
        let provider = state.providers.get(&request.provider).ok_or(Error::UnknownProvider)?;
        let status = self.eligibility(&state, provider, request.claim, now);
        let wake_at = match status {
            Eligibility::BudgetLimit => return Err(Error::BudgetLimit),
            Eligibility::Blocked(t) => t.unwrap_or(request.deadline).min(request.deadline),
            Eligibility::Ready => {
                let best = self.best(&state, now, false);
                if best.map_or(true, |(id, p)| *ticket == Some(id) || (ticket.is_none() && request.priority(now) > p.priority(now))) {
                    if let Some(id) = ticket.take() { state.queue.remove(&id); }
                    state.reserve(request.claim, &request.provider);
                    self.wake(&state, now);
                    return Ok(Admission::Granted);
                }
                if let Some((_, pending)) = best { pending.wake.notify_one(); }
                request.deadline
            }
        };
        if ticket.is_none() {
            // An expired/cancelled future might not have been polled yet. Reclaim its row.
            state.queue.retain(|_, p| {
                let keep = p.deadline > now && !p.cancelled.load(Ordering::Acquire);
                if !keep { p.wake.notify_one(); }
                keep
            });
            if state.queue.len() >= self.0.config.max_queue { return Err(Error::QueueFull); }
            let id = state.next_id()?;
            state.queue.insert(id, Pending { wake: request.wake.clone(), cancelled: request.cancelled.clone(), provider: request.provider.clone(), ..*request });
            *ticket = Some(id);
        }
        Ok(Admission::Wait(wake_at))
    }
}

impl State {
    fn next_id(&mut self) -> Result<u64, Error> {
        self.serial = self.serial.checked_add(1).ok_or(Error::Capacity)?;
        Ok(self.serial)
    }

    fn reserve(&mut self, claim: Claim, id: &str) {
        let orchestration = self.orchestrations.get_mut(&claim.orchestration).expect("live scope");
        orchestration.ledger.reserve(claim.amount);
        orchestration.agents[claim.agent].reserve(claim.amount);
        let p = self.providers.get_mut(id).expect("registered provider");
        p.active += 1;
        p.pending_starts += 1;
        self.active += 1;
        self.active_children += (!claim.root) as usize;
    }
}

impl Agent {
    pub(crate) fn child(&self) -> Result<Self, Error> {
        let scheduler = &self.orchestration.scheduler;
        let cfg = &scheduler.0.config;
        let depth = self.depth + 1;
        if depth > cfg.agent.depth || depth > cfg.orchestration.depth { return Err(Error::DepthLimit); }
        let mut state = scheduler.lock();
        let orchestration = state.orchestrations.get_mut(&self.orchestration.id).expect("live scope");
        let id = orchestration.agents.len();
        if id >= MAX_AGENTS_PER_ORCHESTRATION { return Err(Error::Capacity); }
        orchestration.agents.push(Ledger::default());
        Ok(Self { orchestration: self.orchestration.clone(), id, depth })
    }

    pub(crate) fn open(&self, logical_key: u64) -> Result<Operation, Error> {
        let mut state = self.orchestration.scheduler.lock();
        let keys = &mut state.orchestrations.get_mut(&self.orchestration.id).expect("live scope").keys;
        if keys.contains(&(self.id, logical_key)) { return Err(Error::Duplicate); }
        if keys.len() >= MAX_KEYS_PER_ORCHESTRATION { return Err(Error::Capacity); }
        keys.insert((self.id, logical_key));
        Ok(Operation { agent: self.clone(), key: logical_key, cancelled: Arc::default(), cancel_wake: Arc::default(), phase: Phase::Idle })
    }
}

impl Operation {
    pub(crate) fn cancellation(&self) -> Cancellation {
        Cancellation { scheduler: self.agent.orchestration.scheduler.clone(), cancelled: self.cancelled.clone(), wake: self.cancel_wake.clone() }
    }

    pub(crate) async fn acquire(&mut self, provider: &str, amount: Usage) -> Result<Permit<'_>, Error> {
        match self.phase {
            Phase::Terminal => return Err(Error::Terminal),
            Phase::Reserved | Phase::Dispatched => return Err(Error::WrongPhase),
            Phase::Idle | Phase::Retryable => {},
        }
        let scheduler = self.agent.orchestration.scheduler.clone();
        let since = Instant::now();
        let claim = Claim { orchestration: self.agent.orchestration.id, agent: self.agent.id, root: self.agent.depth == 0, amount };
        let request = Pending { claim, provider: provider.into(), since, deadline: since + scheduler.0.config.queue_timeout,
            cancelled: self.cancelled.clone(), wake: Arc::new(Notify::new()) };
        let mut waiting = WaitGuard { scheduler: scheduler.clone(), ticket: None };
        loop {
            match scheduler.admit(&request, &mut waiting.ticket)? {
                Admission::Granted => break,
                Admission::Wait(when) => tokio::select! {
                    _ = request.wake.notified() => {},
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(when)) => {},
                },
            }
        }
        let previous_phase = self.phase;
        self.phase = Phase::Reserved;
        Ok(Permit { op: self, claim, previous_phase, provider: request.provider, released: false })
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // A key is reusable only if no attempt ever crossed the dispatch boundary.
        if self.phase == Phase::Idle {
            let mut state = self.agent.orchestration.scheduler.lock();
            state.orchestrations.get_mut(&self.agent.orchestration.id).expect("live scope").keys.remove(&(self.agent.id, self.key));
        }
    }
}

impl Cancellation {
    pub(crate) fn cancel(&self) {
        let state = self.scheduler.lock();
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.scheduler.wake(&state, Instant::now());
            drop(state);
            self.wake.notify_waiters();
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// A signal to stop the transport, not proof that it has stopped.
    pub(crate) async fn cancelled(&self) {
        let notified = self.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !self.is_cancelled() {
            notified.await;
        }
    }
}

impl Permit<'_> {
    /// Call immediately before starting transport; never send on an error.
    pub(crate) fn begin(&mut self) -> Result<(), Error> {
        if self.op.phase != Phase::Reserved { return Err(Error::WrongPhase); }
        let scheduler = &self.op.agent.orchestration.scheduler;
        let mut state = scheduler.lock();
        if self.op.cancelled.load(Ordering::Acquire) { return Err(Error::Cancelled); }
        let now = Instant::now();
        let cfg = &scheduler.0.config;
        let orchestration = &state.orchestrations[&self.claim.orchestration];
        // Another attempt may have exceeded its estimate since this permit was issued.
        if !orchestration.ledger.fits(&cfg.orchestration, Usage::default(), true)
            || !orchestration.agents[self.claim.agent].fits(orchestration.agent_budget(cfg, self.claim.agent), Usage::default(), true) {
            return Err(Error::BudgetLimit);
        }
        let p = state.providers.get_mut(&self.provider).expect("registered provider");
        if p.cooldown_until.is_some_and(|end| end > now) { return Err(Error::Cooldown); }
        while p.starts.front().is_some_and(|t| *t + RATE_WINDOW <= now) { p.starts.pop_front(); }
        p.pending_starts -= 1;
        p.starts.push_back(now);
        self.op.phase = Phase::Dispatched;
        scheduler.wake(&state, now);
        Ok(())
    }

    /// Settle measured usage once, including on failures. A rate-limit result can open cooldown.
    pub(crate) fn finish(mut self, outcome: Outcome, actual: Usage, rate_limited: bool) -> Result<Settlement, Error> {
        if self.op.phase != Phase::Dispatched { return Err(Error::WrongPhase); }
        Ok(self.release(outcome, actual, rate_limited))
    }

    fn release(&mut self, outcome: Outcome, used: Usage, rate_limited: bool) -> Settlement {
        let scheduler = &self.op.agent.orchestration.scheduler;
        let cfg = &scheduler.0.config;
        let mut state = scheduler.lock();
        let now = Instant::now();
        let dispatched = self.op.phase == Phase::Dispatched;
        let orchestration = state.orchestrations.get_mut(&self.claim.orchestration).expect("live scope");
        let agent = &mut orchestration.agents[self.claim.agent];
        agent.settle(self.claim.amount, used);
        orchestration.ledger.settle(self.claim.amount, used);
        let over_budget = !agent.fits(&cfg.agent, Usage::default(), false) || !orchestration.ledger.fits(&cfg.orchestration, Usage::default(), false);
        let p = state.providers.get_mut(&self.provider).expect("registered provider");
        p.active -= 1;
        if !dispatched { p.pending_starts -= 1; }
        if dispatched && rate_limited && !p.policy.cooldown.is_zero() {
            p.cooldown_until = p.cooldown_until.max(Some(now + p.policy.cooldown));
        }
        state.active -= 1;
        state.active_children -= (!self.claim.root) as usize;
        self.op.phase = if !dispatched { self.previous_phase } else if outcome == Outcome::RetrySafe && !self.op.cancelled.load(Ordering::Acquire) {
            Phase::Retryable
        } else { Phase::Terminal };
        self.released = true;
        scheduler.wake(&state, now);
        Settlement { over_budget, exceeded_estimate: used.tokens > self.claim.amount.tokens || used.cost_microusd > self.claim.amount.cost_microusd }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.released {
            let used = if self.op.phase == Phase::Dispatched { self.claim.amount } else { Usage::default() };
            self.release(Outcome::Terminal, used, false);
        }
    }
}

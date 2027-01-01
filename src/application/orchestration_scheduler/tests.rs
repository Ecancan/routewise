use super::*;
use serde_json::{json, Value};
use std::time::Duration;

fn fixture(config: Value) -> Scheduler {
    Scheduler::new(SchedulerConfig::parse(&config).unwrap(), ["p", "q"]).unwrap()
}

fn usage(tokens: u64, cost_microusd: u64) -> Usage {
    Usage { tokens, cost_microusd }
}

async fn queued(s: &Scheduler, n: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while s.snapshot().queued != n {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
}

#[test]
fn config_exact_defaults_bounds_and_rejection() {
    let c = SchedulerConfig::parse(&json!({"providers":{"p":{}}})).unwrap();
    assert_eq!(c.to_json(), json!({
        "max_concurrent":8,"root_reserve":1,"max_queue":128,"queue_timeout_ms":30000,
        "agent":{"max_tokens":100000,"max_cost_microusd":1000000,"max_depth":8},
        "orchestration":{"max_tokens":1000000,"max_cost_microusd":10000000,"max_depth":8},
        "providers":{"p":{"max_concurrent":4,"requests_per_minute":60,"cooldown_ms":30000}}
    }));
    for bad in [json!(null), json!([]), json!({"queue_timeout_ms":null}),
        json!({"max_concurrent":1}), json!({"max_concurrent":1025}),
        json!({"max_queue":10001}), json!({"max_queue":1.0}), json!({"max_queue":-1}),
        json!({"agent":{"unknown":0}}), json!({"orchestration":{"max_depth":65}}),
        json!({"agent":{"max_cost_microusd":9007199254740992u64}}),
        json!({"providers":null}), json!({"providers":{"p":null}}),
        json!({"providers":{"p":{"requests_per_minute":0}}}),
        json!({"providers":{"p":{"cooldown_ms":3600001}}}), json!({"extra":true})] {
        assert!(SchedulerConfig::parse(&bad).is_err(), "accepted {bad}");
    }
    assert!(SchedulerConfig::parse(&json!({"max_concurrent":1,"root_reserve":0,
        "max_queue":0,"queue_timeout_ms":1,"agent":{"max_tokens":0,"max_cost_microusd":0,"max_depth":0},
        "orchestration":{"max_tokens":9007199254740991u64,"max_depth":64},
        "providers":{"p":{"max_concurrent":1024,"requests_per_minute":1000000,"cooldown_ms":0}}})).is_ok());
}

#[test]
fn trusted_provider_allowlist_and_shared_redacted_snapshot() {
    let cfg = SchedulerConfig::parse(&json!({"providers":{"p":{}}})).unwrap();
    assert_eq!(Scheduler::new(cfg.clone(), ["q"]).err(), Some(Error::UnknownConfiguredProvider));
    assert_eq!(Scheduler::new(cfg.clone(), ["p", "https://not-an-id"]).err(), Some(Error::BadProviderId));
    let s = Scheduler::new(cfg, ["p", "q"]).unwrap();
    let root = s.new_orchestration().unwrap();
    let _op = root.open(u64::MAX).unwrap();
    let snapshot = s.clone().snapshot();
    assert_eq!(snapshot.active, 0);
    assert_eq!(snapshot.queued, 0);
    assert_eq!(snapshot.providers.keys().map(String::as_str).collect::<Vec<_>>(), vec!["p", "q"]);
    let key = u64::MAX.to_string();
    assert!(!format!("{snapshot:?}").contains(key.as_str()));
}

#[tokio::test]
async fn root_reserve_global_provider_and_no_queue() {
    let s = fixture(json!({"max_concurrent":2,"root_reserve":1,"max_queue":0,
        "providers":{"p":{"max_concurrent":1}}}));
    let root = s.new_orchestration().unwrap();
    let child = root.child().unwrap();
    let mut a = child.open(1).unwrap();
    let held = a.acquire("p", Usage::default()).await.unwrap();
    let mut b = child.open(2).unwrap();
    assert_eq!(b.acquire("q", Usage::default()).await.err(), Some(Error::QueueFull));
    let mut c = root.open(1).unwrap();
    assert_eq!(c.acquire("p", Usage::default()).await.err(), Some(Error::QueueFull));
    let root_permit = c.acquire("q", Usage::default()).await.unwrap();
    let mut d = root.open(2).unwrap();
    assert_eq!(d.acquire("q", Usage::default()).await.err(), Some(Error::QueueFull));
    drop((held, root_permit));
    assert_eq!(s.snapshot().active, 0);
    assert_eq!(d.acquire("unregistered", Usage::default()).await.err(), Some(Error::UnknownProvider));
}

#[tokio::test]
async fn blocked_provider_is_skipped_queue_is_bounded_and_drop_wakes() {
    let s = fixture(json!({"max_concurrent":2,"root_reserve":0,"max_queue":1,
        "providers":{"p":{"max_concurrent":1}}}));
    let root = s.new_orchestration().unwrap();
    let mut a = root.open(1).unwrap();
    let held = a.acquire("p", Usage::default()).await.unwrap();
    let mut b = root.open(2).unwrap();
    let task = tokio::spawn(async move { b.acquire("p", Usage::default()).await.unwrap(); });
    queued(&s, 1).await;
    let mut c = root.open(3).unwrap();
    assert_eq!(c.acquire("p", Usage::default()).await.err(), Some(Error::QueueFull));
    let other = c.acquire("q", Usage::default()).await.unwrap();
    assert_eq!(s.snapshot().active, 2);
    drop(held);
    tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    drop(other);
    assert_eq!(s.snapshot().active, 0);
}

#[tokio::test]
async fn queue_cancel_timeout_and_aborted_future_release() {
    let s = fixture(json!({"max_concurrent":1,"root_reserve":0,"queue_timeout_ms":500}));
    let root = s.new_orchestration().unwrap();
    let mut a = root.open(1).unwrap();
    let held = a.acquire("p", Usage::default()).await.unwrap();
    let mut b = root.open(2).unwrap();
    let cancel = b.cancellation();
    let task = tokio::spawn(async move { b.acquire("p", Usage::default()).await.err() });
    queued(&s, 1).await;
    cancel.cancel();
    assert_eq!(task.await.unwrap(), Some(Error::Cancelled));
    assert!(root.open(2).is_ok());
    let mut c = root.open(3).unwrap();
    let task = tokio::spawn(async move { c.acquire("p", Usage::default()).await.err() });
    queued(&s, 1).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(s.snapshot().queued, 0);
    let mut d = root.open(4).unwrap();
    assert_eq!(d.acquire("p", Usage::default()).await.err(), Some(Error::QueueTimeout));
    assert_eq!(s.snapshot().queued, 0);
    drop(held);
}

#[tokio::test]
async fn accounting_retries_scoped_dedup_and_overage() {
    let s = fixture(json!({"agent":{"max_tokens":8,"max_cost_microusd":9,"max_depth":1},
        "orchestration":{"max_tokens":10,"max_cost_microusd":12,"max_depth":5}}));
    let root = s.new_orchestration().unwrap();
    let child = root.child().unwrap();
    assert_eq!(child.child().err(), Some(Error::DepthLimit));
    let mut a = root.open(7).unwrap();
    assert_eq!(root.open(7).err(), Some(Error::Duplicate));
    assert!(child.open(7).is_ok());
    assert!(s.new_orchestration().unwrap().open(7).is_ok());
    let mut p = a.acquire("p", usage(7, 8)).await.unwrap();
    p.begin().unwrap();
    assert!(!p.finish(Outcome::RetrySafe, usage(4, 5), false).unwrap().over_budget);
    let mut p = a.acquire("q", usage(4, 4)).await.unwrap();
    p.begin().unwrap();
    assert!(p.finish(Outcome::Terminal, usage(5, 6), false).unwrap().over_budget);
    assert_eq!(a.acquire("p", Usage::default()).await.err(), Some(Error::Terminal));
    drop(a);
    assert_eq!(root.open(7).err(), Some(Error::Duplicate));
    let mut b = root.open(8).unwrap();
    assert_eq!(b.acquire("p", Usage::default()).await.err(), Some(Error::BudgetLimit));
    let mut c = child.open(8).unwrap();
    assert_eq!(c.acquire("p", usage(2, 0)).await.err(), Some(Error::BudgetLimit));
    assert_eq!(c.acquire("p", usage(0, 2)).await.err(), Some(Error::BudgetLimit));
    assert!(c.acquire("p", usage(1, 1)).await.is_ok());
}

#[tokio::test]
async fn predispatch_cancel_and_postdispatch_drop_are_distinct() {
    let s = fixture(json!({"agent":{"max_tokens":2},"providers":{"p":{"requests_per_minute":1},"q":{}}}));
    let root = s.new_orchestration().unwrap();
    let mut a = root.open(1).unwrap();
    let cancel = a.cancellation();
    let mut p = a.acquire("p", usage(2, 0)).await.unwrap();
    cancel.cancel();
    assert_eq!(p.begin(), Err(Error::Cancelled));
    drop(p);
    drop(a);
    assert!(root.open(1).is_ok());
    let mut b = root.open(2).unwrap();
    let mut p = b.acquire("p", usage(2, 0)).await.unwrap();
    p.begin().unwrap();
    drop(p);
    assert_eq!(b.acquire("q", Usage::default()).await.err(), Some(Error::Terminal));
    assert_eq!(s.snapshot().active, 0);
    assert_eq!(s.snapshot().providers["p"].recent_requests, 1);
    let mut c = root.open(3).unwrap();
    assert_eq!(c.acquire("q", usage(1, 0)).await.err(), Some(Error::BudgetLimit));
}

#[tokio::test]
async fn rpm_and_cooldown_hold_before_dispatch_and_expire() {
    let s = fixture(json!({"max_queue":0,"providers":{"p":{"requests_per_minute":1,"cooldown_ms":30000}}}));
    let root = s.new_orchestration().unwrap();
    let mut a = root.open(1).unwrap();
    let mut p = a.acquire("p", Usage::default()).await.unwrap();
    let mut b = root.open(2).unwrap();
    assert_eq!(b.acquire("p", Usage::default()).await.err(), Some(Error::QueueFull));
    p.begin().unwrap();
    p.finish(Outcome::RetrySafe, Usage::default(), true).unwrap();
    assert!(s.snapshot().providers["p"].cooldown_remaining_ms > 0);
    {
        let mut state = s.lock();
        let provider = state.providers.get_mut("p").unwrap();
        provider.cooldown_until = Some(Instant::now());
    }
    assert_eq!(b.acquire("p", Usage::default()).await.err(), Some(Error::QueueFull));
    {
        let mut state = s.lock();
        let provider = state.providers.get_mut("p").unwrap();
        provider.starts[0] = Instant::now() - RATE_WINDOW;
    }
    assert!(b.acquire("p", Usage::default()).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_atomic_reservation_never_double_spends() {
    let s = fixture(json!({"max_queue":0,"agent":{"max_tokens":5},"orchestration":{"max_tokens":5}}));
    let root = s.new_orchestration().unwrap();
    let go = Arc::new(tokio::sync::Barrier::new(9));
    let done = Arc::new(tokio::sync::Barrier::new(9));
    let mut tasks = Vec::new();
    for id in 0..8 {
        let mut op = root.child().unwrap().open(id).unwrap();
        let (go, done) = (go.clone(), done.clone());
        tasks.push(tokio::spawn(async move {
            go.wait().await;
            let permit = op.acquire("p", usage(5, 0)).await;
            done.wait().await;
            permit.is_ok()
        }));
    }
    go.wait().await;
    done.wait().await;
    let mut successes = 0;
    for task in tasks { successes += task.await.unwrap() as usize; }
    assert_eq!(successes, 1);
    assert_eq!(s.snapshot().active, 0);
}

#[tokio::test]
async fn priority_and_aging_prevent_root_traffic_from_starving_children() {
    for aged in [false, true] {
        let s = fixture(json!({"max_concurrent":1,"root_reserve":0}));
        let root = s.new_orchestration().unwrap();
        let mut blocker = root.open(1).unwrap();
        let held = blocker.acquire("p", Usage::default()).await.unwrap();
        let mut child_op = root.child().unwrap().open(1).unwrap();
        let mut root_op = root.open(2).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let child_tx = tx.clone();
        let child_task = tokio::spawn(async move {
            let _permit = child_op.acquire("p", Usage::default()).await.unwrap();
            child_tx.send("child").unwrap();
        });
        queued(&s, 1).await;
        let root_task = tokio::spawn(async move {
            let _permit = root_op.acquire("p", Usage::default()).await.unwrap();
            tx.send("root").unwrap();
        });
        queued(&s, 2).await;
        // Set the effective age under the state lock instead of relying on sleeps.
        {
            let now = Instant::now();
            for p in s.lock().queue.values_mut() {
                p.since = if aged && !p.claim.root { now - PRIORITY_AGE } else { now };
            }
        }
        drop(held);
        let first = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap();
        assert_eq!(first, Some(if aged { "child" } else { "root" }));
        child_task.await.unwrap();
        root_task.await.unwrap();
        assert_eq!(s.snapshot().active, 0);
    }
}

#[tokio::test]
async fn cooldown_rechecks_held_permit_and_wakes_queued_attempt() {
    let s = fixture(json!({"max_concurrent":2,"root_reserve":0,"queue_timeout_ms":2000,
        "providers":{"p":{"max_concurrent":2,"cooldown_ms":500},"q":{}}}));
    let root = s.new_orchestration().unwrap();
    let mut a = root.open(1).unwrap();
    let mut running = a.acquire("p", Usage::default()).await.unwrap();
    running.begin().unwrap();
    let mut b = root.open(2).unwrap();
    let mut held = b.acquire("p", Usage::default()).await.unwrap();
    let mut c = root.open(3).unwrap();
    let task = tokio::spawn(async move {
        let mut p = c.acquire("p", Usage::default()).await.unwrap();
        p.begin().unwrap();
        p.finish(Outcome::Terminal, Usage::default(), false).unwrap();
    });
    queued(&s, 1).await;
    running.finish(Outcome::Terminal, Usage::default(), true).unwrap();
    assert_eq!(held.begin(), Err(Error::Cooldown));
    drop(held);
    tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    assert_eq!(s.snapshot().providers["p"].recent_requests, 2);
}

#[tokio::test]
async fn overage_rechecks_reserved_attempt_and_cancellation_after_begin_is_terminal() {
    let s = fixture(json!({"orchestration":{"max_tokens":5,"max_depth":1}}));
    let root = s.new_orchestration().unwrap();
    let child = root.child().unwrap();
    assert_eq!(child.child().err(), Some(Error::DepthLimit));
    let mut a = root.open(1).unwrap();
    let cancel = a.cancellation();
    let mut running = a.acquire("p", usage(2, 0)).await.unwrap();
    running.begin().unwrap();
    let mut b = child.open(2).unwrap();
    let mut held = b.acquire("q", usage(3, 0)).await.unwrap();
    cancel.cancel();
    cancel.cancelled().await;
    assert_eq!(s.snapshot().active, 2); // cancellation is not transport termination
    let u = running.finish(Outcome::RetrySafe, usage(4, 0), false).unwrap();
    assert!(u.exceeded_estimate);
    assert!(!u.over_budget);
    assert_eq!(held.begin(), Err(Error::BudgetLimit));
    drop(held);
    assert_eq!(a.acquire("q", Usage::default()).await.err(), Some(Error::Terminal));
    assert!(b.acquire("q", usage(1, 0)).await.is_ok());
}

#[tokio::test]
async fn zero_budgets_and_wrong_phase_are_fail_closed() {
    let s = fixture(json!({"agent":{"max_tokens":0,"max_cost_microusd":0,"max_depth":0}}));
    let root = s.new_orchestration().unwrap();
    assert_eq!(root.child().err(), Some(Error::DepthLimit));
    let mut op = root.open(1).unwrap();
    assert_eq!(op.acquire("p", usage(1, 0)).await.err(), Some(Error::BudgetLimit));
    assert_eq!(op.acquire("p", usage(0, 1)).await.err(), Some(Error::BudgetLimit));
    let p = op.acquire("p", Usage::default()).await.unwrap();
    assert_eq!(p.finish(Outcome::RetrySafe, Usage::default(), false), Err(Error::WrongPhase));
    assert_eq!(s.snapshot().active, 0);
    assert_eq!(s.snapshot().providers["p"].recent_requests, 0);
    assert!(op.acquire("p", Usage::default()).await.is_ok());
}

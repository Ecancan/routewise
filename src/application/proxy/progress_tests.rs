//! Exercise both bounded SSE sinks, not just the retained journal window.
use super::*;
use crate::api::server::Msg;
use std::{sync::mpsc, thread};
use tokio::sync::mpsc::Receiver;

const LIMIT: Duration = Duration::from_secs(10);
const GAP: &str = "[Progress gap: some worker updates were skipped.]\n";

// Distinct allowlisted tool tuples identify each event without exposing seq or turn.
fn tools(label: &str, n: usize) -> [&str; 4] {
    let digits = [
        "Bash", "Glob", "Grep", "Agent", "Edit", "Task", "Write", "Skill",
    ];
    [label, digits[n / 64], digits[n / 8 % 8], digits[n % 8]]
}

fn emit(sid: &str, label: &str, n: usize) {
    let parts: Vec<_> = tools(label, n)
        .iter()
        .map(|name| json!({"type":"tool_call", "name":name, "input":"PRIVATE"}))
        .collect();
    live_events::claude(sid, "stream", json!({"parts":parts}));
}

fn expected(label: &str, n: usize) -> String {
    tools(label, n)
        .iter()
        .map(|name| format!("▸ {name}\n"))
        .collect()
}

fn next(rx: &mut Receiver<Msg>) -> Option<String> {
    let deadline = Instant::now() + LIMIT;
    loop {
        assert!(Instant::now() < deadline, "SSE timeout");
        match rx.try_recv() {
            Ok(Msg::Open { status: 200 }) => continue,
            Ok(Msg::Data(bytes)) => {
                let line = std::str::from_utf8(&bytes).unwrap();
                let v: Value = serde_json::from_str(line.strip_prefix("data: ").unwrap()).unwrap();
                assert_eq!(v["model"], "auto");
                let delta = &v["choices"][0]["delta"];
                if delta == &json!({"role":"assistant", "content":""}) {
                    continue;
                }
                let text = delta["reasoning_content"].as_str().unwrap();
                assert_eq!(delta, &json!({"reasoning_content":text}));
                return Some(text.into());
            }
            Ok(_) => panic!("unexpected response"),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return None,
            Err(_) => thread::sleep(Duration::from_millis(2)),
        }
    }
}

fn burst(size: usize, only_b: bool, lost: usize) {
    let sid = util::uuid_hex();
    let (a, mut ra) = Sink::new();
    let (b, mut rb) = Sink::new();
    let (cmd, commands) = mpsc::channel();
    let (ack, written) = mpsc::channel();
    let session = sid.clone();
    let slow = thread::spawn(move || {
        with_heartbeat(&json!({"stream":true}), &a, &session, || {
            for n in commands {
                emit(&session, "Read", n);
                ack.send(()).unwrap();
            }
        });
    });
    let write_a = |n| {
        cmd.send(n).unwrap();
        written.recv_timeout(LIMIT).unwrap();
    };
    write_a(0);
    assert_eq!(next(&mut ra), Some(expected("Read", 0)));
    let start = ra.max_capacity() + 2;
    for n in 1..start {
        write_a(n);
    }
    let deadline = Instant::now() + LIMIT;
    while ra.len() != ra.max_capacity() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    // Let the extra write block even if it was in the next poll batch.
    thread::sleep(Duration::from_millis(LIVE_POLL_MS + 50));
    let (mut na, mut nb, mut read_b) = (start, 0, 0);
    // Require B to catch up before its next batch, regardless of scheduling.
    let (tx, progress) = mpsc::channel();
    let fast = thread::spawn(move || {
        while let Some(text) = next(&mut rb) {
            tx.send(text).unwrap();
        }
    });
    with_heartbeat(&json!({"stream":true}), &b, &sid, || {
        for i in 0..size {
            if !only_b && i % 2 == 0 {
                write_a(na);
                na += 1;
            } else {
                emit(&sid, "WebFetch", nb);
                nb += 1;
            }
            if i % 80 == 79 {
                while read_b < nb {
                    assert_eq!(
                        progress.recv_timeout(LIMIT).unwrap(),
                        expected("WebFetch", read_b)
                    );
                    read_b += 1;
                }
            }
        }
    });
    drop(b);
    fast.join().unwrap();
    assert_eq!(
        progress.iter().collect::<Vec<_>>(),
        (read_b..nb)
            .map(|n| expected("WebFetch", n))
            .collect::<Vec<_>>()
    );
    // Stop A before unblocking its pending send: the final drain must
    // account for the burst even if no further poll or write occurs.
    assert_eq!(ra.len(), ra.max_capacity());
    drop(cmd);
    let actual: Vec<_> = std::iter::from_fn(|| next(&mut ra)).collect();
    slow.join().unwrap();
    let mut want: Vec<_> = (1..start).map(|n| expected("Read", n)).collect();
    if lost > 0 {
        want.push(GAP.to_owned());
    }
    want.extend((start + lost..na).map(|n| expected("Read", n)));
    let journal = std::fs::read_to_string(live_events::file_for(&sid)).unwrap();
    std::fs::remove_file(live_events::file_for(&sid)).unwrap();
    assert_eq!(journal.lines().count(), 200);
    assert!(!journal.contains("PRIVATE"));
    assert_eq!(actual, want, "burst={size} only_b={only_b}");
}

#[test]
fn heartbeat_gap_is_turn_local_and_precedes_retained_progress() {
    burst(200, false, 0);
    burst(240, true, 0);
    burst(201, false, 1);
    burst(240, false, 20);
}

#[test]
fn fully_evicted_progress_is_reported_once_even_without_a_surviving_row() {
    let sid = util::uuid_hex();
    let turn = live_events::StreamTurn::new(&sid, util::uuid_hex());
    let mut seen = 0;
    // A reader thread like Claude's emits one visible event plus a silent row.
    live_events::with_context(Some(turn.clone()), || {
        let context = live_events::current_context();
        thread::scope(|s| {
            s.spawn(|| {
                live_events::with_context(context, || {
                    emit(&sid, "Read", 0);
                    live_events::claude(&sid, "done", json!({}));
                })
            });
        });
    });
    for _ in 0..200 {
        live_events::codex(&sid, "done", json!({}));
    }
    assert_eq!(turn.progress(&mut seen), [GAP]);
    assert!(turn.progress(&mut seen).is_empty());
    live_events::with_context(Some(turn.clone()), || {
        for _ in 0..201 {
            live_events::claude(&sid, "stream", json!({}));
        }
        emit(&sid, "Edit", 1);
    });
    assert_eq!(turn.progress(&mut seen), [expected("Edit", 1)]);
    assert!(turn.progress(&mut seen).is_empty());
    std::fs::remove_file(live_events::file_for(&sid)).unwrap();
}

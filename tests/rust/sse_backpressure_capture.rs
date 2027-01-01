//! RW-AUDIT-29. Exercise the actual journal, relay, bounded Sink and SSE bytes.
use super::{with_heartbeat, LIVE_POLL_MS};
use crate::{
    persistence::live_events,
    api::server::{Msg, Sink},
    {util},
};
use serde_json::{json, Value};
use std::{fs, sync::mpsc, thread, time::{Duration, Instant}};
use tokio::sync::mpsc::Receiver;

const LIMIT: Duration = Duration::from_secs(8);

fn frame(rx: &mut Receiver<Msg>) -> Option<String> {
    let until = Instant::now() + LIMIT;
    loop {
        match rx.try_recv() {
            Ok(Msg::Data(d)) => return Some(String::from_utf8(d).unwrap()),
            Ok(_) => panic!("unexpected response"),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return None,
            Err(_) => {
                assert!(Instant::now() < until, "SSE timeout");
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

// The event's allowlisted tool tuple survives metadata filtering and uniquely
// identifies (turn, ordinal) even though the SSE serializer omits journal seq.
fn writer(sid: String, prefix: &str) -> (mpsc::Sender<usize>, mpsc::Receiver<Value>, Receiver<Msg>, thread::JoinHandle<()>) {
    let (sink, mut rx) = Sink::new();
    let (cmd, commands) = mpsc::channel::<usize>();
    let (ack, records) = mpsc::channel();
    let prefix = prefix.to_string();
    let join = thread::spawn(move || {
        let names = ["Bash", "Glob", "Grep", "Agent", "Edit", "Task", "Write", "Skill"];
        with_heartbeat(&json!({"stream":true}), &sink, &sid, || {
            let turn = live_events::current_turn().unwrap();
            for n in commands {
                let tools = [prefix.as_str(), names[n/64], names[n/8%8], names[n%8]];
                let parts: Vec<_> = tools.iter().map(|t| json!({"type":"tool_call","name":t})).collect();
                live_events::claude(&sid,"stream",json!({"parts":parts}));
                // The driver waits for each ACK before allowing the next append.
                let raw = fs::read_to_string(live_events::file_for(&sid)).unwrap();
                let row: Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
                assert_eq!(row["turn"],turn);
                assert_eq!(row["detail"]["calls"],json!(tools));
                ack.send(row).unwrap();
            }
        });
    });
    assert!(matches!(rx.blocking_recv(),Some(Msg::Open{status:200})));
    (cmd, records, rx, join)
}

fn run(case: &str, burst: usize, only_b: bool) {
    let sid = util::uuid_hex();
    let (a, ack_a, mut ra, ja) = writer(sid.clone(),"Read");
    let (b, ack_b, mut rb, jb) = writer(sid.clone(),"WebFetch");
    let mut rows = Vec::new();
    let mut out_a = String::new();
    let mut out_b = String::new();
    let mut na = 0;
    let mut nb = 0;
    let mut emit = |is_a:bool| {
        let (tx, rx, n) = if is_a {(&a,&ack_a,&mut na)} else {(&b,&ack_b,&mut nb)};
        tx.send(*n).unwrap();
        *n+=1;
        rows.push(rx.recv_timeout(LIMIT).unwrap());
    };
    // Let the reader consume its first progress update, then stop reading A.
    emit(true);
    out_a.push_str(&frame(&mut ra).unwrap());
    let capacity = ra.max_capacity();
    assert_eq!(capacity,16);
    for _ in 0..=capacity {emit(true);}
    let until = Instant::now()+LIMIT;
    while ra.len()!=capacity {
        assert!(Instant::now()<until,"A not full");
        thread::sleep(Duration::from_millis(2));
    }
    // Even if the previous batch ended at exactly 16, let the 17th write block.
    thread::sleep(Duration::from_millis(LIVE_POLL_MS+50));
    for i in 0..burst {
        emit(!only_b && i%2==0);
        if i%80==79 {
            // Consume B while A remains blocked; B must catch up before the next batch.
            let want = if only_b {i+1} else {(i+1)/2};
            while out_b.matches("▸ WebFetch").count()<want {out_b.push_str(&frame(&mut rb).unwrap());}
        }
    }
    drop(emit);
    assert_eq!(ra.len(),capacity);
    let kept = fs::read_to_string(live_events::file_for(&sid)).unwrap();
    let window:Vec<Value> = kept.lines().map(|s|serde_json::from_str(s).unwrap()).collect();
    assert_eq!(window,rows[rows.len()-200..]);
    assert!(rows.windows(2).all(|w|w[0]["seq"].as_u64() < w[1]["seq"].as_u64()));
    assert_ne!(rows.first().unwrap()["turn"], rows.iter().find(|x|x["detail"]["calls"][0]=="WebFetch").unwrap()["turn"]);
    drop(b);
    while let Some(s)=frame(&mut rb){out_b.push_str(&s);}
    jb.join().unwrap();
    drop(a);
    while let Some(s)=frame(&mut ra){out_a.push_str(&s);}
    ja.join().unwrap();
    let root = crate::persistence::paths::var_dir().join(case);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("A.sse"),&out_a).unwrap();
    fs::write(root.join("B.sse"),&out_b).unwrap();
    fs::write(root.join("committed.json"),serde_json::to_vec(&rows).unwrap()).unwrap();
    fs::write(root.join("retained.jsonl"),kept).unwrap();
    fs::remove_file(live_events::file_for(&sid)).unwrap();
    println!("{case}: blocked_queue={capacity} burst={burst} A={}/{na} B={}/{nb}",out_a.matches("▸ Read").count(),out_b.matches("▸ WebFetch").count());
}

#[test]
#[ignore = "standalone isolated QA capture; writes fixture output"]
fn captures_streams_under_backpressure() {
    assert!(std::env::var_os("ROUTEWISE_VAR_DIR").is_some());
    run("boundary",200,false);
    run("first_eviction",201,false);
    run("overflow",240,false);
    run("unrelated",240,true);
}

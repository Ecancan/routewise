//! Verifies conversation and tool-result retention across compaction and worker resume.
use super::*;
use std::{fs, os::unix::fs::PermissionsExt};
const MODEL: &str = "claude-test";
const PROVIDER: &str = "claude-code";
const V1: &str = "D1=BLUE-101";
const V2: &str = "D1=GREEN-202";
const D2: &str = "D2=CSV-303";
const D3: &str = "D3=UTC-404";
const CALL: &str = r#"lookup({"key":"OBJ-505"})"#;
const RESULT: &str = "TOOL RESULT: VALUE-606";
fn msg(role: &str, content: &str) -> Value { json!({"role":role,"content":content}) }
fn visible(s: &str, req: &str, corrected: bool) -> Value {
    let active = match (s.rfind(V1), s.rfind(V2)) {
        (Some(a), Some(b)) if a > b => "v1",
        (_, Some(_)) => "v2", (Some(_), _) => "v1", _ => "none"
    };
    let pair = s.matches(CALL).count()==1 && s.matches(RESULT).count()==1 && s.find(CALL)<s.find(RESULT);
    let n = [active == if corrected {"v2"} else {"v1"}, s.contains(D2), s.contains(D3)].iter().filter(|x| **x).count();
    json!({"decisions":n,"active":active,"v1":s.contains(V1),"v2":s.contains(V2),"d2":s.contains(D2),"d3":s.contains(D3),
           "call":s.contains(CALL),"result":s.contains(RESULT),"pair":pair,"last":s.trim_end().ends_with(req),
           "pass":n==3 && pair && s.trim_end().ends_with(req)})
}
fn effective(sid: &str, m: &[Value]) -> Vec<Value> {
    cached(sid,m).map(|e| build(m,e.covered,&e.summary,60)).unwrap_or_else(|| m.to_vec())
}
fn pad(sid: &str, m: &mut [Value], index: usize, goal: usize) {
    let len: usize = effective(sid,m).iter().map(|v|v.to_string().chars().count()).sum();
    m[index]["content"]=json!("x".repeat(goal*4-len));
    assert_eq!(estimate_tokens(&effective(sid,m)),goal);
}
#[test]
#[ignore = "standalone isolated QA; no live provider"]
fn retention() {
    let root=tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME",root.path());
    std::env::set_var("ROUTEWISE_VAR_DIR",root.path());
    assert_eq!(crate::persistence::paths::var_dir(),root.path());
    let exe=root.path().join("capture");
    fs::write(&exe,r#"#!/bin/sh
set -eu
/bin/cat > stdin.txt
printf '%s\n' "$@" > argv.txt
session=$(/bin/cat next.txt)
while [ "$#" -gt 0 ]; do
if [ "$1" = '--resume' ]; then session=$2; break; fi
shift
done
printf '{"type":"assistant","message":{"usage":{"input_tokens":%s}}}\n' "$(/bin/cat usage.txt)"
printf '{"type":"result","result":"ACK","is_error":false,"session_id":"%s"}\n' "$session"
"#).unwrap();
    fs::set_permissions(&exe,fs::Permissions::from_mode(0o700)).unwrap();
    let mut failed=vec![];
    let mut rotations=0;
    for goal in [5999,6000,6001] {
        for worker in [5999,6000,6001] {
            let sid=format!("qa-{goal}-{worker}");
            let dir=root.path().join(&sid);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("usage.txt"),worker.to_string()).unwrap();
            let cfg=json!({"context_compaction":{"windows":{"claude-code":10000}},
                "claude_worker":{"binary":exe,"enabled":true,"install_skills":false,"workdir":dir,"timeout_seconds":10}});
            assert!(summarizer(&cfg,PROVIDER,MODEL).is_none());
            let mut m=vec![msg("user",&format!("{V1}; {D2}; {D3}")),msg("assistant",""),msg("user","Look up the object."),
                json!({"role":"assistant","content":"","tool_calls":[{"id":"tc-707","type":"function","function":{"name":"lookup","arguments":r#"{"key":"OBJ-505"}"#}}]}),
                json!({"role":"tool","tool_call_id":"tc-707","content":"VALUE-606"}), msg("user","TASK-1")];
            let mut session=String::new();
            let mut delivered=String::new();
            let mut covered=0;
            for (i,req) in ["TASK-1","TASK-UPDATE","TASK-2","TASK-FINAL"].iter().enumerate() {
                match i {
                    0 => pad(&sid,&mut m,1,if goal>6000 {goal} else {900}),
                    1 => m.push(msg("user",&format!("Replace D1. Only {V2} is valid. {req}"))),
                    2 => {
                        m.push(msg("user",&"b".repeat(8500)));
                        let index=m.len();
                        m.push(msg("assistant",""));
                        m.push(msg("user",req));
                        // Reserve the final request + actual fixed ACK in the no-summary controls.
                        let extra=if goal>6000 {0} else {msg("assistant","ACK").to_string().len()+msg("user","TASK-FINAL").to_string().len()};
                        let used:usize=effective(&sid,&m).iter().map(|v|v.to_string().len()).sum();
                        m[index]["content"]=json!("x".repeat(goal*4-extra-used));
                    },
                    _ => m.push(msg("user",req))
                }
                let raw=json!({"messages":m});
                let pre=estimate_tokens(&effective(&sid,&m));
                if (goal<=6000 && i==3) || (goal>6000 && i==2) { assert_eq!(pre,goal); }
                let mut beat=false;
                let body=prepare_with(&cfg,&raw,&sid,PROVIDER,MODEL,|f|{beat=true;f()}).unwrap_or_else(||raw.clone());
                let messages=body["messages"].as_array().unwrap();
                let entry=cached(&sid,&m);
                let now=entry.as_ref().map_or(0,|e|e.covered);
                let changed=now>covered;
                assert_eq!(changed,pre>6000);
                assert_eq!(beat,changed);
                if goal>6000 { assert_eq!(changed,i==0 || i==2); }
                covered=now;
                let full=claude_worker::render(messages,0,400000);
                let orig=visible(&claude_worker::render(&m,0,400000),req,i>0);
                assert_eq!(orig["pass"],true);
                let structured=messages.windows(2).any(|w|w[0]==m[3] && w[1]==m[4]);
                let next=format!("{sid}-{i}");
                fs::write(dir.join("next.txt"),&next).unwrap();
                let mut replayed = false;
                let reply=claude_worker::complete(&body,MODEL,&sid,&cfg,&mut replayed).unwrap();
                assert!(!replayed);
                let stdin=fs::read_to_string(dir.join("stdin.txt")).unwrap();
                let argv=fs::read_to_string(dir.join("argv.txt")).unwrap();
                let resume=argv.lines().skip_while(|s|*s!="--resume").nth(1);
                let mode=if let Some(prior)=resume {
                    assert_eq!(prior,session); delivered.push('\n'); "resume"
                } else {
                    delivered.clear(); session=next;
                    assert!(stdin.ends_with(&full));
                    if stdin.contains("This is a fresh worker session:") {"rotate"} else {"fresh"}
                };
                if i==1 || i==3 {assert_eq!(mode,if worker>6000 {"rotate"} else {"resume"});}
                rotations += usize::from(mode == "rotate");
                let rows = crate::persistence::ledger::activity(&json!({"kind":"compaction"}).as_object().unwrap().clone(), 200, None, 1).unwrap();
                assert_eq!(rows["total"], rotations);
                if mode == "rotate" {
                    let row = &rows["events"][0];
                    assert_eq!(row["reason"], "worker_rotation");
                    assert_eq!(row["compaction_before_tokens"], worker);
                    assert!(row["compaction_after_tokens"].is_null());
                    assert_eq!(row["session"], "");
                }
                delivered.push_str(&stdin);
                let db=util::read_json(&root.path().join("claude_worker_sessions.json")).unwrap();
                assert_eq!(db[&sid]["context_tokens"],worker);
                assert_eq!(db[&sid]["claude_session"],session);
                let at_body=visible(&full,req,i>0);
                let summary=entry.as_ref().map(|e|visible(&e.summary,req,i>0));
                let at_worker=visible(&delivered,req,i>0);
                let ok=at_body["pass"]==true && at_worker["pass"]==true && stdin.trim_end().ends_with(req);
                let row=json!({"sid":sid,"goal":goal,"worker":worker,"task":req,"raw":estimate_tokens(&m),"effective":pre,"after":estimate_tokens(messages),
                    "covered":covered,"new_summary":changed,"mode":mode,"original":orig,"structured_pair":structured,"body":at_body,
                    "summary":summary,"stdin":visible(&stdin,req,i>0),"session":at_worker,"pass":ok});
                println!("AUDIT29 {row}");
                if !ok {failed.push(format!("{sid}/{req}"));}
                let ack=reply["choices"][0]["message"].clone();
                assert_eq!(ack["content"],"ACK");
                m.push(ack);
            }
        }
    }
    assert!(failed.is_empty(),"retention failed: {failed:?}");
}

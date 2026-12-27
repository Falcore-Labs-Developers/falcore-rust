use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use falcore::{Approve, Decision, ErrorKind, Falcore, ScoreOptions, Status};
use serde_json::{json, Value};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs").join("fixtures").join(name)).unwrap())
        .unwrap()
}
fn client(server: &MockServer) -> Falcore {
    Falcore::builder()
        .api_key("fal_live_SECRETSECRETSECRET1234567890")
        .base_url(server.uri())
        .max_retries(0)
        .build()
        .unwrap()
}
fn json_resp(body: Value, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(body)
        .insert_header("x-request-id", "req_0123456789abcdef0123")
}
fn frame(event: &str, data: Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        json!({"event": event, "request_id": "req_x", "session_id": "s", "data": data})
    )
}
fn sse(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/event-stream")
}
fn done() -> String {
    frame(
        "done",
        json!({"summary": {"reply": "All placed.", "status": "completed"}, "files": [], "usage": {"plumes": 0}}),
    )
}
fn bodies(server_log: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    server_log.lock().unwrap().clone()
}

struct ToolServer(Arc<Mutex<Vec<Value>>>, Arc<AtomicUsize>);
impl Respond for ToolServer {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        self.0.lock().unwrap().push(serde_json::from_slice(&r.body).unwrap());
        let turns = [
            frame("started", json!({}))
                + &frame(
                    "tool_call",
                    json!({"tool_call_id": "tc1", "tool_name": "place_clip", "arguments": {"file_id": "fil_1", "start": 2.5}}),
                ),
            frame("started", json!({})) + &frame("tool_call", json!({"tool_call_id": "tc2", "tool_name": "missing_tool", "arguments": {}})),
            frame("started", json!({})) + &done(),
        ];
        sse(turns[self.1.fetch_add(1, Ordering::SeqCst).min(2)].clone())
    }
}

#[tokio::test]
async fn the_tool_runner_registers_runs_tools_and_answers_until_done() {
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(vec![]));
    Mock::given(path("/v1/chat"))
        .respond_with(ToolServer(log.clone(), Arc::new(AtomicUsize::new(0))))
        .mount(&server)
        .await;
    Mock::given(path("/v1/tools"))
        .respond_with(json_resp(json!({"success": true, "request_id": "r", "data": {"registered": 1}}), 200))
        .mount(&server)
        .await;
    let runner = client(&server).tool_runner("premiere").editor_context(|| json!({"playhead": 12.0})).tool(
        "place_clip",
        "Place a clip",
        json!({"type": "object"}),
        |call| Ok(json!({"track": 2, "offset": call.arguments["start"]})),
    );
    runner.register().await.unwrap();
    let reg: Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert_eq!(
        reg,
        json!({"client_id": "premiere", "tools": [{"name": "place_clip", "description": "Place a clip", "input_schema": {"type": "object"}}], "mode": "replace"})
    );
    let env = runner.run("s", Some("Put the whoosh at 2.5 s"), None, None, None).await.unwrap();
    assert_eq!(env.reply(), Some("All placed."));
    let log = bodies(&log);
    assert_eq!(log.len(), 3);
    assert_eq!(log[0]["input"], json!({"prompt": "Put the whoosh at 2.5 s"}));
    assert_eq!(log[0]["editor_context"], json!({"playhead": 12.0}));
    assert_eq!(
        log[1]["client_tool_result"],
        json!({"tool_call_id": "tc1", "result": {"success": true, "data": {"track": 2, "offset": 2.5}}})
    );
    assert_eq!(log[2]["client_tool_result"]["tool_call_id"], "tc2");
    assert_eq!(log[2]["client_tool_result"]["result"]["success"], false);
}

#[tokio::test]
async fn a_failing_handler_is_reported_and_the_loop_is_bounded() {
    let server = MockServer::start().await;
    let log = Arc::new(Mutex::new(vec![]));
    Mock::given(path("/v1/chat"))
        .respond_with(ToolServer(log.clone(), Arc::new(AtomicUsize::new(0))))
        .mount(&server)
        .await;
    let runner = client(&server)
        .tool_runner("c")
        .tool("place_clip", "d", json!({}), |_| Err("timeline locked".into()));
    runner.run("s", Some("go"), None, None, None).await.unwrap();
    assert_eq!(
        bodies(&log)[1]["client_tool_result"]["result"],
        json!({"success": false, "error": "timeline locked"})
    );

    let server = MockServer::start().await;
    Mock::given(path("/v1/chat"))
        .respond_with(sse(frame("tool_call", json!({"tool_call_id": "t", "tool_name": "x", "arguments": {}}))))
        .mount(&server)
        .await;
    let runner = client(&server)
        .tool_runner("c")
        .max_turns(3)
        .tool_async("x", "d", json!({}), |_| async { Ok(json!(null)) });
    assert!(runner.run("s", Some("go"), None, None, None).await.unwrap_err().to_string().contains("3 turns"));

    let server = MockServer::start().await;
    Mock::given(path("/v1/chat"))
        .respond_with(sse(frame("needs_video", json!({}))))
        .mount(&server)
        .await;
    assert!(client(&server)
        .tool_runner("c")
        .run("s", Some("x"), None, None, None)
        .await
        .unwrap_err()
        .to_string()
        .contains("upload_video"));
}

struct ScoreServer(Arc<Mutex<Vec<Value>>>);
impl Respond for ScoreServer {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&r.body).unwrap();
        self.0.lock().unwrap().push(body.clone());
        if body["options"]["async"] == json!(true) {
            let rid = if body["input"]["prompt"] == "PROCEED" { "req_f" } else { "req_p" };
            return json_resp(
                json!({"success": true, "request_id": rid, "status": "queued", "data": {"request": {"id": rid, "status": "queued"}}}),
                202,
            );
        }
        json_resp(
            json!({"success": true, "request_id": "req_e", "status": "needs_input", "data": {"reply": "saved", "plan": {"version": 2, "markdown": body["plan_markdown"]}}}),
            200,
        )
    }
}

async fn score_server(log: Arc<Mutex<Vec<Value>>>) -> MockServer {
    let server = MockServer::start().await;
    let plan = json!({"success": true, "request_id": "req_p", "service": "catalyst", "session_id": "s", "status": "needs_input", "data": {"request": {"id": "req_p", "status": "needs_input"}, "result": {"reply": "plan ready", "plan": {"version": 1, "markdown": "# Plan v1"}}}, "files": [], "usage": {"plumes": 0}, "error": null});
    let files = json!({"success": true, "request_id": "req_f", "service": "catalyst", "session_id": "s", "status": "completed", "data": {"request": {"id": "req_f", "status": "completed"}, "result": {"reply": "done"}}, "files": [{"file_id": "fil_a", "kind": "audio", "role": "ambience", "format": "wav"}, {"file_id": "fil_b", "kind": "audio", "role": "foley", "format": "wav"}], "usage": {"plumes": 0}, "error": null});
    Mock::given(path("/v1/upload"))
        .respond_with(json_resp(fixture("upload.200.json"), 200))
        .mount(&server)
        .await;
    Mock::given(path("/v1/chat")).respond_with(ScoreServer(log)).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/v1/requests/req_p"))
        .respond_with(json_resp(plan, 200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/requests/req_f"))
        .respond_with(json_resp(files, 200))
        .mount(&server)
        .await;
    Mock::given(path("/v1/download"))
        .respond_with(json_resp(
            json!({"success": true, "request_id": "r", "data": {"url": format!("{}/v1/files/t", server.uri())}}),
            200,
        ))
        .mount(&server)
        .await;
    Mock::given(path_regex("/v1/files/t"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"RIFFdata".to_vec()))
        .mount(&server)
        .await;
    server
}

fn video() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("falcore-score-{}", falcore::new_idempotency_key()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("v.mp4");
    let mut data = b"\x00\x00\x00\x18ftypmp42".to_vec();
    data.extend(vec![b'x'; 100]);
    std::fs::write(&f, data).unwrap();
    (dir, f)
}

#[tokio::test]
async fn score_video_full_flow_with_an_edit() {
    let log = Arc::new(Mutex::new(vec![]));
    let server = score_server(log.clone()).await;
    let (dir, f) = video();
    let stages = Arc::new(Mutex::new(vec![]));
    let s2 = stages.clone();
    let r = client(&server)
        .sound_design()
        .score_video(
            &f,
            ScoreOptions {
                prompt: "ambience".into(),
                session_id: Some("s".into()),
                edit: Some(Arc::new(|p| format!("{p}\n- more"))),
                out_dir: Some(dir.join("out")),
                on_progress: Some(Arc::new(move |m| s2.lock().unwrap().push(m.to_string()))),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(r.approved);
    assert_eq!(r.plan_markdown.as_deref(), Some("# Plan v1\n- more"));
    let names: Vec<_> = r.downloaded.iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
    assert_eq!(names, vec!["01-ambience-fil_a.wav", "02-foley-fil_b.wav"]);
    assert_eq!(std::fs::read(&r.downloaded[0]).unwrap(), b"RIFFdata");
    assert_eq!(*stages.lock().unwrap(), vec!["uploading", "planning", "generating", "downloading"]);
    let log = bodies(&log);
    assert_eq!(log[0]["input"], json!({"prompt": "ambience", "video_id": "vid_e1608b5080dd4be6b8fcbf24"}));
    assert_eq!(log.iter().filter(|b| b.get("plan_markdown").is_some()).count(), 1);
    assert_eq!(log.last().unwrap()["input"], json!({"prompt": "PROCEED"}));
    assert_eq!(r.envelope.status, Status::Completed);
}

#[tokio::test]
async fn score_video_never_declines_and_replaces() {
    let log = Arc::new(Mutex::new(vec![]));
    let server = score_server(log.clone()).await;
    let (_d, f) = video();
    let c = client(&server);
    let never = c
        .sound_design()
        .score_video(
            &f,
            ScoreOptions {
                approve: Approve::Never,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!never.approved && never.files.is_empty() && never.plan_markdown.as_deref() == Some("# Plan v1"));
    assert!(bodies(&log).iter().all(|b| b["input"]["prompt"] != "PROCEED"));
    let declined = c
        .sound_design()
        .score_video(
            &f,
            ScoreOptions {
                approve: Approve::With(Arc::new(|_| Decision::Decline)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!declined.approved);
    let replaced = c
        .sound_design()
        .score_video(
            &f,
            ScoreOptions {
                approve: Approve::With(Arc::new(|_| Decision::Replace("# My plan".into()))),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(replaced.approved && replaced.plan_markdown.as_deref() == Some("# My plan") && replaced.files.len() == 2);
    let _ = ErrorKind::Other;
}

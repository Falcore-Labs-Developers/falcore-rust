//! A scripted fake Catalyst for the editor flow, served locally over HTTP/SSE (no network, no key, no real service).
//!
//! It speaks the contract of `editor-protocol-v1`: `POST /v1/tools` (with `capabilities`), `POST /v1/chat` as server-sent events with multi-call
//! `tool_call` frames (`batch_id`, `sequence`, `total`, `depends_on`), `client_tool_result` / `client_tool_results` (partial resume included),
//! `POST /v1/download` + `GET /v1/files/{id}`, `GET /v1/fetch/{session}` and `POST /v1/assets/regenerate`.
//!
//! Prompts pick the script:
//! - contains `sound design`: a turn of four calls (place three sounds, gain, cues, duck) for a client that registered `multi_call`, only the
//!   first call for any other client;
//! - contains `punchier` (or `regenerate`) and `foley`: ONLY the foley stem is regenerated and placed again; every other row is untouched.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub const SAMPLE_RATE: u32 = 8000;
/// The tool name of a placement call.
pub const PLACE: &str = "editor_place_sounds";
pub const AMBIENCE: &str = "trk_a1b2c3d4e5f6a7b8c9d0";
pub const FOLEY: &str = "trk_0f0e0d0c0b0a09080706";
pub const SLAM: &str = "trk_1a2b3c4d5e6f708192a3";

/// One row of the fake session's timeline.
#[derive(Debug, Clone)]
pub struct Row {
    pub track_id: &'static str,
    pub chunk_id: &'static str,
    pub kind: &'static str,
    pub file_id: String,
    pub start: f64,
    pub end: f64,
    pub trim_start: f64,
    /// Length of the file and where its transient is (the fake builds the audio from these).
    pub file_seconds: f64,
    pub onset: f64,
}

#[derive(Default)]
pub struct State {
    pub base: String,
    pub registrations: Vec<Value>,
    pub chat: Vec<Value>,
    pub downloads: Vec<String>,
    pub regenerated: Vec<Value>,
    pub rows: Vec<Row>,
    /// File ids whose download link answers 404 (expired).
    pub expired: HashSet<String>,
    pending: Vec<(String, u32)>,
    answered: HashMap<String, bool>,
    counter: u32,
    /// How many chat requests to answer with a 503 before working (for the retry test).
    pub fail_chat_times: u32,
}

pub struct FakeCatalyst {
    pub server: MockServer,
    pub state: Arc<Mutex<State>>,
}

pub fn wav(seconds: f64, onset: f64) -> Vec<u8> {
    let n = (seconds * SAMPLE_RATE as f64) as usize;
    let mut data = Vec::with_capacity(44 + n * 2);
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&((36 + n * 2) as u32).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes()); // PCM
    data.extend_from_slice(&1u16.to_le_bytes()); // mono
    data.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    data.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&((n * 2) as u32).to_le_bytes());
    let at = (onset * SAMPLE_RATE as f64) as usize;
    for i in 0..n {
        let v: i16 = if i == at { 20000 } else { 0 };
        data.extend_from_slice(&v.to_le_bytes());
    }
    data
}

fn initial_rows() -> Vec<Row> {
    vec![
        Row {
            track_id: AMBIENCE,
            chunk_id: "chk_00000000000000000001",
            kind: "ambience",
            file_id: "fil_amb_1".into(),
            start: 0.0,
            end: 8.0,
            trim_start: 0.0,
            file_seconds: 8.0,
            onset: 0.0,
        },
        Row {
            track_id: FOLEY,
            chunk_id: "chk_00000000000000000002",
            kind: "foley",
            file_id: "fil_foley_1".into(),
            start: 2.0,
            end: 3.2,
            trim_start: 0.3,
            file_seconds: 1.5,
            onset: 0.5,
        },
        Row {
            track_id: SLAM,
            chunk_id: "chk_00000000000000000003",
            kind: "hard_sfx",
            file_id: "fil_slam_1".into(),
            start: 5.0,
            end: 6.0,
            trim_start: 0.0,
            file_seconds: 1.0,
            onset: 0.1,
        },
    ]
}

fn frame(event: &str, data: Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        json!({"event": event, "request_id": "req_fake", "session_id": "s", "data": data})
    )
}

fn file_ref(r: &Row) -> Value {
    json!({"file_id": r.file_id, "kind": "audio", "role": r.kind, "format": "wav", "duration": r.file_seconds, "plumes": 0})
}

fn place_item(r: &Row) -> Value {
    json!({
        "track_id": r.track_id, "file_id": r.file_id, "kind": r.kind, "lane": format!("{}_track_1", r.kind),
        "start_seconds": r.start, "trim_start_seconds": r.trim_start, "trim_end_seconds": 0.0, "visible_seconds": r.end - r.start,
        "gain_db": 0.0, "fade_in_seconds": 0.0, "fade_out_seconds": 0.0
    })
}

impl State {
    fn call(&mut self, name: &str, args: Value, files: Vec<Value>, batch: Option<(&str, u32, u32, Option<u32>)>) -> Value {
        self.counter += 1;
        let id = format!("tc_{}", self.counter);
        let seq = batch.map(|b| b.1).unwrap_or(1);
        self.pending.push((id.clone(), seq));
        let mut c = json!({"tool_call_id": id, "tool_name": name, "arguments": args, "files": files});
        if let Some((batch_id, sequence, total, dep)) = batch {
            c["batch_id"] = json!(batch_id);
            c["sequence"] = json!(sequence);
            c["total"] = json!(total);
            c["depends_on"] = json!(dep);
        }
        c
    }

    fn done(&self, reply: &str, status: &str, calls: &[Value]) -> String {
        let mut summary = json!({"reply": reply, "status": status});
        if let Some(first) = calls.first() {
            summary["pending_client_action"] = first.clone();
            if calls.len() > 1 {
                summary["pending_client_actions"] = json!(calls);
            }
        }
        frame("done", json!({"summary": summary, "files": [], "usage": {"plumes": 0}}))
    }

    fn chat(&mut self, body: &Value) -> String {
        self.chat.push(body.clone());
        let caps = self
            .registrations
            .iter()
            .rev()
            .find(|r| r["client_id"] == body["client_id"])
            .map(|r| r["capabilities"].clone())
            .unwrap_or(Value::Null);
        let multi = caps["multi_call"] == json!(true);
        let max_calls = caps["max_calls"].as_u64().unwrap_or(1) as usize;

        let mut answers: Vec<(String, bool)> = vec![];
        if let Some(a) = body.get("client_tool_result").filter(|v| v.is_object()) {
            answers.push((a["tool_call_id"].as_str().unwrap_or("").to_string(), a["result"]["success"] == json!(true)));
        }
        for a in body["client_tool_results"].as_array().into_iter().flatten() {
            answers.push((a["tool_call_id"].as_str().unwrap_or("").to_string(), a["result"]["success"] == json!(true)));
        }
        if !answers.is_empty() {
            for (id, ok) in &answers {
                if !self.pending.iter().any(|(p, _)| p == id) {
                    return frame(
                        "error",
                        json!({"code": "INVALID_REQUEST", "message": format!("Unknown tool_call_id {id}."), "retryable": false}),
                    );
                }
                self.answered.insert(id.clone(), *ok);
            }
            let missing: Vec<String> = self
                .pending
                .iter()
                .filter(|(p, _)| !self.answered.contains_key(p))
                .map(|(p, _)| p.clone())
                .collect();
            if !missing.is_empty() {
                // Partial resume: the batch stays open, nothing is sent again.
                return frame("started", json!({}))
                    + &self.done(
                        &format!("Waiting for {} more answer(s): {}", missing.len(), missing.join(", ")),
                        "needs_input",
                        &[],
                    );
            }
            let (placed, failed) = (
                self.answered.values().filter(|ok| **ok).count(),
                self.answered.values().filter(|ok| !**ok).count(),
            );
            let total = self.pending.len();
            self.pending.clear();
            self.answered.clear();
            let reply = if total == 1 && failed == 0 {
                "All placed.".to_string()
            } else {
                format!("{placed} placed, {failed} failed")
            };
            return frame("started", json!({})) + &self.done(&reply, if failed > 0 { "failed" } else { "completed" }, &[]);
        }

        let prompt = body["input"]["prompt"].as_str().unwrap_or("").to_lowercase();
        if prompt.contains("sound design") {
            self.pending.clear();
            self.answered.clear();
            let rows = self.rows.clone();
            let files: Vec<Value> = rows.iter().map(file_ref).collect();
            let items: Vec<Value> = rows.iter().map(place_item).collect();
            let mut plan: Vec<(&str, Value, Option<u32>)> = vec![
                (PLACE, json!({"items": items}), None),
                ("editor_set_gain", json!({"track_ids": [AMBIENCE], "db": -6.0, "mode": "set"}), Some(1)),
                ("editor_mark_cues", json!({"markers": [{"seconds": 5.0, "name": "door slam"}]}), None),
                ("editor_duck", json!({"under": "hard_sfx", "reduce_db": 8.0, "fade_seconds": 0.25}), Some(1)),
            ];
            let n = if multi { plan.len().min(max_calls.max(1)) } else { 1 };
            plan.truncate(n);
            let mut calls = vec![];
            for (i, (name, args, dep)) in plan.into_iter().enumerate() {
                let f = if i == 0 { files.clone() } else { vec![] };
                let batch = if multi { Some(("batch_1", i as u32 + 1, n as u32, dep)) } else { None };
                calls.push(self.call(name, args, f, batch));
            }
            let mut out = frame("started", json!({}));
            for c in &calls {
                out += &frame("tool_call", c.clone());
            }
            return out + &self.done("Placing the sounds in your editor.", "needs_input", &calls);
        }
        if (prompt.contains("punchier") || prompt.contains("regenerate")) && prompt.contains("foley") {
            // Only the foley stem changes: a new file, a new onset, new trim and start. Every other row is left as it is.
            let row = self.rows.iter_mut().find(|r| r.track_id == FOLEY).unwrap();
            *row = Row {
                file_id: "fil_foley_2".into(),
                start: 1.9,
                end: 3.3,
                trim_start: 0.1,
                file_seconds: 1.5,
                onset: 0.4,
                ..row.clone()
            };
            let row = row.clone();
            self.pending.clear();
            self.answered.clear();
            let call = self.call(PLACE, json!({"items": [place_item(&row)]}), vec![file_ref(&row)], None);
            return frame("started", json!({}))
                + &frame("file", file_ref(&row))
                + &frame("tool_call", call.clone())
                + &self.done("A punchier foley take, placed.", "needs_input", &[call]);
        }
        frame("started", json!({})) + &self.done("Tell me what to do with the sounds.", "completed", &[])
    }
}

struct Chat(Arc<Mutex<State>>);
impl Respond for Chat {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        let mut st = self.0.lock().unwrap();
        if st.fail_chat_times > 0 {
            st.fail_chat_times -= 1;
            st.chat.push(body);
            return ResponseTemplate::new(503).set_body_json(json!({"success": false, "error": {"code": "SERVER_BUSY", "message": "busy", "retryable": true}}));
        }
        ResponseTemplate::new(200).set_body_raw(st.chat(&body).into_bytes(), "text/event-stream")
    }
}

struct Tools(Arc<Mutex<State>>);
impl Respond for Tools {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        let names: Vec<Value> = body["tools"].as_array().into_iter().flatten().map(|t| t["name"].clone()).collect();
        self.0.lock().unwrap().registrations.push(body);
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "accepted": names, "rejected": []}))
    }
}

struct Download(Arc<Mutex<State>>);
impl Respond for Download {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        let id = body["file_id"].as_str().unwrap_or("").to_string();
        let mut st = self.0.lock().unwrap();
        st.downloads.push(id.clone());
        if st.expired.contains(&id) {
            return ResponseTemplate::new(404)
                .set_body_json(json!({"success": false, "error": {"code": "NOT_FOUND", "message": "The file has expired.", "retryable": false}}));
        }
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "data": {"url": format!("{}/v1/files/{id}", st.base)}}))
    }
}

struct Files(Arc<Mutex<State>>);
impl Respond for Files {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let id = r.url.path().rsplit('/').next().unwrap_or("").to_string();
        let st = self.0.lock().unwrap();
        match st.rows.iter().chain(initial_rows().iter()).find(|row| row.file_id == id) {
            Some(row) => ResponseTemplate::new(200).set_body_bytes(wav(row.file_seconds, row.onset)),
            None => ResponseTemplate::new(404).set_body_json(json!({"success": false, "error": {"code": "NOT_FOUND", "message": "no such file"}})),
        }
    }
}

pub fn timeline_json(rows: &[Row]) -> Value {
    let chunks: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| json!({"id": r.chunk_id, "index": i, "start_seconds": r.start, "end_seconds": r.end}))
        .collect();
    let tracks: Vec<Value> = rows
        .iter()
        .map(|r| json!({"id": r.track_id, "kind": r.kind, "layer": 1, "chunk_id": r.chunk_id, "file_id": r.file_id, "start_seconds": r.start, "end_seconds": r.end, "trim_start_seconds": r.trim_start, "trim_end_seconds": 0.0}))
        .collect();
    json!({"chunks": chunks, "tracks": tracks})
}

struct Fetch(Arc<Mutex<State>>);
impl Respond for Fetch {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let st = self.0.lock().unwrap();
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "request_id": "r", "status": "completed", "data": {"timeline": timeline_json(&st.rows)}, "files": [], "usage": {"plumes": 0}}))
    }
}

struct Regenerate(Arc<Mutex<State>>);
impl Respond for Regenerate {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        let mut st = self.0.lock().unwrap();
        st.regenerated.push(body.clone());
        let track = body["track_id"].as_str().unwrap_or("").to_string();
        let n = st.regenerated.len();
        match st.rows.iter_mut().find(|row| row.track_id == track) {
            Some(row) => {
                row.file_id = format!("{}_take{}", row.file_id.split("_take").next().unwrap_or(""), n + 1);
                let f = file_ref(row);
                ResponseTemplate::new(200).set_body_json(json!({"success": true, "request_id": "r", "status": "completed", "service": "catalyst",
                    "data": {"track_id": track, "chunk_id": row.chunk_id, "mode": body["mode"].as_str().unwrap_or("improve_prompt"), "reply": "New take."}, "files": [f], "usage": {"plumes": 1}}))
            }
            None => ResponseTemplate::new(404)
                .set_body_json(json!({"success": false, "error": {"code": "NOT_FOUND", "message": "That track is not in this session's timeline."}})),
        }
    }
}

impl FakeCatalyst {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(State {
            base: server.uri(),
            rows: initial_rows(),
            ..State::default()
        }));
        Mock::given(method("POST"))
            .and(path("/v1/tools"))
            .respond_with(Tools(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat"))
            .respond_with(Chat(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/download"))
            .respond_with(Download(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/v1/files/.+"))
            .respond_with(Files(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("^/v1/fetch/.+"))
            .respond_with(Fetch(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/assets/regenerate"))
            .respond_with(Regenerate(state.clone()))
            .mount(&server)
            .await;
        FakeCatalyst { server, state }
    }
    pub fn uri(&self) -> String {
        self.server.uri()
    }
    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }
}

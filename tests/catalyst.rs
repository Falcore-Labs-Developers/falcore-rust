use std::path::PathBuf;

use falcore::{Catalyst, CatalystMcp, ComposerClient, ErrorKind, McpClient, WaveClient};
use serde_json::{json, Value};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "fal_live_SECRETSECRETSECRET1234567890";

fn fixture(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs").join("fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}
fn json_resp(body: Value, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(body)
        .insert_header("x-request-id", "req_0123456789abcdef0123")
}
fn link(server: &MockServer) -> Value {
    json!({"success": true, "request_id": "req_0123456789abcdef0123", "status": "completed", "files": [], "usage": {"plumes": 0},
           "data": {"url": format!("{}/v1/files/tok123", server.uri()), "expires_at": "2026-12-01T00:00:00Z", "file_id": "fil_x"}})
}
async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/wave"))
        .respond_with(json_resp(fixture("wave.generate.200.json"), 200))
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/composer/compose"))
        .respond_with(json_resp(fixture("composer.compose.200.json"), 200))
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/download"))
        .respond_with(json_resp(link(&s), 200))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/files/"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"AUDIO-BYTES".to_vec()))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/fetch/"))
        .respond_with(json_resp(fixture("fetch.timeline.public.json"), 200))
        .mount(&s)
        .await;
    s
}
fn catalyst(s: &MockServer) -> Catalyst {
    Catalyst::builder().api_key(KEY).base_url(s.uri()).max_retries(0).build().unwrap()
}
async fn bodies(s: &MockServer, p: &str) -> Vec<Value> {
    s.received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == p)
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}
async fn count(s: &MockServer) -> usize {
    s.received_requests().await.unwrap().len()
}
fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("falcore-rs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn is_invalid(e: &falcore::Error, field: &str) -> bool {
    e.api().is_some_and(|a| {
        a.kind == ErrorKind::InvalidRequest
            && a.status == Some(422)
            && a.details.as_ref().unwrap()[0]["field"] == field
            && a.details.as_ref().unwrap()[0]["client_side"] == true
    })
}

#[tokio::test]
async fn construction_strips_v1_and_hides_the_key() {
    let c = Catalyst::builder().api_key(KEY).base_url("https://api.test/v1/").build().unwrap();
    assert!(format!("{c:?}").contains("https://api.test\"") && !format!("{c:?}").contains(KEY));
    assert!(!format!("{:?}", CatalystMcp::new(KEY)).contains(KEY));
    assert!(c.default_session().starts_with("sdk-"));
}

#[tokio::test]
async fn wave_uses_a_default_session_and_session_id_wins() {
    let s = server().await;
    let c = catalyst(&s);
    let out = c.wave().generate("rain").duration(3.0).steps(20).guidance_scale(4.0).send().await.unwrap();
    assert_eq!(out.files.len(), 1);
    assert_eq!(
        bodies(&s, "/v1/wave").await[0],
        json!({"session_id": c.default_session(), "model": "wave-apex-v1", "input": {"prompt": "rain"}, "options": {"stream": false, "duration": 3.0, "steps": 20, "guidance_scale": 4.0}})
    );
    c.wave().generate("x").session_id("mine").send().await.unwrap();
    assert_eq!(bodies(&s, "/v1/wave").await[1]["session_id"], "mine");
    let before = c.default_session();
    assert_ne!(c.new_session(), before);
}

#[tokio::test]
async fn model_aliases_and_many_prompts() {
    let s = server().await;
    let c = catalyst(&s);
    c.wave().generate("rain").model(" Wave-Apex-1 ").send().await.unwrap();
    assert_eq!(bodies(&s, "/v1/wave").await[0]["model"], "wave-apex-v1");
    c.wave().generate_many(vec!["a".into(), "b".into()]).send().await.unwrap();
    assert_eq!(bodies(&s, "/v1/wave").await[1]["input"], json!({"prompts": ["a", "b"]}));
}

#[tokio::test]
async fn bad_input_fails_before_any_request() {
    let s = server().await;
    let c = catalyst(&s);
    let t = tmp("val");
    macro_rules! bad {
        ($e:expr, $f:expr) => {{
            let err = $e.await.unwrap_err();
            assert!(is_invalid(&err, $f), "{err}");
        }};
    }
    bad!(c.wave().generate("x").model("wave-apex-9").send(), "model");
    bad!(c.composer().compose("x").model("nope").send(), "model");
    bad!(c.composer().compose("x").effort("ultra").send(), "effort");
    bad!(c.download("fil_1").session_id("s").format("aiff").to(&t).send(), "format");
    bad!(c.wave().generate("x").steps(9).send(), "steps");
    bad!(c.wave().generate("x").steps(51).send(), "steps");
    bad!(c.wave().generate("x").guidance_scale(0.5).send(), "guidance_scale");
    bad!(c.wave().generate("x").guidance_scale(11.0).send(), "guidance_scale");
    bad!(c.wave().generate("x").duration(0.0).send(), "duration");
    bad!(c.wave().generate("x").duration(301.0).send(), "duration");
    bad!(c.wave().generate("x").session_id("bad id!").send(), "session_id");
    bad!(c.wave().generate_many(vec!["a".to_string(); 51]).send(), "prompts");
    bad!(c.wave().generate("   ").send(), "prompt");
    bad!(c.composer().compose("  ").send(), "prompt");
    bad!(c.download("fil_1").session_id("s").expires_in(0).send(), "expires_in");
    bad!(c.download("fil_1").session_id("s").disposition("weird").send(), "disposition");
    assert_eq!(count(&s).await, 0);
    c.composer().compose("x").effort("MID").duration(300.0).send().await.unwrap();
    assert_eq!(bodies(&s, "/v1/composer/compose").await[0]["options"]["effort"], "medium");
    c.wave().generate("x").steps(10).guidance_scale(10.0).duration(300.0).send().await.unwrap();
}

#[tokio::test]
async fn compose_returns_master_and_stems() {
    let s = server().await;
    let song = catalyst(&s).composer().compose("lofi").effort("low").duration(30.0).send().await.unwrap();
    let b = &bodies(&s, "/v1/composer/compose").await[0];
    assert_eq!(b["model"], "composer-omni-2.5");
    assert_eq!(b["options"]["effort"], "low");
    assert_eq!(song.master().unwrap().role.as_deref(), Some("master"));
    assert_eq!(song.master().unwrap().format.as_deref(), Some("mp3"));
    assert_eq!(song.file().unwrap().file_id, song.master().unwrap().file_id);
    assert_eq!(song.stems().len(), 4);
    assert!(song.stem("grand piano").is_some() && song.stem("Kazoo").is_none());
    assert!(song.files.iter().all(|f| f.session_id.as_deref() == Some("sdk-e2e-005")));
    assert_eq!(song.data["bpm"], 80);
}

#[tokio::test]
async fn download_defaults_to_mp3_and_writes_a_file() {
    let s = server().await;
    let c = catalyst(&s);
    let dir = tmp("dl");
    let sound = c.wave().generate("rain").send().await.unwrap();
    let p = c.download(&sound).to(&dir).send().await.unwrap();
    assert_eq!(p, dir.join(format!("{}.mp3", sound.file().unwrap().file_id)));
    assert_eq!(std::fs::read(&p).unwrap(), b"AUDIO-BYTES");
    assert_eq!(
        bodies(&s, "/v1/download").await[0],
        json!({"session_id": "sdk-e2e-001", "file_id": sound.file().unwrap().file_id, "format": "mp3"})
    );
    assert!(std::fs::read_dir(&dir)
        .unwrap()
        .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part")));
}

#[tokio::test]
async fn download_honours_format_dest_bytes_and_overwrite() {
    let s = server().await;
    let c = catalyst(&s);
    let dir = tmp("opts");
    let song = c.composer().compose("x").send().await.unwrap();
    let flac = c
        .download(song.master().unwrap())
        .to(dir.join("song.flac"))
        .format("flac")
        .send()
        .await
        .unwrap();
    assert_eq!(flac, dir.join("song.flac"));
    assert_eq!(bodies(&s, "/v1/download").await.last().unwrap()["format"], "flac");
    let mid = c.download(song.stem("Grand Piano").unwrap()).to(&dir).format(".MID").send().await.unwrap();
    assert!(mid.to_string_lossy().ends_with(".mid"));
    assert_eq!(&c.download(song.master().unwrap()).bytes().await.unwrap()[..], b"AUDIO-BYTES");
    let target = dir.join("a.mp3");
    std::fs::write(&target, "keep").unwrap();
    let e = c.download("fil_1").session_id("s1").to(&target).overwrite(false).send().await.unwrap_err();
    assert!(matches!(&e, falcore::Error::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    c.download("fil_1").session_id("s1").to(&target).send().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"AUDIO-BYTES");
}

#[tokio::test]
async fn a_plain_file_id_needs_a_session_and_is_never_guessed() {
    let s = server().await;
    let c = catalyst(&s);
    let dir = tmp("sess");
    let sound = c.wave().generate("rain").send().await.unwrap();
    c.download(sound.file().unwrap().file_id.as_str()).to(&dir).send().await.unwrap(); // remembered
    assert_eq!(bodies(&s, "/v1/download").await.last().unwrap()["session_id"], "sdk-e2e-001");
    let n = count(&s).await;
    assert!(is_invalid(&c.download("fil_unknown").to(&dir).send().await.unwrap_err(), "session_id"));
    assert!(is_invalid(&c.url("fil_unknown").link().await.unwrap_err(), "session_id"));
    assert_eq!(count(&s).await, n);
    c.download(("fil_other", "elsewhere")).to(&dir).send().await.unwrap();
    assert_eq!(bodies(&s, "/v1/download").await.last().unwrap()["session_id"], "elsewhere");
}

#[tokio::test]
async fn link_options_are_sent_and_url_downloads_nothing() {
    let s = server().await;
    let c = catalyst(&s);
    let l = c
        .url("fil_1")
        .session_id("s1")
        .format("wav")
        .expires_in(60)
        .expiry_date("2026-12-31T00:00:00Z")
        .disposition("inline")
        .link()
        .await
        .unwrap();
    assert!(l.url.ends_with("/v1/files/tok123"));
    let b = &bodies(&s, "/v1/download").await[0];
    assert_eq!(
        (b["format"].as_str(), b["expires_in"].as_u64(), b["disposition"].as_str()),
        (Some("wav"), Some(60), Some("inline"))
    );
    assert_eq!(b["expiry_date"], "2026-12-31T00:00:00Z");
    assert_eq!(count(&s).await, 1);
}

#[tokio::test]
async fn download_all_saves_master_and_stems() {
    let s = server().await;
    let c = catalyst(&s);
    let dir = tmp("all");
    let song = c.composer().compose("x").send().await.unwrap();
    let got = c.download_all(&song, dir.join("out")).send().await.unwrap();
    assert_eq!(got[0].0, "master");
    assert_eq!(got.len(), 5);
    assert!(got.iter().find(|(n, _)| n == "Grand Piano").unwrap().1.to_string_lossy().ends_with(".mid"));
    assert!(got[0].1.to_string_lossy().ends_with(".mp3"));
    let only = c.download_all(&song, dir.join("m")).stems(false).format("wav").send().await.unwrap();
    assert_eq!(only.len(), 1);
    assert!(only[0].1.exists());
}

#[tokio::test]
async fn track_id_resolves_through_the_timeline() {
    let s = server().await;
    let c = catalyst(&s);
    let dir = tmp("trk");
    let song = c.composer().compose("x").send().await.unwrap();
    let f = song.track_id("trk_c4e597ff01dd75fbbe77").await.unwrap();
    assert_eq!(
        (f.file_id.as_str(), f.session_id.as_deref()),
        ("fil_005033c8d6174369a80df306", Some("sdk-e2e-005"))
    );
    assert!(c
        .download(&f)
        .to(&dir)
        .send()
        .await
        .unwrap()
        .to_string_lossy()
        .ends_with("fil_005033c8d6174369a80df306.mp3"));
    assert!(song.track_id("trk_nope").await.is_err());
}

#[tokio::test]
async fn a_finished_background_job_knows_its_session() {
    let s = MockServer::start().await;
    let mut done = fixture("requests/get.completed.json");
    done["files"] = fixture("wave.generate.200.json")["files"].clone();
    done["session_id"] = json!("sess-job");
    Mock::given(method("POST"))
        .and(path("/v1/wave"))
        .respond_with(json_resp(fixture("requests/async.202.queued.json"), 202))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/requests/"))
        .respond_with(json_resp(done, 200))
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/download"))
        .respond_with(json_resp(link(&s), 200))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/files/"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"x".to_vec()))
        .mount(&s)
        .await;
    let c = catalyst(&s);
    let env = c
        .wave()
        .generate("rain")
        .start()
        .await
        .unwrap()
        .wait(std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(env.files[0].session_id.as_deref(), Some("sess-job"));
    c.download(&env.files[0]).to(tmp("job")).send().await.unwrap();
    assert_eq!(bodies(&s, "/v1/download").await[0]["session_id"], "sess-job");
}

#[tokio::test]
async fn chat_and_upload_use_the_default_session() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat"))
        .respond_with(json_resp(fixture("chat.plan-edit.needs_input.json"), 200))
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/upload"))
        .respond_with(json_resp(fixture("upload.200.json"), 200))
        .mount(&s)
        .await;
    let c = catalyst(&s);
    let out = c.chat().create("score this").video_id("vid_1").send().await.unwrap();
    assert_eq!(out.status, falcore::Status::NeedsInput);
    let b = &bodies(&s, "/v1/chat").await[0];
    assert_eq!(
        (b["session_id"].as_str(), &b["input"]),
        (Some(c.default_session().as_str()), &json!({"prompt": "score this", "video_id": "vid_1"}))
    );
    let f = tmp("up").join("v.mp4");
    std::fs::write(&f, vec![0u8; 100]).unwrap();
    c.upload(&f).send().await.unwrap();
    let up = s.received_requests().await.unwrap().into_iter().find(|r| r.url.path() == "/v1/upload").unwrap();
    assert!(String::from_utf8_lossy(&up.body).contains(&c.default_session()));
}

#[tokio::test]
async fn standalone_wave_and_composer_keep_their_own_session() {
    let s = server().await;
    let w = WaveClient { catalyst: catalyst(&s) };
    let k = ComposerClient { catalyst: catalyst(&s) };
    let dir = tmp("solo");
    let sound = w.generate("rain").send().await.unwrap();
    assert_eq!(std::fs::read(w.download(&sound).to(&dir).send().await.unwrap()).unwrap(), b"AUDIO-BYTES");
    assert_eq!(k.compose("x").send().await.unwrap().master().unwrap().role.as_deref(), Some("master"));
    assert_ne!(k.session_id(), w.session_id());
}

#[test]
fn mcp_config_has_no_secret_and_rejects_unknown_clients() {
    for c in McpClient::ALL {
        let t = CatalystMcp::config(c);
        assert!(!t.contains("fal_live_") && t.contains("falcore"), "{t}");
    }
    assert!("emacs".parse::<McpClient>().is_err());
    assert_eq!("cursor".parse::<McpClient>().unwrap(), McpClient::Cursor);
}

#[tokio::test]
async fn mcp_lists_and_calls_tools_over_json_and_sse() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::body_string_contains("tools/list"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": [{"name": "get_usage"}]}}))
                .insert_header("mcp-session-id", "s1"),
        )
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::body_string_contains("tools/call"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}\n\n",
            "text/event-stream",
        ))
        .mount(&s)
        .await;
    let m = CatalystMcp::new(KEY).url(format!("{}/mcp", s.uri()));
    assert_eq!(m.tools().await.unwrap()[0]["name"], "get_usage");
    assert_eq!(m.call("get_usage", json!({})).await.unwrap()["content"][0]["text"], "ok");
    let reqs = s.received_requests().await.unwrap();
    assert_eq!(reqs[0].headers.get("authorization").unwrap().to_str().unwrap(), format!("Bearer {KEY}"));
    assert_eq!(reqs[1].headers.get("mcp-session-id").unwrap().to_str().unwrap(), "s1");
}

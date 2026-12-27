use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use falcore::{ErrorKind, Falcore, Status};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const KEY: &str = "fal_live_SECRETSECRETSECRET1234567890";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs").join("fixtures").join(name)
}
fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixture_path(name)).unwrap()).unwrap()
}
fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name)).unwrap()
}
fn json_resp(body: Value, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(body)
        .insert_header("x-request-id", "req_0123456789abcdef0123")
}
fn client(server: &MockServer, retries: u32) -> Falcore {
    Falcore::builder().api_key(KEY).base_url(server.uri()).max_retries(retries).build().unwrap()
}
async fn sole_body(server: &MockServer) -> Value {
    serde_json::from_slice(&server.received_requests().await.unwrap().last().unwrap().body).unwrap()
}

#[tokio::test]
async fn every_recorded_error_becomes_the_right_kind() {
    let cases = [
        ("gateway.401.invalid-key.json", 401, ErrorKind::Authentication, Some("UNAUTHORIZED")),
        ("gateway.401.key-expired.json", 401, ErrorKind::Authentication, Some("KEY_EXPIRED")),
        ("gateway.402.quota-exceeded.json", 402, ErrorKind::QuotaExceeded, Some("QUOTA_EXCEEDED")),
        ("gateway.403.account-pending.json", 403, ErrorKind::PermissionDenied, Some("ACCOUNT_PENDING")),
        ("gateway.404.route.json", 404, ErrorKind::NotFound, Some("NOT_FOUND")),
        ("gateway.429.concurrency.json", 429, ErrorKind::RateLimit, Some("CONCURRENCY_LIMIT")),
        ("gateway.429.rate-limit.json", 429, ErrorKind::RateLimit, Some("RATE_LIMITED")),
        ("gateway.502.upstream.json", 502, ErrorKind::Upstream, None),
        ("catalyst.404.file.json", 404, ErrorKind::NotFound, Some("NOT_FOUND")),
        ("catalyst.422.invalid-request.json", 422, ErrorKind::InvalidRequest, Some("INVALID_REQUEST")),
    ];
    for (name, status, kind, code) in cases {
        let server = MockServer::start().await;
        let body = fixture(&format!("errors/{name}"));
        Mock::given(path("/v1/usage"))
            .respond_with(json_resp(body.clone(), status))
            .mount(&server)
            .await;
        let err = client(&server, 0).usage().get().await.unwrap_err();
        let api = err.api().unwrap_or_else(|| panic!("{name}: {err}"));
        assert_eq!(api.kind, kind, "{name}");
        assert_eq!(api.status, Some(status));
        assert_eq!(api.request_id.as_deref(), body["request_id"].as_str());
        if let Some(c) = code {
            assert_eq!(api.code.as_deref(), Some(c));
        }
        assert_eq!(api.retryable, body["error"]["retryable"].as_bool().unwrap());
    }
}

#[tokio::test]
async fn html_413_from_the_edge_is_payload_too_large_and_old_shape_parses() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/usage"))
        .respond_with(
            ResponseTemplate::new(413)
                .set_body_string(fixture_text("errors/edge.413.payload-too-large.html"))
                .insert_header("content-type", "text/html"),
        )
        .mount(&server)
        .await;
    let err = client(&server, 0).usage().get().await.unwrap_err();
    assert_eq!(err.kind(), Some(ErrorKind::PayloadTooLarge));
    assert!(err.to_string().contains("uploads()"));
    let server = MockServer::start().await;
    Mock::given(path("/v1/usage"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"error": "unauthorized", "message": "Bad key."})))
        .mount(&server)
        .await;
    assert_eq!(client(&server, 0).usage().get().await.unwrap_err().api().unwrap().message, "Bad key.");
}

struct FailThenOk(AtomicUsize, usize, ResponseTemplate, ResponseTemplate);
impl Respond for FailThenOk {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        if self.0.fetch_add(1, Ordering::SeqCst) < self.1 {
            self.2.clone()
        } else {
            self.3.clone()
        }
    }
}

#[tokio::test]
async fn rate_limit_retries_honour_retry_after_and_stop() {
    let server = MockServer::start().await;
    let limited = json_resp(fixture("errors/gateway.429.rate-limit.json"), 429).insert_header("retry-after", "0");
    Mock::given(path("/v1/requests"))
        .respond_with(FailThenOk(AtomicUsize::new(0), 2, limited, json_resp(fixture("requests/list.200.json"), 200)))
        .mount(&server)
        .await;
    client(&server, 2).requests().list(None, None, None, None).await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn quota_conflict_and_other_4xx_are_never_retried() {
    for (body, status) in [
        (fixture("errors/gateway.402.quota-exceeded.json"), 402),
        (fixture("requests/errors.409.key-reused.json"), 409),
        (fixture("errors/gateway.404.route.json"), 404),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/v1/wave")).respond_with(json_resp(body, status)).mount(&server).await;
        let err = client(&server, 5).wave().generate("s", "x").send().await.unwrap_err();
        assert!(err.api().is_some());
        assert_eq!(server.received_requests().await.unwrap().len(), 1, "status {status}");
    }
}

#[tokio::test]
async fn one_idempotency_key_across_retries_and_a_given_key_is_used() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/wave"))
        .respond_with(FailThenOk(
            AtomicUsize::new(0),
            2,
            json_resp(fixture("errors/gateway.502.upstream.json"), 502),
            json_resp(fixture("wave.generate.200.json"), 200),
        ))
        .mount(&server)
        .await;
    let c = client(&server, 2);
    c.wave().generate("s", "rain").send().await.unwrap();
    let reqs = server.received_requests().await.unwrap();
    let keys: std::collections::HashSet<_> = reqs
        .iter()
        .map(|r| r.headers.get("idempotency-key").unwrap().to_str().unwrap().to_string())
        .collect();
    assert_eq!(reqs.len(), 3);
    assert_eq!(keys.len(), 1);
    let k = keys.into_iter().next().unwrap();
    assert!((8..=128).contains(&k.len()));
    c.wave().generate("s", "rain").idempotency_key("my-own-key-123").send().await.unwrap();
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .last()
            .unwrap()
            .headers
            .get("idempotency-key")
            .unwrap(),
        "my-own-key-123"
    );
}

#[tokio::test]
async fn request_bodies_headers_and_key_masking() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(json_resp(fixture("wave.generate.200.json"), 200))
        .mount(&server)
        .await;
    let c = client(&server, 0);
    let env = c
        .wave()
        .generate("sess", "rain")
        .duration(3.0)
        .steps(20)
        .guidance_scale(4.0)
        .send()
        .await
        .unwrap();
    assert!(env.files[0].file_id.starts_with("fil_"));
    assert_eq!(
        sole_body(&server).await,
        json!({"session_id": "sess", "model": "wave-apex-v1", "input": {"prompt": "rain"}, "options": {"stream": false, "duration": 3.0, "steps": 20, "guidance_scale": 4.0}})
    );
    c.composer().compose("s", "calm piano").effort("low").duration(20.0).send().await.unwrap();
    assert_eq!(
        sole_body(&server).await,
        json!({"session_id": "s", "model": "composer-omni-2.5", "input": {"prompt": "calm piano"}, "options": {"stream": false, "effort": "low", "duration": 20.0}})
    );
    c.assets()
        .regenerate("s", "trk_aaaaaaaaaaaaaaaaaaaa")
        .mode("custom_prompt")
        .send()
        .await
        .unwrap();
    assert_eq!(
        sole_body(&server).await,
        json!({"session_id": "s", "track_id": "trk_aaaaaaaaaaaaaaaaaaaa", "mode": "custom_prompt"})
    );
    c.chat().create("s", "hello").client_id("c1").send().await.unwrap();
    assert_eq!(
        sole_body(&server).await,
        json!({"session_id": "s", "input": {"prompt": "hello"}, "client_id": "c1", "options": {"stream": false}})
    );
    let last = server.received_requests().await.unwrap().pop().unwrap();
    assert!(last.headers.get("user-agent").unwrap().to_str().unwrap().starts_with("falcore-rust/"));
    assert_eq!(last.headers.get("authorization").unwrap().to_str().unwrap(), format!("Bearer {KEY}"));
    assert!(!format!("{c:?}").contains(KEY) && format!("{c:?}").contains("fal_live_****"));
    assert!(c.wave().generate("s", "x").webhook("https://e.com/h", "s".repeat(20)).send().await.is_err());
}

#[tokio::test]
async fn missing_key_is_a_config_error() {
    std::env::remove_var("FALCORE_API_KEY");
    assert!(matches!(Falcore::new(), Err(falcore::Error::Config(_))));
}

#[tokio::test]
async fn background_jobs_wait_and_fail_with_the_right_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/wave"))
        .respond_with(json_resp(fixture("requests/async.202.queued.json"), 202))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("/v1/requests/.*"))
        .respond_with(FailThenOk(
            AtomicUsize::new(0),
            1,
            json_resp(fixture("requests/get.running.json"), 200),
            json_resp(fixture("requests/get.completed.json"), 200),
        ))
        .mount(&server)
        .await;
    let c = client(&server, 0);
    let mut job = c.wave().generate("s", "x").start().await.unwrap();
    assert_eq!(job.status(), Status::Queued);
    let mut seen = vec![];
    let env = job.wait_with(Duration::from_secs(30), |e| seen.push(e.status)).await.unwrap();
    assert_eq!(seen, vec![Status::Running, Status::Completed]);
    assert_eq!(env.data, json!({"count": 1, "requested": 1, "failed": 0}));
    let gets: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "GET")
        .collect();
    assert!(gets.iter().all(|g| g.headers.get("prefer").unwrap() == "wait=25"));
    assert_eq!(sole_body_of(&server, 0).await["options"], json!({"stream": false, "async": true}));

    let server = MockServer::start().await;
    let mut failed = fixture("requests/get.failed.json");
    failed["error"] = json!({"code": "QUOTA_EXCEEDED", "message": "out", "retryable": false, "details": {"remaining": 0}});
    Mock::given(method("POST"))
        .respond_with(json_resp(fixture("requests/async.202.queued.json"), 202))
        .mount(&server)
        .await;
    Mock::given(method("GET")).respond_with(json_resp(failed, 200)).mount(&server).await;
    let mut job = client(&server, 0).wave().generate("s", "x").start().await.unwrap();
    assert_eq!(job.wait(Duration::from_secs(30)).await.unwrap_err().kind(), Some(ErrorKind::QuotaExceeded));
}

async fn sole_body_of(server: &MockServer, i: usize) -> Value {
    serde_json::from_slice(&server.received_requests().await.unwrap()[i].body).unwrap()
}

fn frame(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {}\n\n", json!({"event": event, "request_id": "req_x", "data": data}))
}
fn sse_resp(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/event-stream")
}

#[tokio::test]
async fn streams_rebuild_the_final_envelope_and_surface_errors() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/chat"))
        .respond_with(sse_resp(fixture_text("chat.score-video.plan.sse")))
        .mount(&server)
        .await;
    let mut stream = client(&server, 0)
        .chat()
        .create("s", "Add sound design")
        .video_id("vid_1")
        .stream()
        .await
        .unwrap();
    let mut names = vec![];
    while let Some(f) = stream.next().await {
        names.push(f.unwrap().event);
    }
    assert_eq!(names.first().unwrap(), "started");
    assert_eq!(names.last().unwrap(), "done");
    assert!(names.contains(&"plan".to_string()));
    let env = stream.get_final().await.unwrap();
    assert_eq!(env.status, Status::NeedsInput);
    assert!(env.plan_markdown().unwrap().starts_with("# Sound design plan"));
    assert_eq!(sole_body(&server).await["options"]["stream"], json!(true));

    let server = MockServer::start().await;
    let body = frame("started", json!({}))
        + &frame(
            "error",
            json!({"code": "QUOTA_EXCEEDED", "message": "out", "retryable": false, "details": {"remaining": 0}}),
        );
    Mock::given(path("/v1/chat")).respond_with(sse_resp(body)).mount(&server).await;
    let err = client(&server, 0)
        .chat()
        .create("s", "hi")
        .stream()
        .await
        .unwrap()
        .get_final()
        .await
        .unwrap_err();
    assert_eq!(err.kind(), Some(ErrorKind::QuotaExceeded));
    assert_eq!(err.api().unwrap().details, Some(json!({"remaining": 0})));

    let server = MockServer::start().await;
    Mock::given(path("/v1/chat"))
        .respond_with(sse_resp(frame("started", json!({})) + &frame("progress", json!({}))))
        .mount(&server)
        .await;
    let err = client(&server, 0)
        .chat()
        .create("s", "hi")
        .stream()
        .await
        .unwrap()
        .get_final()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("before it finished"));

    let server = MockServer::start().await;
    Mock::given(path("/v1/chat"))
        .respond_with(sse_resp(fixture_text("chat.proceed.execute.sse")))
        .mount(&server)
        .await;
    let text: Vec<String> = client(&server, 0)
        .chat()
        .create("s", "PROCEED")
        .stream()
        .await
        .unwrap()
        .text()
        .map(|t| t.unwrap())
        .collect()
        .await;
    assert!(!text.concat().is_empty());
}

#[test]
fn sse_decoder_handles_splits_comments_crlf() {
    use falcore::SseDecoder;
    let decode = |chunks: &[&[u8]]| {
        let mut d = SseDecoder::new();
        let mut out: Vec<_> = chunks.iter().flat_map(|c| d.feed(c)).collect();
        out.extend(d.finish());
        out
    };
    let evs = decode(&[b": keepalive\n\nevent: a\ndata: 1\n\n", b"event: b\r\ndata: 2\r\n\r\n"]);
    assert_eq!(
        evs.iter().map(|e| (e.event.clone().unwrap(), e.data.clone())).collect::<Vec<_>>(),
        vec![("a".into(), "1".into()), ("b".into(), "2".into())]
    );
    let e = &decode(&[b"id: 7\nretry: 1500\ndata: x\ndata:  y\n\n"])[0];
    assert_eq!((e.data.as_str(), e.id.as_deref(), e.retry), ("x\n y", Some("7"), Some(1500)));
    let raw = format!(
        "event: progress\ndata: {}\n\n",
        json!({"event": "progress", "data": {"m": "h\u{e9}llo \u{1f3b5}"}})
    )
    .into_bytes();
    let singles: Vec<&[u8]> = raw.chunks(1).collect();
    let evs = decode(&singles);
    assert_eq!(evs.len(), 1);
    assert!(evs[0].data.contains("h\u{e9}llo \u{1f3b5}"));
    assert!(decode(&[b"data: lost"]).is_empty());
    assert_eq!(decode(&[b"data: kept\n\n"]).len(), 1);
    let mut raw = String::new();
    for i in 0..5 {
        raw += &format!(
            ": keepalive\n\nid: {i}\nevent: progress\ndata: {}\n\n",
            json!({"event": "progress", "data": {"i": i}})
        );
    }
    let whole = decode(&[raw.as_bytes()]);
    for size in 1..40 {
        let chunks: Vec<&[u8]> = raw.as_bytes().chunks(size).collect();
        assert_eq!(decode(&chunks), whole, "chunk size {size}");
    }
    assert_eq!(whole.len(), 5);
}

#[test]
fn webhook_signatures() {
    let secret = "whsec_0123456789abcdef0123";
    let sign = |body: &str, t: i64, s: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(s.as_bytes()).unwrap();
        mac.update(format!("{t}.{body}").as_bytes());
        format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let body = fixture_text("requests/webhook.request.completed.json");
    assert!(falcore::verify_webhook(body.as_bytes(), &sign(&body, now, secret), secret, None)
        .unwrap()
        .is_object());
    for bad in ["", "garbage", "t=abc,v1=ff", "t=1", "v1=ff"] {
        assert!(falcore::verify_webhook(b"{}", bad, secret, None).is_err(), "{bad}");
    }
    let b = r#"{"a":1}"#;
    assert!(falcore::verify_webhook(b.as_bytes(), &sign(b, now, secret), "other-secret-xxxxxxxxxxxx", None)
        .unwrap_err()
        .to_string()
        .contains("match"));
    assert!(falcore::verify_webhook(br#"{"a":2}"#, &sign(b, now, secret), secret, None).is_err());
    assert!(falcore::verify_webhook(b.as_bytes(), &sign(b, now - 301, secret), secret, None)
        .unwrap_err()
        .to_string()
        .contains("tolerance"));
    assert!(falcore::verify_webhook(b.as_bytes(), &sign(b, now - 301, secret), secret, Some(600)).is_ok());
    assert!(falcore::verify_webhook(b.as_bytes(), &sign(b, now + 400, secret), secret, None).is_err());
    let rotated = format!("{},v1={}", sign(b, now, secret), "0".repeat(64));
    assert!(falcore::verify_webhook(b.as_bytes(), &rotated, secret, None).is_ok());
}

#[tokio::test]
async fn usage_tokens_sessions_tools_and_files() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/usage")).respond_with(json_resp(json!({"success": true, "request_id": "r", "data": {"key": {"mode": "live"}, "plumes": {"remaining": 5, "used": 2, "exhausted": false, "exhausted_at": null}, "requests": 3, "limits": {"requests_per_minute": 60}}}), 200)).mount(&server).await;
    Mock::given(path("/v1/tokens")).respond_with(json_resp(json!({"success": true, "request_id": "r", "data": {"token": format!("fal_tok_{}", "x".repeat(40)), "expires_at": 1, "expires_in": 60, "scopes": ["chat"], "mode": "live"}}), 200)).mount(&server).await;
    Mock::given(path_regex("/v1/fetch/.*"))
        .respond_with(json_resp(fixture("fetch.timeline.public.json"), 200))
        .mount(&server)
        .await;
    Mock::given(path("/v1/tools"))
        .respond_with(json_resp(json!({"success": true, "request_id": "r", "data": {"registered": 1}}), 200))
        .mount(&server)
        .await;
    Mock::given(path("/v1/download"))
        .respond_with(json_resp(
            json!({"success": true, "request_id": "r", "data": {"url": format!("{}/v1/files/tok123", server.uri())}}),
            200,
        ))
        .mount(&server)
        .await;
    let blob: Vec<u8> = (0..100_000u32).map(|i| (i % 256) as u8).collect();
    Mock::given(path("/v1/files/tok123"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(blob.clone()))
        .mount(&server)
        .await;
    let c = client(&server, 0);
    let u = c.usage().get().await.unwrap();
    assert_eq!((u.plumes.remaining, u.requests), (5, 3));
    let t = c.tokens().create(60, Some(vec!["chat".into()]), Some("https://app.example.com")).await.unwrap();
    assert!(t.token.starts_with("fal_tok_") && !format!("{t:?}").contains(&"x".repeat(40)));
    let tl = c.sessions().timeline("s").await.unwrap();
    assert!(tl.tracks[0].id.starts_with("trk_") && tl.chunks[1].index == 1);
    c.tools()
        .register("c1", vec![json!({"name": "t", "description": "d"})], "replace")
        .await
        .unwrap();
    let dir = std::env::temp_dir().join(format!("falcore-test-{}", falcore::new_idempotency_key()));
    std::fs::create_dir_all(&dir).unwrap();
    let progress = Arc::new(AtomicUsize::new(0));
    let p2 = progress.clone();
    let out = c
        .files()
        .download(
            "s",
            "fil_1",
            dir.join("a.wav"),
            Some(Arc::new(move |d, _| p2.store(d as usize, Ordering::SeqCst))),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), blob);
    assert_eq!(progress.load(Ordering::SeqCst), blob.len());
    assert!(std::fs::read_dir(&dir)
        .unwrap()
        .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part")));
    let files_req = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.url.path() == "/v1/files/tok123")
        .unwrap();
    assert!(files_req.headers.get("authorization").is_none());
    assert_eq!(c.files().bytes("s", "fil_1").await.unwrap().len(), blob.len());
}

struct PartServer(Arc<AtomicUsize>, usize);
impl Respond for PartServer {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        use sha2::Digest;
        let want = r.headers.get("x-content-sha256").unwrap().to_str().unwrap().to_string();
        assert_eq!(want, hex::encode(Sha256::digest(&r.body)));
        assert_eq!(r.headers.get("content-type").unwrap(), "application/octet-stream");
        self.0.fetch_add(1, Ordering::SeqCst);
        let _ = self.1;
        json_resp(json!({"success": true, "request_id": "r", "data": {"part": 1}}), 200)
    }
}

#[tokio::test]
async fn uploads_single_and_multipart() {
    let dir = std::env::temp_dir().join(format!("falcore-up-{}", falcore::new_idempotency_key()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("clip.mp4");
    std::fs::write(&file, vec![1u8; 5120]).unwrap();

    let server = MockServer::start().await;
    Mock::given(path("/v1/upload"))
        .respond_with(json_resp(fixture("upload.200.json"), 200))
        .mount(&server)
        .await;
    let env = client(&server, 0).uploads().create("sess", &file, Default::default()).await.unwrap();
    assert!(env.data["video_id"].as_str().unwrap().starts_with("vid_"));
    let body = String::from_utf8_lossy(&server.received_requests().await.unwrap()[0].body).to_string();
    assert!(body.find("name=\"session_id\"").unwrap() < body.find("name=\"file\"").unwrap());
    assert!(body.contains("filename=\"clip.mp4\"") && body.contains("video/mp4"));

    let server = MockServer::start().await;
    let puts = Arc::new(AtomicUsize::new(0));
    let plan = json!({"success": true, "request_id": "r", "data": {"upload_id": "upl_1", "part_size_bytes": 1024, "part_count": 5, "parts_received": [], "parts_missing": [1, 2, 3, 4, 5]}});
    Mock::given(method("POST"))
        .and(path("/v1/uploads"))
        .respond_with(json_resp(plan.clone(), 201))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/uploads/upl_1"))
        .respond_with(json_resp(plan, 200))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex("/v1/uploads/upl_1/parts/.*"))
        .respond_with(PartServer(puts.clone(), 0))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/uploads/upl_1/complete"))
        .respond_with(json_resp(fixture("upload.200.json"), 200))
        .mount(&server)
        .await;
    let seen = Arc::new(AtomicUsize::new(0));
    let s2 = seen.clone();
    let opts = falcore::UploadOptions {
        multipart: Some(true),
        on_progress: Some(Arc::new(move |d, _| {
            s2.fetch_max(d as usize, Ordering::SeqCst);
        })),
        ..Default::default()
    };
    let env = client(&server, 0).uploads().create("sess", &file, opts).await.unwrap();
    assert_eq!(puts.load(Ordering::SeqCst), 5);
    assert_eq!(seen.load(Ordering::SeqCst), 5120);
    assert!(env.data["video_id"].is_string());
}

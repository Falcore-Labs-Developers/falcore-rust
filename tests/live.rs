//! Live smoke against a real deployment. Skipped unless FALCORE_LIVE=1.
//!   FALCORE_LIVE=1 FALCORE_API_KEY=fal_test_... cargo test --test live -- --nocapture
//!   FALCORE_BASE_URL=...   FALCORE_LIVE_TEST_HEADER=1  (talking to Catalyst directly: send Falcore-Mode: test yourself)
use std::time::Duration;

use falcore::{ErrorKind, Falcore, Status, UploadOptions};
use futures_util::StreamExt;

fn live() -> bool {
    std::env::var("FALCORE_LIVE").as_deref() == Ok("1")
}
fn client() -> Falcore {
    let mut b = Falcore::builder().timeout(Duration::from_secs(120));
    if std::env::var("FALCORE_LIVE_TEST_HEADER").as_deref() == Ok("1") {
        b = b.default_header("Falcore-Mode", "test");
    }
    b.build().unwrap()
}
fn sid(n: &str) -> String {
    format!("sdk-rs-{n}-{}", &falcore::new_idempotency_key()[9..17])
}

#[tokio::test]
async fn live_flow() {
    if !live() {
        return;
    }
    let c = client();
    let dir = std::env::temp_dir().join(format!("falcore-live-{}", sid("d")));
    std::fs::create_dir_all(&dir).unwrap();

    // wave, sync, then a real WAV on disk
    let s = sid("wave");
    let env = c.wave().generate(&s, "rain on a tin roof").duration(2.0).send().await.unwrap();
    assert_eq!(env.status, Status::Completed);
    let out = c.files().download(&s, &env.files[0].file_id, dir.join("rain.wav"), None).await.unwrap();
    assert_eq!(&std::fs::read(out).unwrap()[..4], b"RIFF");

    // background job, idempotent replay, events
    let s = sid("job");
    let key = format!("sdk-rs-{}", &falcore::new_idempotency_key()[9..]);
    let mut job = c.wave().generate(&s, "door creak").idempotency_key(&key).start().await.unwrap();
    let again = c.wave().generate(&s, "door creak").idempotency_key(&key).start().await.unwrap();
    assert_eq!(again.request_id, job.request_id);
    let env = job.wait(Duration::from_secs(120)).await.unwrap();
    assert!(!env.files.is_empty());
    let frames = job.collect_events().await.unwrap();
    assert_eq!(frames.first().unwrap().event, "started");
    assert_eq!(frames.last().unwrap().event, "done");

    // music and a chat stream
    assert!(!c
        .composer()
        .compose(&sid("music"), "calm piano")
        .duration(3.0)
        .send()
        .await
        .unwrap()
        .files
        .is_empty());
    let mut stream = c.chat().create(&sid("chat"), "Hello, what can you do?").stream().await.unwrap();
    let final_env = stream.get_final().await.unwrap();
    assert!(final_env.reply().is_some_and(|r| !r.is_empty()));
    let mut s2 = c.chat().create(&sid("chat2"), "hi").stream().await.unwrap();
    let mut n = 0;
    while let Some(f) = s2.next().await {
        f.unwrap();
        n += 1;
    }
    assert!(n >= 2);

    // a big upload in parts
    let size: usize = std::env::var("FALCORE_LIVE_UPLOAD_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(36 * 1024 * 1024);
    let mut data = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec();
    data.resize(size, 1);
    let file = dir.join("big.mp4");
    std::fs::write(&file, &data).unwrap();
    let env = c
        .uploads()
        .create(
            &sid("up"),
            &file,
            UploadOptions {
                multipart: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(env.data["size_bytes"].as_u64(), Some(size as u64));

    // a typed error
    let err = c.requests().get("req_00000000000000000000").send().await.unwrap_err();
    assert_eq!(err.kind(), Some(ErrorKind::NotFound));
    assert_eq!(err.code(), Some("NOT_FOUND"));
}

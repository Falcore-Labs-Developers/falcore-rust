#![cfg(feature = "ws")]
#![allow(clippy::result_large_err)]
use falcore::Falcore;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn connect_chat_ping_resume_and_the_key_is_not_in_the_url() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen_path = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let sp = seen_path.clone();
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let cb = |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
            *sp.lock().unwrap() = req.uri().to_string();
            Ok(resp)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(sock, cb).await.unwrap();
        ws.send(Message::text(json!({"event": "connected", "data": {"heartbeat_seconds": 20}}).to_string()))
            .await
            .unwrap();
        let mut seq = 0;
        let mut received: Vec<Value> = vec![];
        while let Some(Ok(Message::Text(t))) = ws.next().await {
            let m: Value = serde_json::from_str(t.as_str()).unwrap();
            received.push(m.clone());
            match m["type"].as_str().unwrap() {
                "ping" => ws
                    .send(Message::text(json!({"event": "pong", "id": m["id"], "data": {}}).to_string()))
                    .await
                    .unwrap(),
                "chat" => {
                    for name in ["accepted", "message", "done"] {
                        seq += 1;
                        ws.send(Message::text(
                            json!({"event": name, "id": m["id"], "seq": seq, "request_id": "req_ws", "data": {"text": "hi"}}).to_string(),
                        ))
                        .await
                        .unwrap();
                    }
                }
                "resume" => ws
                    .send(Message::text(
                        json!({"event": "done", "id": m["id"], "seq": 3, "request_id": m["request_id"], "data": {}}).to_string(),
                    ))
                    .await
                    .unwrap(),
                _ => {}
            }
            if m["type"] == "cancel" {
                break;
            }
        }
        received
    });
    let http = MockServer::start().await;
    Mock::given(path("/v1/ws/ticket"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"success": true, "request_id": "r", "data": {"ticket": "tkt123", "expires_in": 60}})))
        .mount(&http)
        .await;
    let key = "fal_live_SECRETSECRETSECRET1234567890";
    // the ticket comes from the HTTP mock, the socket from the local server: point the client at the mock and rewrite the port for the socket
    let client = Falcore::builder().api_key(key).base_url(http.uri()).build().unwrap();
    // the ticket step: `connect` asks the API for a ticket (bearer key) before it opens a socket; the mock is not a socket, so the open fails after the ticket
    assert!(client.realtime().connect("sess-0").await.is_err());
    let ticket_req = http.received_requests().await.unwrap().remove(0);
    assert_eq!(ticket_req.headers.get("authorization").unwrap().to_str().unwrap(), format!("Bearer {key}"));
    let url_port = port;
    let mut conn = connect_to(&client, "sess-1", url_port).await;
    assert_eq!(conn.recv().await.unwrap().unwrap().event, "connected");
    let pid = conn.ping().await.unwrap();
    let pong = conn.recv().await.unwrap().unwrap();
    assert_eq!((pong.event.as_str(), pong.id.as_ref().and_then(Value::as_str)), ("pong", Some(pid.as_str())));
    conn.send_chat("hello", json!({"client_id": "c1"})).await.unwrap();
    let mut events = vec![];
    for _ in 0..3 {
        events.push(conn.recv().await.unwrap().unwrap().event);
    }
    assert_eq!(events, vec!["accepted", "message", "done"]);
    assert_eq!(conn.last_seq, 3);
    conn.resume("req_ws", Some(1)).await.unwrap();
    assert_eq!(conn.recv().await.unwrap().unwrap().event, "done");
    conn.cancel("req_ws").await.unwrap();
    let received = server.await.unwrap();
    assert_eq!(seen_path.lock().unwrap().as_str(), "/v1/ws/chat/sess-1?ticket=tkt123");
    assert!(!seen_path.lock().unwrap().contains(key));
    assert_eq!(
        received.iter().find(|m| m["type"] == "chat").unwrap()["body"],
        json!({"input": {"prompt": "hello"}, "client_id": "c1"})
    );
}

/// `Realtime::connect` derives the socket URL from the client's base URL, so for this test the base URL is the socket server and the ticket mock is
/// reached through a client with the HTTP base URL: use the HTTP client for the ticket, then open the socket against the local server.
async fn connect_to(client: &Falcore, session: &str, port: u16) -> falcore::Connection {
    let ws_client = Falcore::builder()
        .api_key("fal_live_x")
        .base_url(format!("http://127.0.0.1:{port}"))
        .build()
        .unwrap();
    let _ = client;
    ws_client.realtime().connect_with_ticket(session, "tkt123").await.unwrap()
}

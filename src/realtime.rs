//! WebSocket chat (feature `ws`). One socket carries many requests; every server message is a stream [`Frame`] with `seq`.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::client::{Falcore, Spec};
use crate::error::{Error, Result};
use crate::models::Frame;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct Realtime {
    pub(crate) c: Falcore,
}

impl Falcore {
    pub fn realtime(&self) -> Realtime {
        Realtime { c: self.clone() }
    }
}

impl Realtime {
    /// Get a one-use ticket and open the socket. The first frame is `connected`. The key never goes in the URL.
    pub async fn connect(&self, session_id: &str) -> Result<Connection> {
        let env = self
            .c
            .envelope(&Spec::new(reqwest::Method::POST, "/ws/ticket").json(json!({})).retry())
            .await?
            .data;
        let ticket = env
            .data
            .get("ticket")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Decode("the ticket answer has no ticket".into()))?;
        self.connect_with_ticket(session_id, ticket).await
    }

    /// Open the socket with a ticket you already have (for example one your server minted for a browser).
    pub async fn connect_with_ticket(&self, session_id: &str, ticket: &str) -> Result<Connection> {
        let host = self.c.base_url().replacen("https://", "wss://", 1).replacen("http://", "ws://", 1);
        let url = format!("{host}/v1/ws/chat/{session_id}?ticket={ticket}");
        let (ws, _) = tokio_tungstenite::connect_async(url).await.map_err(|e| Error::Connection(e.to_string()))?;
        Ok(Connection { ws, last_seq: 0 })
    }
}

pub struct Connection {
    ws: Socket,
    pub last_seq: u64,
}

impl Connection {
    async fn send(&mut self, mut payload: Value) -> Result<String> {
        let id = payload
            .get("id")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()[..12].to_string());
        payload["id"] = json!(id);
        self.ws
            .send(Message::text(payload.to_string()))
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        Ok(id)
    }
    /// Send a chat message; `body` is merged into the request body (`client_id`, `editor_context`, ...). Returns the message id.
    pub async fn send_chat(&mut self, message: &str, body: Value) -> Result<String> {
        let mut b = json!({"input": {"prompt": message}});
        if let (Some(o), Some(extra)) = (b.as_object_mut(), body.as_object()) {
            o.extend(extra.clone());
        }
        self.send(json!({"type": "chat", "body": b})).await
    }
    pub async fn resume(&mut self, request_id: &str, after: Option<u64>) -> Result<String> {
        let after = after.unwrap_or(self.last_seq);
        self.send(json!({"type": "resume", "request_id": request_id, "after": after})).await
    }
    pub async fn cancel(&mut self, request_id: &str) -> Result<String> {
        self.send(json!({"type": "cancel", "request_id": request_id})).await
    }
    pub async fn ping(&mut self) -> Result<String> {
        self.send(json!({"type": "ping"})).await
    }
    /// The next frame, or `None` when the socket closed.
    pub async fn recv(&mut self) -> Result<Option<Frame>> {
        while let Some(m) = self.ws.next().await {
            match m.map_err(|e| Error::Connection(e.to_string()))? {
                Message::Text(t) => {
                    let f: Frame = serde_json::from_str(t.as_str()).map_err(|e| Error::Decode(e.to_string()))?;
                    if let Some(s) = f.seq {
                        self.last_seq = s;
                    }
                    return Ok(Some(f));
                }
                Message::Close(_) => return Ok(None),
                _ => {}
            }
        }
        Ok(None)
    }
    pub async fn close(&mut self) -> Result<()> {
        self.ws.close(None).await.map_err(|e| Error::Connection(e.to_string()))
    }
}

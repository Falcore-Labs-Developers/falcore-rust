//! Server-sent events: an incremental decoder over bytes (split frames, CRLF, comments), and `EventStream`, which turns events into [`Frame`]s.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::Value;

use crate::error::{error_from_body, Error, Result};
use crate::models::{Envelope, File, Frame, Status, Usage};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
    pub retry: Option<u64>,
}

/// Incremental text/event-stream parser (WHATWG).
#[derive(Debug, Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    id: Option<String>,
    retry: Option<u64>,
    pub last_event_id: Option<String>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((idx, width)) = first_break(&self.buf) {
            let line: Vec<u8> = self.buf.drain(..idx + width).take(idx).collect();
            if let Some(ev) = self.line(&String::from_utf8_lossy(&line)) {
                out.push(ev);
            }
        }
        out
    }

    /// The connection ended: a final line without a newline still counts; a half-built event does not.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).trim_end_matches('\r').to_string();
            if let Some(ev) = self.line(&line) {
                out.push(ev);
            }
        }
        out
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            if self.data.is_empty() && self.event.is_none() {
                self.id = None;
                return None;
            }
            let ev = SseEvent {
                event: self.event.take(),
                data: self.data.join("\n"),
                id: self.id.take(),
                retry: self.retry.take(),
            };
            self.data.clear();
            if ev.id.is_some() {
                self.last_event_id = ev.id.clone();
            }
            return Some(ev);
        }
        if line.starts_with(':') {
            return None;
        }
        let (name, value) = match line.split_once(':') {
            Some((n, v)) => (n, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match name {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            "id" if !value.contains('\0') => self.id = Some(value.to_string()),
            "retry" => {
                if let Ok(n) = value.parse() {
                    self.retry = Some(n)
                }
            }
            _ => {}
        }
        None
    }
}

fn first_break(buf: &[u8]) -> Option<(usize, usize)> {
    let n = buf.iter().position(|b| *b == b'\n');
    let r = buf.iter().position(|b| *b == b'\r');
    match (r, n) {
        (Some(r), n) if n.map_or(true, |n| r < n) => {
            if r + 1 < buf.len() {
                Some((r, if buf[r + 1] == b'\n' { 2 } else { 1 }))
            } else {
                None // a trailing \r may be the first half of \r\n
            }
        }
        (_, Some(n)) => Some((n, 1)),
        _ => None,
    }
}

pub fn frame_from_event(ev: &SseEvent) -> Option<Frame> {
    if ev.data.is_empty() {
        return None;
    }
    let mut raw: Value = serde_json::from_str(&ev.data).ok()?;
    let obj = raw.as_object_mut()?;
    obj.entry("event")
        .or_insert_with(|| Value::String(ev.event.clone().unwrap_or_else(|| "message".into())));
    if let Some(id) = &ev.id {
        obj.entry("id").or_insert_with(|| Value::String(id.clone()));
    }
    serde_json::from_value(raw).ok()
}

const TERMINAL: [&str; 3] = ["done", "error", "cancelled"];

/// Rebuild the envelope a non-streaming call would have returned. An `error` frame becomes `Err`.
pub fn final_from_frames(frames: &[Frame]) -> Result<Envelope> {
    let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
        return Err(Error::Connection("The stream ended without any event.".into()));
    };
    if let Some(f) = frames.iter().find(|f| f.event == "error") {
        return Err(Error::Api(Box::new(error_from_body(Some(&f.data), None, f.request_id.clone(), None))));
    }
    let mut plan: Option<Value> = None;
    let mut texts = String::new();
    for f in frames {
        match f.event.as_str() {
            "plan" => plan = Some(f.data.clone()),
            "message" => {
                if let Some(t) = f.text() {
                    texts.push_str(t)
                }
            }
            _ => {}
        }
    }
    if last.event == "cancelled" {
        return Ok(Envelope {
            success: false,
            request_id: last.request_id.clone().unwrap_or_default(),
            service: None,
            session_id: last.session_id.clone(),
            status: Status::Cancelled,
            data: last.data.clone(),
            files: vec![],
            usage: Usage::default(),
            error: None,
        });
    }
    if last.event != "done" {
        return Err(Error::Connection("The stream ended before it finished (no `done` event).".into()));
    }
    let mut summary = last.data.get("summary").cloned().unwrap_or_else(|| Value::Object(Default::default()));
    // A turn whose client-tool calls failed ends `done` with `status: "failed"` (and a `n placed, m failed` reply): that is not a success.
    let status = match summary.get("status").and_then(Value::as_str) {
        Some("needs_input") => Status::NeedsInput,
        Some("failed") => Status::Failed,
        _ => Status::Completed,
    };
    if let Some(obj) = summary.as_object_mut() {
        if let Some(p) = plan {
            obj.insert("plan".into(), p);
        }
        if !obj.contains_key("reply") && !texts.is_empty() {
            obj.insert("reply".into(), Value::String(texts));
        }
    }
    let files: Vec<File> = last.data.get("files").and_then(|f| serde_json::from_value(f.clone()).ok()).unwrap_or_default();
    let usage: Usage = last.data.get("usage").and_then(|u| serde_json::from_value(u.clone()).ok()).unwrap_or_default();
    Ok(Envelope {
        success: status != Status::Failed,
        request_id: last.request_id.clone().or_else(|| first.request_id.clone()).unwrap_or_default(),
        service: last.service.clone(),
        session_id: last.session_id.clone(),
        status,
        data: summary,
        files,
        usage,
        error: None,
    })
}

type Body = Pin<Box<dyn Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send>>;

/// A stream of [`Frame`]s. Dropping it (or breaking out of the loop) closes the connection. It never reconnects by itself: a billed stream is
/// not silently repeated; resume with `client.requests().events(request_id).after(..)`.
pub struct EventStream {
    body: Body,
    decoder: SseDecoder,
    queue: VecDeque<Frame>,
    seen: Vec<Frame>,
    finished: bool,
    pub request_id: Option<String>,
}

impl EventStream {
    pub(crate) fn new(response: reqwest::Response) -> Self {
        let request_id = response.headers().get("x-request-id").and_then(|v| v.to_str().ok()).map(String::from);
        Self {
            body: Box::pin(response.bytes_stream()),
            decoder: SseDecoder::new(),
            queue: VecDeque::new(),
            seen: Vec::new(),
            finished: false,
            request_id,
        }
    }

    pub fn last_event_id(&self) -> Option<&str> {
        self.decoder.last_event_id.as_deref()
    }

    /// Read to the end (if not already) and return the final answer. A stream `error` frame is returned as `Err`.
    pub async fn get_final(&mut self) -> Result<Envelope> {
        while self.next().await.transpose()?.is_some() {}
        final_from_frames(&self.seen)
    }

    /// Only the assistant's reply text, piece by piece.
    pub fn text(self) -> impl Stream<Item = Result<String>> {
        self.filter_map(|f| async move {
            match f {
                Ok(f) if f.event == "message" => f.text().map(|t| Ok(t.to_string())),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            }
        })
    }

    fn push(&mut self, events: Vec<SseEvent>) {
        for ev in events {
            if let Some(f) = frame_from_event(&ev) {
                self.queue.push_back(f);
            }
        }
    }
}

impl Stream for EventStream {
    type Item = Result<Frame>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(f) = self.queue.pop_front() {
                if TERMINAL.contains(&f.event.as_str()) {
                    self.finished = true;
                    self.queue.clear();
                }
                self.seen.push(f.clone());
                return Poll::Ready(Some(Ok(f)));
            }
            if self.finished {
                return Poll::Ready(None);
            }
            match self.body.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    let evs = self.decoder.feed(&chunk);
                    self.push(evs);
                }
                Poll::Ready(Some(Err(e))) => {
                    self.finished = true;
                    return Poll::Ready(Some(Err(if e.is_timeout() { Error::Timeout } else { Error::Connection(e.to_string()) })));
                }
                Poll::Ready(None) => {
                    self.finished = true;
                    let evs = self.decoder.finish();
                    self.push(evs);
                }
            }
        }
    }
}

//! Background requests (`.start()`): a [`Job`] follows one request by id. Following is free at the gateway but counts toward the per-minute
//! limit, so [`Job::wait`] long-polls (`Prefer: wait=25`) instead of polling tightly.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::client::Falcore;
use crate::error::{error_from_body, Error, ErrorKind, Result};
use crate::models::{Envelope, Frame, Status};
use crate::sse::EventStream;
use futures_util::StreamExt;

/// Turn a settled request into its answer or its error; `{request, result}` is unwrapped to the synchronous shape.
pub(crate) fn finished(mut env: Envelope, request_id: &str) -> Result<Envelope> {
    match env.status {
        Status::Failed => {
            let body = env
                .error
                .as_ref()
                .map(|e| serde_json::json!({"code": e.code, "message": e.message, "retryable": e.retryable, "details": e.details}))
                .unwrap_or_else(|| serde_json::json!({"code": "INTERNAL", "message": "The request failed."}));
            let mut err = error_from_body(Some(&body), None, Some(request_id.to_string()), None);
            if err.kind == ErrorKind::Other {
                err.kind = ErrorKind::JobFailed;
            }
            Err(Error::Api(Box::new(err)))
        }
        Status::Cancelled => Err(Error::JobCancelled(request_id.to_string())),
        _ => {
            if env.data.get("request").is_some() && env.data.get("result").is_some() {
                let result = env.data.get_mut("result").map(Value::take).unwrap_or(Value::Null);
                env.data = if result.is_null() { Value::Object(Default::default()) } else { result };
            }
            Ok(env)
        }
    }
}

/// A request running in the background. [`Job::wait`] returns the same envelope a synchronous call would have.
pub struct Job {
    client: Falcore,
    pub request_id: String,
    pub accepted: Envelope,
    pub latest: Envelope,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Job {{ request_id: {:?}, status: {:?} }}", self.request_id, self.latest.status)
    }
}

impl Job {
    pub(crate) fn new(client: Falcore, accepted: Envelope) -> Self {
        Job {
            client,
            request_id: accepted.request_id.clone(),
            latest: accepted.clone(),
            accepted,
        }
    }

    pub fn status(&self) -> Status {
        self.latest.status
    }

    /// Fetch the current state; `wait_seconds` (<= 25) holds the call until it changes.
    pub async fn get(&mut self, wait_seconds: Option<u32>) -> Result<&Envelope> {
        self.latest = self.client.requests().get(&self.request_id).wait(wait_seconds).send().await?;
        Ok(&self.latest)
    }

    /// Long-poll until `completed` or `needs_input`. A failed request returns its own error; a cancelled one `Error::JobCancelled`.
    pub async fn wait(&mut self, timeout: Duration) -> Result<Envelope> {
        self.wait_with(timeout, |_| {}).await
    }

    pub async fn wait_with(&mut self, timeout: Duration, mut on_progress: impl FnMut(&Envelope)) -> Result<Envelope> {
        let deadline = Instant::now() + timeout;
        while self.latest.status.is_active() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::JobTimeout {
                    request_id: self.request_id.clone(),
                    seconds: timeout.as_secs(),
                });
            }
            let secs = left.as_secs().clamp(1, 25) as u32;
            let env = self.get(Some(secs)).await?.clone();
            on_progress(&env);
        }
        finished(self.latest.clone(), &self.request_id)
    }

    pub async fn cancel(&mut self) -> Result<&Envelope> {
        self.latest = self.client.requests().cancel(&self.request_id).await?;
        Ok(&self.latest)
    }

    /// The request's events on one connection (replay from the start, or after event id `after`).
    pub async fn events(&self, after: Option<&str>) -> Result<EventStream> {
        self.client.requests().events(&self.request_id, after).await
    }

    /// Every event, resuming from the last one seen if the connection drops (replaying is free and never repeats the work).
    pub async fn collect_events(&self) -> Result<Vec<Frame>> {
        let mut frames: Vec<Frame> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut tries = 0;
        loop {
            let mut stream = self.events(cursor.as_deref()).await?;
            let mut broke = None;
            while let Some(item) = stream.next().await {
                match item {
                    Ok(f) => {
                        if let Some(id) = &f.id {
                            cursor = Some(id.as_str().map(String::from).unwrap_or_else(|| id.to_string()));
                        }
                        frames.push(f);
                    }
                    Err(e @ Error::Connection(_)) | Err(e @ Error::Timeout) => {
                        broke = Some(e);
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            match broke {
                None => return Ok(frames),
                Some(e) => {
                    tries += 1;
                    if tries > 3 {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_millis(500 * tries)).await;
                }
            }
        }
    }
}

//! The error type. Every error the API sends (gateway or Catalyst) is one envelope and becomes an [`Error::Api`] with a stable [`ErrorKind`].

use std::time::Duration;

use serde_json::Value;

/// The class of an API error. Branch on this or on `code`, never on `message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// 400 / 422: the request is malformed; `details` lists the fields.
    InvalidRequest,
    /// 401: missing, invalid, revoked or expired key.
    Authentication,
    /// 402 `QUOTA_EXCEEDED`: the balance is used up. Never retried.
    QuotaExceeded,
    /// 403: missing scope (`details.required_scope`), IP not allowed, or account pending.
    PermissionDenied,
    NotFound,
    /// 409: the idempotency key was reused with a different request.
    Conflict,
    PayloadTooLarge,
    /// 429 (`RATE_LIMITED`, `CONCURRENCY_LIMIT`).
    RateLimit,
    /// 5xx.
    InternalServer,
    /// `UPSTREAM_ERROR` / `UPSTREAM_UNAVAILABLE`.
    Upstream,
    /// A background request ended `failed` with a code that has no kind of its own.
    JobFailed,
    Other,
}

/// What the API said about a failed request.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub kind: ErrorKind,
    pub status: Option<u16>,
    pub code: Option<String>,
    pub message: String,
    pub retryable: bool,
    pub request_id: Option<String>,
    pub details: Option<Value>,
    pub retry_after: Option<Duration>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(s) = self.status {
            write!(f, "{s} ")?;
        }
        if let Some(c) = &self.code {
            write!(f, "{c} ")?;
        }
        write!(f, "{}", self.message)?;
        if let Some(r) = &self.request_id {
            write!(f, " (request {r})")?;
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("{0}")]
    Config(String),
    #[error("connection error: {0}")]
    Connection(String),
    #[error("request timed out")]
    Timeout,
    #[error("{0}")]
    Api(Box<ApiError>),
    #[error("request {0} was cancelled")]
    JobCancelled(String),
    #[error("request {request_id} did not finish within {seconds} s")]
    JobTimeout { request_id: String, seconds: u64 },
    #[error("webhook verification failed: {0}")]
    WebhookVerification(&'static str),
    #[error("invalid request: {0}")]
    InvalidParameter(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not decode the response: {0}")]
    Decode(String),
}

impl Error {
    /// The API error, when this is one.
    pub fn api(&self) -> Option<&ApiError> {
        if let Error::Api(a) = self {
            Some(a.as_ref())
        } else {
            None
        }
    }
    pub fn kind(&self) -> Option<ErrorKind> {
        self.api().map(|a| a.kind)
    }
    pub fn code(&self) -> Option<&str> {
        self.api().and_then(|a| a.code.as_deref())
    }
    pub fn request_id(&self) -> Option<&str> {
        self.api().and_then(|a| a.request_id.as_deref())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn kind_for(code: Option<&str>, status: Option<u16>) -> ErrorKind {
    match code {
        Some("INVALID_REQUEST") => return ErrorKind::InvalidRequest,
        Some("UNAUTHORIZED") | Some("KEY_EXPIRED") => return ErrorKind::Authentication,
        Some("QUOTA_EXCEEDED") => return ErrorKind::QuotaExceeded,
        Some("FORBIDDEN") | Some("ACCESS_DENIED") | Some("ACCOUNT_PENDING") => return ErrorKind::PermissionDenied,
        Some("NOT_FOUND") => return ErrorKind::NotFound,
        Some("CONFLICT") => return ErrorKind::Conflict,
        Some("PAYLOAD_TOO_LARGE") => return ErrorKind::PayloadTooLarge,
        Some("RATE_LIMITED") | Some("CONCURRENCY_LIMIT") => return ErrorKind::RateLimit,
        Some("UPSTREAM_ERROR") | Some("UPSTREAM_UNAVAILABLE") => return ErrorKind::Upstream,
        _ => {}
    }
    match status {
        Some(400) | Some(422) => ErrorKind::InvalidRequest,
        Some(401) => ErrorKind::Authentication,
        Some(402) => ErrorKind::QuotaExceeded,
        Some(403) => ErrorKind::PermissionDenied,
        Some(404) => ErrorKind::NotFound,
        Some(409) => ErrorKind::Conflict,
        Some(413) => ErrorKind::PayloadTooLarge,
        Some(429) => ErrorKind::RateLimit,
        Some(s) if s >= 500 => ErrorKind::InternalServer,
        _ => ErrorKind::Other,
    }
}

fn status_for(code: &str) -> Option<u16> {
    Some(match code {
        "QUOTA_EXCEEDED" => 402,
        "RATE_LIMITED" | "CONCURRENCY_LIMIT" => 429,
        "UNAUTHORIZED" | "KEY_EXPIRED" => 401,
        "FORBIDDEN" => 403,
        "NOT_FOUND" => 404,
        "CONFLICT" => 409,
        "INVALID_REQUEST" => 422,
        _ => return None,
    })
}

/// Build the error from a decoded body: the envelope, a bare error body (a stream `error` frame) or the older `{error, message}` shape.
pub fn error_from_body(body: Option<&Value>, status: Option<u16>, request_id: Option<String>, retry_after: Option<Duration>) -> ApiError {
    let mut code = None;
    let mut message = String::new();
    let mut retryable = None;
    let mut details = None;
    let mut rid = request_id;
    if let Some(Value::Object(b)) = body {
        if let Some(Value::String(r)) = b.get("request_id") {
            rid = Some(r.clone());
        }
        let inner = b.get("error").unwrap_or(&Value::Null);
        let obj = if inner.is_object() {
            inner.as_object()
        } else if b.contains_key("error") {
            None
        } else {
            Some(b)
        };
        if let Some(e) = obj {
            code = e.get("code").and_then(Value::as_str).map(String::from);
            message = e.get("message").and_then(Value::as_str).unwrap_or("").to_string();
            retryable = e.get("retryable").and_then(Value::as_bool);
            details = e.get("details").filter(|d| !d.is_null()).cloned();
        } else {
            code = b.get("error").and_then(Value::as_str).map(String::from);
            message = b.get("message").and_then(Value::as_str).unwrap_or("").to_string();
        }
    }
    let status = status.or_else(|| code.as_deref().and_then(status_for));
    if message.is_empty() {
        message = status.map(|s| format!("HTTP {s}")).unwrap_or_else(|| "Request failed.".into());
    }
    let retryable = retryable.unwrap_or_else(|| status.map(|s| s >= 500 || s == 408 || s == 429).unwrap_or(false));
    ApiError {
        kind: kind_for(code.as_deref(), status),
        status,
        code,
        message,
        retryable,
        request_id: rid,
        details,
        retry_after,
    }
}

/// `Retry-After` / `retry-after-ms` (delta-seconds form only).
pub fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    for (name, div) in [("retry-after-ms", 1000.0), ("retry-after", 1.0)] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<f64>().ok()) {
            if v >= 0.0 {
                return Some(Duration::from_secs_f64(v / div));
            }
        }
    }
    None
}

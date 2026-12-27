//! The client and its transport: auth, headers, timeouts, retries with backoff and `Retry-After`, idempotency keys, error mapping.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::Value;

use crate::error::{error_from_body, parse_retry_after, ApiError, Error, ErrorKind, Result};
use crate::models::Envelope;

pub const DEFAULT_BASE_URL: &str = "https://api.falcorelabs.com";
pub const API_VERSION: &str = "2026-11-08";
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const GENERATION_TIMEOUT: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const INITIAL_DELAY: f64 = 0.5;
const MAX_DELAY: f64 = 8.0;
const MAX_RETRY_AFTER: f64 = 120.0;

/// Per-call options.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    pub timeout: Option<Duration>,
    pub idempotency_key: Option<String>,
    pub max_retries: Option<u32>,
    pub headers: Vec<(String, String)>,
}

pub(crate) type FormFn = Arc<dyn Fn() -> reqwest::multipart::Form + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) enum Body {
    #[default]
    None,
    Json(Value),
    Bytes(Bytes),
    Form(FormFn),
}

pub(crate) struct Spec {
    pub method: Method,
    pub path: String,
    pub body: Body,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub long: bool,
    pub idempotent: bool,
    pub retry: Option<bool>,
    pub auth: bool,
    pub opts: CallOptions,
}

impl Spec {
    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Spec {
            method,
            path: path.into(),
            body: Body::None,
            query: vec![],
            headers: vec![],
            long: false,
            idempotent: false,
            retry: None,
            auth: true,
            opts: CallOptions::default(),
        }
    }
    pub fn json(mut self, v: Value) -> Self {
        self.body = Body::Json(v);
        self
    }
    pub fn query(mut self, k: &str, v: Option<impl ToString>) -> Self {
        if let Some(v) = v {
            self.query.push((k.into(), v.to_string()));
        }
        self
    }
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn long(mut self) -> Self {
        self.long = true;
        self
    }
    pub fn retry(mut self) -> Self {
        self.retry = Some(true);
        self
    }
}

struct Inner {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    timeout: Option<Duration>,
    max_retries: u32,
    headers: Vec<(String, String)>,
}

/// The client. Cheap to clone (shared connection pool).
///
/// ```no_run
/// # async fn run() -> falcore::Result<()> {
/// let client = falcore::Falcore::new()?;                       // reads FALCORE_API_KEY
/// let r = client.wave().generate("my-session", "rain on a tin roof").duration(4.0).send().await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Falcore {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Falcore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Falcore {{ base_url: {:?}, api_key: {:?} }}",
            self.inner.base_url,
            mask_key(&self.inner.api_key)
        )
    }
}

pub fn mask_key(key: &str) -> String {
    let parts: Vec<&str> = key.split('_').collect();
    if parts.len() >= 3 {
        format!("{}_{}_****", parts[0], parts[1])
    } else {
        format!("{}****", key.chars().take(4).collect::<String>())
    }
}

/// Builds a [`Falcore`] client.
#[derive(Default)]
pub struct FalcoreBuilder {
    api_key: Option<String>,
    base_url: Option<String>,
    timeout: Option<Duration>,
    max_retries: Option<u32>,
    headers: Vec<(String, String)>,
    http: Option<reqwest::Client>,
}

impl FalcoreBuilder {
    pub fn api_key(mut self, k: impl Into<String>) -> Self {
        self.api_key = Some(k.into());
        self
    }
    pub fn base_url(mut self, u: impl Into<String>) -> Self {
        self.base_url = Some(u.into());
        self
    }
    /// One timeout for every call. Default: 30 s for reads, 10 minutes for generation and streams.
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }
    pub fn max_retries(mut self, n: u32) -> Self {
        self.max_retries = Some(n);
        self
    }
    pub fn default_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
    /// Use your own `reqwest::Client` (proxy, custom TLS roots).
    pub fn http_client(mut self, c: reqwest::Client) -> Self {
        self.http = Some(c);
        self
    }
    pub fn build(self) -> Result<Falcore> {
        let api_key = self
            .api_key
            .or_else(|| std::env::var("FALCORE_API_KEY").ok())
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::Config("No API key. Call .api_key(..) or set the FALCORE_API_KEY environment variable.".into()))?;
        let base_url = self
            .base_url
            .or_else(|| std::env::var("FALCORE_BASE_URL").ok())
            .unwrap_or_else(|| DEFAULT_BASE_URL.into())
            .trim_end_matches('/')
            .trim_end_matches("/v1") // "https://host/v1/" and "https://host" are the same
            .trim_end_matches('/')
            .to_string();
        let http = match self.http {
            Some(h) => h,
            None => reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .map_err(|e| Error::Config(e.to_string()))?,
        };
        Ok(Falcore {
            inner: Arc::new(Inner {
                http,
                api_key,
                base_url,
                timeout: self.timeout,
                max_retries: self.max_retries.unwrap_or(2),
                headers: self.headers,
            }),
        })
    }
}

/// The answer plus the HTTP details (headers, status, request id).
#[derive(Debug, Clone)]
pub struct ApiResponse<T> {
    pub data: T,
    pub status: u16,
    pub headers: HeaderMap,
    pub request_id: Option<String>,
}

impl<T> ApiResponse<T> {
    pub fn idempotent_replayed(&self) -> bool {
        self.headers.get("idempotent-replayed").and_then(|v| v.to_str().ok()) == Some("true")
    }
    pub fn rate_limit_remaining(&self) -> Option<i64> {
        self.headers
            .get("ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
    }
}

pub fn new_idempotency_key() -> String {
    format!("falcore-{}", uuid::Uuid::new_v4().simple())
}

fn retry_delay(attempt: u32, after: Option<Duration>) -> Duration {
    if let Some(a) = after {
        if a.as_secs_f64() <= MAX_RETRY_AFTER {
            return a;
        }
    }
    let base = (INITIAL_DELAY * 2f64.powi(attempt as i32)).min(MAX_DELAY);
    Duration::from_secs_f64(base * (1.0 - 0.25 * rand::thread_rng().gen::<f64>()))
}

/// Never retries QUOTA_EXCEEDED or other 4xx; honours `error.retryable`.
fn should_retry(status: u16, err: &ApiError) -> bool {
    if status == 402 || err.kind == ErrorKind::QuotaExceeded {
        return false;
    }
    match status {
        409 => err.retryable,
        408 | 429 => true,
        s if s >= 500 => err.retryable,
        _ => false,
    }
}

impl Falcore {
    /// A client from `FALCORE_API_KEY` (and `FALCORE_BASE_URL`).
    pub fn new() -> Result<Self> {
        Self::builder().build()
    }
    pub fn builder() -> FalcoreBuilder {
        FalcoreBuilder::default()
    }
    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{}/v1{}", self.inner.base_url, path)
        }
    }

    fn headers(&self, spec: &Spec, key: &Option<String>) -> Result<HeaderMap> {
        let mut h = HeaderMap::new();
        let mut put = |k: &str, v: &str| -> Result<()> {
            h.insert(
                HeaderName::from_bytes(k.as_bytes()).map_err(|e| Error::Config(e.to_string()))?,
                HeaderValue::from_str(v).map_err(|e| Error::Config(e.to_string()))?,
            );
            Ok(())
        };
        put("user-agent", &format!("falcore-rust/{} (reqwest)", env!("CARGO_PKG_VERSION")))?;
        put("falcore-version", API_VERSION)?;
        put("accept", "application/json")?;
        for (k, v) in self.inner.headers.iter().chain(spec.headers.iter()).chain(spec.opts.headers.iter()) {
            put(k, v)?;
        }
        if spec.auth {
            put("authorization", &format!("Bearer {}", self.inner.api_key))?;
        }
        if let Some(k) = key {
            put("idempotency-key", k)?;
        }
        Ok(h)
    }

    /// Send with retries; returns the successful response (body unread) or the error.
    pub(crate) async fn send(&self, spec: &Spec, stream: bool) -> Result<reqwest::Response> {
        let retries = spec.opts.max_retries.unwrap_or(self.inner.max_retries);
        let key = if spec.idempotent {
            Some(spec.opts.idempotency_key.clone().unwrap_or_else(new_idempotency_key))
        } else {
            None
        };
        let may_retry = spec
            .retry
            .unwrap_or_else(|| matches!(spec.method, Method::GET | Method::HEAD | Method::PUT | Method::DELETE) || key.is_some());
        let timeout = spec
            .opts
            .timeout
            .or(self.inner.timeout)
            .unwrap_or(if spec.long { GENERATION_TIMEOUT } else { READ_TIMEOUT });
        let mut attempt = 0u32;
        loop {
            let mut req = self
                .inner
                .http
                .request(spec.method.clone(), self.url(&spec.path))
                .headers(self.headers(spec, &key)?);
            if !stream {
                req = req.timeout(timeout);
            }
            if !spec.query.is_empty() {
                req = req.query(&spec.query);
            }
            req = match &spec.body {
                Body::None => req,
                Body::Json(v) => req.json(v),
                Body::Bytes(b) => req.body(b.clone()),
                Body::Form(f) => req.multipart(f()),
            };
            match req.send().await {
                Err(e) => {
                    if attempt < retries && may_retry {
                        tokio::time::sleep(retry_delay(attempt, None)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(if e.is_timeout() {
                        Error::Timeout
                    } else {
                        Error::Connection(e.without_url().to_string())
                    });
                }
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let headers = resp.headers().clone();
                    let rid = headers.get("x-request-id").and_then(|v| v.to_str().ok()).map(String::from);
                    let text = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
                    let body: Option<Value> = serde_json::from_slice(&text).ok();
                    let mut err = error_from_body(body.as_ref(), Some(status), rid, parse_retry_after(&headers));
                    if body.is_none() && status == 413 {
                        err.message = "The request body is too large for one request. Upload big files with client.uploads().create().".into();
                    }
                    if should_retry(status, &err) && attempt < retries && may_retry {
                        tokio::time::sleep(retry_delay(attempt, err.retry_after)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(Error::Api(Box::new(err)));
                }
            }
        }
    }

    pub(crate) async fn envelope(&self, spec: &Spec) -> Result<ApiResponse<Envelope>> {
        let resp = self.send(spec, false).await?;
        parse_envelope(resp).await
    }
}

pub(crate) async fn parse_envelope(resp: reqwest::Response) -> Result<ApiResponse<Envelope>> {
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let request_id = headers.get("x-request-id").and_then(|v| v.to_str().ok()).map(String::from);
    let bytes = resp.bytes().await.map_err(|e| Error::Connection(e.to_string()))?;
    let mut env: Envelope =
        serde_json::from_slice(&bytes).map_err(|e| Error::Decode(format!("the server answered {status} with a body that is not an envelope ({e})")))?;
    if env.request_id.is_empty() {
        env.request_id = request_id.clone().unwrap_or_default();
    }
    for f in &mut env.files {
        // a file always knows its session, so it can be downloaded without bookkeeping
        if f.session_id.is_none() {
            f.session_id = env.session_id.clone();
        }
    }
    Ok(ApiResponse {
        data: env,
        status,
        headers,
        request_id,
    })
}

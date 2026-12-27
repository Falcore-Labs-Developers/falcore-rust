//! The API areas: wave, composer, chat, assets, requests, sessions, tools, usage, tokens, webhooks, files, uploads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::client::{parse_envelope, ApiResponse, Body, CallOptions, Falcore, Spec};
use crate::error::{Error, ErrorKind, Result};
use crate::job::Job;
use crate::models::*;
use crate::sse::EventStream;
use crate::webhooks;

const SINGLE_UPLOAD_LIMIT: u64 = 90 * 1024 * 1024;

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|e| Error::Decode(e.to_string()))
}

// ------------------------------------------------------------------------------------------- generate builder
/// A generation request (wave, composer, chat, regenerate). `send()` waits for the answer, `start()` runs it in the background and returns a
/// [`Job`], `stream()` returns server-sent events.
pub struct GenerateBuilder {
    client: Falcore,
    path: &'static str,
    body: Map<String, Value>,
    options: Map<String, Value>,
    call: CallOptions,
    webhook: bool,
}

impl GenerateBuilder {
    pub(crate) fn new(client: &Falcore, path: &'static str, body: Value) -> Self {
        GenerateBuilder {
            client: client.clone(),
            path,
            body: body.as_object().cloned().unwrap_or_default(),
            options: Map::new(),
            call: CallOptions::default(),
            webhook: false,
        }
    }
    fn opt(mut self, k: &str, v: Value) -> Self {
        self.options.insert(k.into(), v);
        self
    }
    fn input(mut self, k: &str, v: Value) -> Self {
        self.body
            .entry("input")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .map(|o| o.insert(k.into(), v));
        self
    }
    fn top(mut self, k: &str, v: Value) -> Self {
        self.body.insert(k.into(), v);
        self
    }

    pub fn model(self, m: impl Into<String>) -> Self {
        self.top("model", json!(m.into()))
    }
    pub fn duration(self, seconds: f64) -> Self {
        self.opt("duration", json!(seconds))
    }
    pub fn steps(self, n: u32) -> Self {
        self.opt("steps", json!(n))
    }
    pub fn guidance_scale(self, g: f64) -> Self {
        self.opt("guidance_scale", json!(g))
    }
    pub fn effort(self, e: impl Into<String>) -> Self {
        self.opt("effort", json!(e.into()))
    }
    pub fn prompts(self, p: Vec<String>) -> Self {
        self.input("prompts", json!(p))
    }
    pub fn video_id(self, v: impl Into<String>) -> Self {
        self.input("video_id", json!(v.into()))
    }
    pub fn plan_markdown(self, md: impl Into<String>) -> Self {
        self.top("plan_markdown", json!(md.into()))
    }
    pub fn client_id(self, id: impl Into<String>) -> Self {
        self.top("client_id", json!(id.into()))
    }
    pub fn editor_context(self, v: Value) -> Self {
        self.top("editor_context", v)
    }
    pub fn metadata(self, v: Value) -> Self {
        self.top("metadata", v)
    }
    pub fn chunk_id(self, id: impl Into<String>) -> Self {
        self.top("chunk_id", json!(id.into()))
    }
    pub fn mode(self, m: impl Into<String>) -> Self {
        self.top("mode", json!(m.into()))
    }
    /// Answer an agent's `tool_call`: `tool_call_id` plus the `result` object (`success`, `data`, `error`).
    pub fn client_tool_result(self, tool_call_id: Option<&str>, result: Value) -> Self {
        self.top("client_tool_result", json!({"tool_call_id": tool_call_id, "result": result}))
    }
    /// Answer the calls of a multi-call turn: one `{tool_call_id, result}` per call, in one request or spread over several (the turn stays
    /// `needs_input` until every id is answered; an unknown id is refused).
    pub fn client_tool_results(self, answers: &[crate::ToolAnswer]) -> Self {
        self.top("client_tool_results", json!(answers))
    }
    /// A prompt of your own for `assets().regenerate(..)` (the mode becomes `custom_prompt` unless you set one).
    pub fn prompt(self, text: impl Into<String>) -> Self {
        self.top("prompt", json!(text.into()))
    }
    /// How many times this call may be retried on a transient failure (default: the client's).
    pub fn max_retries(mut self, n: u32) -> Self {
        self.call.max_retries = Some(n);
        self
    }
    /// Call back this URL when a background request settles (use with `start()`); `secret` is at least 16 characters.
    pub fn webhook(mut self, url: impl Into<String>, secret: impl Into<String>) -> Self {
        self.webhook = true;
        self.options.insert("webhook_url".into(), json!(url.into()));
        self.options.insert("webhook_secret".into(), json!(secret.into()));
        self
    }
    /// The key that makes a repeat of this request return the original answer. One is generated if you do not set it; it is reused across retries.
    pub fn idempotency_key(mut self, k: impl Into<String>) -> Self {
        self.call.idempotency_key = Some(k.into());
        self
    }
    pub fn timeout(mut self, d: Duration) -> Self {
        self.call.timeout = Some(d);
        self
    }
    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.call.headers.push((k.into(), v.into()));
        self
    }

    fn spec(mut self, stream: bool, background: bool) -> Result<(Falcore, Spec)> {
        if self.webhook && !background {
            return Err(Error::InvalidParameter("a webhook needs start() (a background request)".into()));
        }
        if self.path != "/assets/regenerate" {
            self.options.insert("stream".into(), json!(stream));
        }
        if background {
            self.options.insert("async".into(), json!(true));
        }
        if !self.options.is_empty() {
            self.body.insert("options".into(), Value::Object(self.options));
        }
        let mut spec = Spec::new(Method::POST, self.path).json(Value::Object(self.body)).long();
        spec.idempotent = true;
        spec.opts = self.call;
        Ok((self.client, spec))
    }

    /// Run and wait for the answer. If the server answers `202` (a background request) use `start()` instead.
    pub async fn send(self) -> Result<Envelope> {
        Ok(self.send_with_response().await?.data)
    }
    pub async fn send_with_response(self) -> Result<ApiResponse<Envelope>> {
        let (client, spec) = self.spec(false, false)?;
        client.envelope(&spec).await
    }
    /// Run in the background and return a [`Job`] at once.
    pub async fn start(self) -> Result<Job> {
        let (client, spec) = self.spec(false, true)?;
        let env = client.envelope(&spec).await?.data;
        Ok(Job::new(client, env))
    }
    /// Server-sent events. Not for background requests.
    pub async fn stream(self) -> Result<EventStream> {
        let (client, mut spec) = self.spec(true, false)?;
        spec.headers.push(("accept".into(), "text/event-stream".into()));
        Ok(EventStream::new(client.send(&spec, true).await?))
    }
}

macro_rules! area {
    ($name:ident) => {
        #[derive(Clone)]
        pub struct $name {
            pub(crate) c: Falcore,
        }
    };
}
area!(Wave);
area!(Composer);
area!(Chat);
area!(Assets);
area!(Requests);
area!(Sessions);
area!(Tools);
area!(UsageApi);
area!(Tokens);
area!(Webhooks);
area!(Files);
area!(Uploads);

impl Falcore {
    pub fn wave(&self) -> Wave {
        Wave { c: self.clone() }
    }
    pub fn composer(&self) -> Composer {
        Composer { c: self.clone() }
    }
    pub fn chat(&self) -> Chat {
        Chat { c: self.clone() }
    }
    pub fn assets(&self) -> Assets {
        Assets { c: self.clone() }
    }
    pub fn requests(&self) -> Requests {
        Requests { c: self.clone() }
    }
    pub fn sessions(&self) -> Sessions {
        Sessions { c: self.clone() }
    }
    pub fn tools(&self) -> Tools {
        Tools { c: self.clone() }
    }
    pub fn usage(&self) -> UsageApi {
        UsageApi { c: self.clone() }
    }
    pub fn tokens(&self) -> Tokens {
        Tokens { c: self.clone() }
    }
    pub fn webhooks(&self) -> Webhooks {
        Webhooks { c: self.clone() }
    }
    pub fn files(&self) -> Files {
        Files { c: self.clone() }
    }
    pub fn uploads(&self) -> Uploads {
        Uploads { c: self.clone() }
    }
}

impl Wave {
    /// Sound effects and ambience from text.
    pub fn generate(&self, session_id: &str, prompt: &str) -> GenerateBuilder {
        GenerateBuilder::new(
            &self.c,
            "/wave",
            json!({"session_id": session_id, "model": "wave-apex-v1", "input": {"prompt": prompt}}),
        )
    }
}
impl Composer {
    /// Music from text.
    pub fn compose(&self, session_id: &str, prompt: &str) -> GenerateBuilder {
        GenerateBuilder::new(
            &self.c,
            "/composer/compose",
            json!({"session_id": session_id, "model": "composer-omni-2.5", "input": {"prompt": prompt}}),
        )
    }
}
impl Chat {
    /// One agent turn. With `.video_id(..)` it starts the video sound-design flow.
    pub fn create(&self, session_id: &str, message: &str) -> GenerateBuilder {
        GenerateBuilder::new(&self.c, "/chat", json!({"session_id": session_id, "input": {"prompt": message}}))
    }
    /// A turn that carries no message (a plan edit or an answer to a tool call).
    pub fn turn(&self, session_id: &str) -> GenerateBuilder {
        GenerateBuilder::new(&self.c, "/chat", json!({"session_id": session_id}))
    }
}
impl Assets {
    /// Redo one sound; ids come from [`Sessions::timeline`].
    pub fn regenerate(&self, session_id: &str, track_id: &str) -> GenerateBuilder {
        GenerateBuilder::new(&self.c, "/assets/regenerate", json!({"session_id": session_id, "track_id": track_id}))
    }
}

// ------------------------------------------------------------------------------------------------ requests
pub struct RequestGet {
    c: Falcore,
    id: String,
    wait: Option<u32>,
}
impl RequestGet {
    /// Hold the call until the request changes or this many seconds (<= 25) pass.
    pub fn wait(mut self, seconds: Option<u32>) -> Self {
        self.wait = seconds;
        self
    }
    pub async fn send(self) -> Result<Envelope> {
        let mut spec = Spec::new(Method::GET, format!("/requests/{}", self.id));
        if let Some(w) = self.wait {
            spec = spec.header("prefer", format!("wait={}", w.clamp(1, 25)));
            spec.opts.timeout = Some(Duration::from_secs(35));
        }
        Ok(self.c.envelope(&spec).await?.data)
    }
}

impl Requests {
    pub fn get(&self, id: &str) -> RequestGet {
        RequestGet {
            c: self.c.clone(),
            id: id.into(),
            wait: None,
        }
    }
    pub async fn cancel(&self, id: &str) -> Result<Envelope> {
        Ok(self.c.envelope(&Spec::new(Method::POST, format!("/requests/{id}/cancel")).retry()).await?.data)
    }
    /// The request's events as a stream; `after` is an event id to resume from.
    pub async fn events(&self, id: &str, after: Option<&str>) -> Result<EventStream> {
        let mut spec = Spec::new(Method::GET, format!("/requests/{id}/events"))
            .long()
            .header("accept", "text/event-stream");
        if let Some(a) = after {
            spec = spec.header("last-event-id", a).query("after", Some(a));
        }
        Ok(EventStream::new(self.c.send(&spec, true).await?))
    }
    pub async fn list(&self, session_id: Option<&str>, status: Option<&str>, limit: Option<u32>, cursor: Option<&str>) -> Result<Page<Value>> {
        let spec = Spec::new(Method::GET, "/requests")
            .query("session_id", session_id)
            .query("status", status)
            .query("limit", limit)
            .query("cursor", cursor);
        let env = self.c.envelope(&spec).await?.data;
        Ok(Page {
            items: env.data.get("requests").and_then(Value::as_array).cloned().unwrap_or_default(),
            next_cursor: env.data.get("next_cursor").and_then(Value::as_str).map(String::from),
        })
    }
    /// Every request, following the cursor.
    pub async fn all(&self, session_id: Option<&str>, status: Option<&str>) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self.list(session_id, status, None, cursor.as_deref()).await?;
            out.extend(page.items);
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => return Ok(out),
            }
        }
    }
}

// ------------------------------------------------------------------------- sessions, tools, usage, tokens, webhooks
impl Sessions {
    pub async fn fetch(&self, session_id: &str) -> Result<Envelope> {
        Ok(self.c.envelope(&Spec::new(Method::GET, format!("/fetch/{session_id}"))).await?.data)
    }
    /// The sounds on the timeline with stable public ids (`trk_…`, `chk_…`).
    pub async fn timeline(&self, session_id: &str) -> Result<Timeline> {
        let env = self.fetch(session_id).await?;
        Ok(env.data.get("timeline").cloned().map(parse).transpose()?.unwrap_or_default())
    }
}
impl Tools {
    /// Tell the agent which tools your editor can run. `tools` are `{name, description, input_schema}`; `mode`: upsert, replace, delete.
    pub async fn register(&self, client_id: &str, tools: Vec<Value>, mode: &str) -> Result<Envelope> {
        self.register_with(client_id, tools, mode, None).await
    }
    /// Like [`Tools::register`], with the client's [`crate::ToolCapabilities`] (`multi_call`, `max_calls`) stored beside the tools.
    pub async fn register_with(&self, client_id: &str, tools: Vec<Value>, mode: &str, capabilities: Option<&crate::ToolCapabilities>) -> Result<Envelope> {
        let mut body = json!({"client_id": client_id, "tools": tools, "mode": mode});
        if let Some(caps) = capabilities {
            caps.validate()?;
            body["capabilities"] = json!(caps);
        }
        let spec = Spec::new(Method::POST, "/tools").json(body).retry();
        Ok(self.c.envelope(&spec).await?.data)
    }
}
impl UsageApi {
    /// Plumes remaining and used this month, limits, the key in use. Free; works at a zero balance.
    pub async fn get(&self) -> Result<AccountUsage> {
        parse(self.c.envelope(&Spec::new(Method::GET, "/usage")).await?.data.data)
    }
}
impl Tokens {
    /// A short-lived (30 to 600 s) token for a browser. Call this on your server.
    pub async fn create(&self, ttl_seconds: u32, scopes: Option<Vec<String>>, origin: Option<&str>) -> Result<BrowserToken> {
        let mut body = json!({"ttl_seconds": ttl_seconds});
        if let Some(s) = scopes {
            body["scopes"] = json!(s);
        }
        if let Some(o) = origin {
            body["origin"] = json!(o);
        }
        parse(self.c.envelope(&Spec::new(Method::POST, "/tokens").json(body).retry()).await?.data.data)
    }
}
impl Webhooks {
    pub async fn get(&self) -> Result<Value> {
        Ok(self.c.envelope(&Spec::new(Method::GET, "/webhook")).await?.data.data)
    }
    /// Register an https URL. The answer carries the signing `secret` ONCE; store it.
    pub async fn set(&self, url: &str) -> Result<Value> {
        Ok(self.c.envelope(&Spec::new(Method::PUT, "/webhook").json(json!({"url": url}))).await?.data.data)
    }
    pub async fn delete(&self) -> Result<Value> {
        Ok(self.c.envelope(&Spec::new(Method::DELETE, "/webhook")).await?.data.data)
    }
    /// Check a `Falcore-Signature` header against the raw body; returns the event.
    pub fn verify(&self, payload: &[u8], signature: &str, secret: &str) -> Result<Value> {
        webhooks::verify_webhook(payload, signature, secret, None)
    }
}

// ----------------------------------------------------------------------------------------------- files, uploads
/// Called with `(bytes_done, bytes_total)`; total is 0 when unknown.
pub type Progress = Arc<dyn Fn(u64, u64) + Send + Sync>;

impl Files {
    /// The raw `POST /v1/download` call (session, file and any link options already in `body`).
    pub(crate) async fn link_raw(&self, body: Value) -> Result<DownloadLink> {
        parse(self.c.envelope(&Spec::new(Method::POST, "/download").json(body).retry()).await?.data.data)
    }
    /// A signed link for a file. It needs no key; treat it as a secret until it expires.
    pub async fn url(&self, session_id: &str, file_id: &str, expires_in: Option<u64>) -> Result<DownloadLink> {
        let mut body = json!({"session_id": session_id, "file_id": file_id});
        if let Some(e) = expires_in {
            body["expires_in"] = json!(e);
        }
        parse(self.c.envelope(&Spec::new(Method::POST, "/download").json(body).retry()).await?.data.data)
    }
    /// Download into `dest` atomically (a `.part` file renamed on success) and return the path.
    pub async fn download(&self, session_id: &str, file_id: &str, dest: impl AsRef<Path>, on_progress: Option<Progress>) -> Result<PathBuf> {
        let link = self.url(session_id, file_id, None).await?;
        self.download_url(&link.url, dest, on_progress).await
    }
    pub async fn download_url(&self, url: &str, dest: impl AsRef<Path>, on_progress: Option<Progress>) -> Result<PathBuf> {
        let dest = dest.as_ref().to_path_buf();
        let mut tmp = dest.clone().into_os_string();
        tmp.push(".part");
        let tmp = PathBuf::from(tmp);
        let mut spec = Spec::new(Method::GET, url).long();
        spec.auth = false; // the link's token is the credential
        spec.headers.push(("accept".into(), "*/*".into()));
        let resp = self.c.send(&spec, true).await?;
        let total = resp.content_length().unwrap_or(0);
        let mut file = tokio::fs::File::create(&tmp).await?;
        let mut done = 0u64;
        let mut body = resp.bytes_stream();
        let result: Result<()> = async {
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(|e| Error::Connection(e.to_string()))?;
                file.write_all(&chunk).await?;
                done += chunk.len() as u64;
                if let Some(p) = &on_progress {
                    p(done, total);
                }
            }
            file.flush().await?;
            Ok(())
        }
        .await;
        drop(file);
        match result {
            Ok(()) => {
                tokio::fs::rename(&tmp, &dest).await?;
                Ok(dest)
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                Err(e)
            }
        }
    }
    /// Download into memory.
    pub async fn bytes(&self, session_id: &str, file_id: &str) -> Result<Bytes> {
        let link = self.url(session_id, file_id, None).await?;
        let mut spec = Spec::new(Method::GET, link.url).long();
        spec.auth = false;
        self.c.send(&spec, false).await?.bytes().await.map_err(|e| Error::Connection(e.to_string()))
    }
}

/// Options for [`Uploads::create`].
#[derive(Clone, Default)]
pub struct UploadOptions {
    pub filename: Option<String>,
    pub auto_delete_days: Option<u32>,
    /// `Some(true)`/`Some(false)` forces parts / one request; default: parts above ~90 MB.
    pub multipart: Option<bool>,
    pub concurrency: Option<usize>,
    pub on_progress: Option<Progress>,
}

impl Uploads {
    /// Upload a video (MP4) from a path and return the answer (`data.video_id`, `data.file_id`).
    pub async fn create(&self, session_id: &str, path: impl AsRef<Path>, opts: UploadOptions) -> Result<Envelope> {
        let path = path.as_ref();
        let size = tokio::fs::metadata(path).await?.len();
        let filename = opts
            .filename
            .clone()
            .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "video.mp4".into());
        if opts.multipart.unwrap_or(size > SINGLE_UPLOAD_LIMIT) {
            return self.parts(session_id, path, size, &filename, opts).await;
        }
        let data = Bytes::from(tokio::fs::read(path).await?);
        self.single(session_id, data, &filename, opts).await
    }

    /// Upload bytes held in memory (one request, or parts above ~90 MB).
    pub async fn create_bytes(&self, session_id: &str, data: Bytes, filename: &str, opts: UploadOptions) -> Result<Envelope> {
        let size = data.len() as u64;
        if !opts.multipart.unwrap_or(size > SINGLE_UPLOAD_LIMIT) {
            return self.single(session_id, data, filename, opts).await;
        }
        let tmp = std::env::temp_dir().join(format!("falcore-upload-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::write(&tmp, &data).await?;
        let out = self.parts(session_id, &tmp, size, filename, opts).await;
        let _ = tokio::fs::remove_file(&tmp).await;
        out
    }

    async fn parts(&self, session_id: &str, path: &Path, size: u64, filename: &str, opts: UploadOptions) -> Result<Envelope> {
        let mut body = json!({"session_id": session_id, "filename": filename, "size_bytes": size, "content_type": "video/mp4"});
        if let Some(d) = opts.auto_delete_days {
            body["auto_delete_days"] = json!(d);
        }
        let plan: UploadPlan = parse(self.c.envelope(&Spec::new(Method::POST, "/uploads").json(body).retry()).await?.data.data)?;
        self.resume(&plan.upload_id, path, opts).await
    }

    async fn single(&self, session_id: &str, data: Bytes, filename: &str, opts: UploadOptions) -> Result<Envelope> {
        let size = data.len() as u64;
        let (sid, name, days) = (session_id.to_string(), filename.to_string(), opts.auto_delete_days);
        let form: crate::client::FormFn = Arc::new(move || {
            let mut f = reqwest::multipart::Form::new().text("session_id", sid.clone());
            if let Some(d) = days {
                f = f.text("auto_delete_days", d.to_string());
            }
            let part = reqwest::multipart::Part::stream(data.clone())
                .file_name(name.clone())
                .mime_str("video/mp4")
                .expect("static mime");
            f.part("file", part)
        });
        let mut spec = Spec::new(Method::POST, "/upload").long().retry();
        spec.body = Body::Form(form);
        let env = self.c.envelope(&spec).await?.data;
        if let Some(p) = &opts.on_progress {
            p(size, size);
        }
        Ok(env)
    }

    pub async fn get(&self, upload_id: &str) -> Result<UploadPlan> {
        parse(self.c.envelope(&Spec::new(Method::GET, format!("/uploads/{upload_id}"))).await?.data.data)
    }

    /// Send the parts the server does not have yet, then complete. Safe to call again after any failure.
    pub async fn resume(&self, upload_id: &str, path: impl AsRef<Path>, opts: UploadOptions) -> Result<Envelope> {
        let path = path.as_ref().to_path_buf();
        let size = tokio::fs::metadata(&path).await?.len();
        let plan = self.get(upload_id).await?;
        let part = plan.part_size_bytes;
        let missing_bytes: u64 = plan.parts_missing.iter().map(|n| part.min(size - (*n as u64 - 1) * part)).sum();
        let sent = Arc::new(std::sync::atomic::AtomicU64::new(size - missing_bytes));
        let gate = Arc::new(tokio::sync::Semaphore::new(opts.concurrency.unwrap_or(3).max(1)));
        let mut tasks = tokio::task::JoinSet::new();
        for n in plan.parts_missing.clone() {
            let (this, path, gate, sent, on) = (self.clone(), path.clone(), gate.clone(), sent.clone(), opts.on_progress.clone());
            let upload_id = upload_id.to_string();
            tasks.spawn(async move {
                let _permit = gate.acquire_owned().await.map_err(|e| Error::Connection(e.to_string()))?;
                let mut f = tokio::fs::File::open(&path).await?;
                f.seek(std::io::SeekFrom::Start((n as u64 - 1) * part)).await?;
                let len = part.min(size - (n as u64 - 1) * part) as usize;
                let mut buf = vec![0u8; len];
                f.read_exact(&mut buf).await?;
                let digest = hex::encode(Sha256::digest(&buf));
                let mut spec = Spec::new(Method::PUT, format!("/uploads/{upload_id}/parts/{n}"))
                    .long()
                    .header("content-type", "application/octet-stream")
                    .header("x-content-sha256", digest);
                spec.body = Body::Bytes(Bytes::from(buf));
                this.c.envelope(&spec).await?;
                let done = sent.fetch_add(len as u64, std::sync::atomic::Ordering::SeqCst) + len as u64;
                if let Some(p) = on {
                    p(done, size);
                }
                Ok::<(), Error>(())
            });
        }
        while let Some(r) = tasks.join_next().await {
            r.map_err(|e| Error::Connection(e.to_string()))??;
        }
        self.complete(upload_id).await
    }
    pub async fn complete(&self, upload_id: &str) -> Result<Envelope> {
        Ok(self
            .c
            .envelope(&Spec::new(Method::POST, format!("/uploads/{upload_id}/complete")).long().retry())
            .await?
            .data)
    }
    pub async fn abort(&self, upload_id: &str) -> Result<Envelope> {
        Ok(self.c.envelope(&Spec::new(Method::DELETE, format!("/uploads/{upload_id}"))).await?.data)
    }
}

#[allow(dead_code)]
fn _kind(_: ErrorKind) {}
#[allow(dead_code)]
async fn _p(r: reqwest::Response) -> Result<ApiResponse<Envelope>> {
    parse_envelope(r).await
}

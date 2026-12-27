//! [`Catalyst`]: the front door of the SDK.
//!
//! ```no_run
//! # async fn run() -> falcore::Result<()> {
//! use falcore::Catalyst;
//!
//! let catalyst = Catalyst::new("fal_live_...")?;                 // or Catalyst::from_env()? with FALCORE_API_KEY set
//!
//! let sound = catalyst.wave().generate("rain on a tin roof").duration(4.0).send().await?;
//! catalyst.download(&sound).send().await?;                         // ./<file_id>.mp3
//!
//! let song = catalyst.composer().compose("calm piano").effort("low").send().await?;
//! catalyst.download(song.master().unwrap()).to("song.mp3").send().await?;
//! # Ok(()) }
//! ```
//!
//! It wraps [`Falcore`] (every `Falcore` method is also available on `Catalyst` through `Deref`) and removes the two things that get in
//! the way of a first call: the session id (a private one is created for you; call `.session_id(..)` to share or continue one) and the
//! file-to-session bookkeeping (a file the SDK returned knows its session, so `catalyst.download(&file)` needs nothing else).

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use reqwest::Method;
use serde_json::{json, Value};

use crate::client::{Falcore, FalcoreBuilder, Spec};
use crate::editor::EditorContext;
use crate::error::{Error, Result};
use crate::job::Job;
use crate::models::{DownloadLink, Envelope, File, ToolAnswer};
use crate::resources::{GenerateBuilder, Progress, UploadOptions};
use crate::sse::EventStream;
use crate::tools::{scope_id, CatalystTools, DEFAULT_CLIENT_ID};
use crate::validate as V;

/// The format audio downloads in when you do not choose one.
pub const DEFAULT_FORMAT: &str = "mp3";
pub const MCP_URL: &str = "https://api.falcorelabs.com/mcp";

fn new_session_id() -> String {
    format!("sdk-{}", &uuid::Uuid::new_v4().simple().to_string()[..20])
}

struct State {
    session: Mutex<String>,
    client_id: Mutex<String>,
    files: Mutex<HashMap<String, String>>,
}

// ---------------------------------------------------------------------------------------------------------------- Catalyst
/// Builds a [`Catalyst`] with non-default settings.
#[derive(Default)]
pub struct CatalystBuilder {
    inner: FalcoreBuilder,
    client_id: Option<String>,
}

impl CatalystBuilder {
    /// Defaults to `$FALCORE_API_KEY`.
    pub fn api_key(mut self, k: impl Into<String>) -> Self {
        self.inner = self.inner.api_key(k);
        self
    }
    /// For staging and self-hosting only (default `https://api.falcorelabs.com`; a trailing `/v1` is accepted).
    pub fn base_url(mut self, u: impl Into<String>) -> Self {
        self.inner = self.inner.base_url(u);
        self
    }
    /// One timeout for every call. Default: 30 s for reads, 10 minutes for generation and streams.
    pub fn timeout(mut self, d: Duration) -> Self {
        self.inner = self.inner.timeout(d);
        self
    }
    /// Retries for retryable failures (default 2; 0 turns them off).
    pub fn max_retries(mut self, n: u32) -> Self {
        self.inner = self.inner.max_retries(n);
        self
    }
    pub fn default_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.inner = self.inner.default_header(k, v);
        self
    }
    /// Use your own `reqwest::Client` (proxy, custom TLS roots).
    pub fn http_client(mut self, c: reqwest::Client) -> Self {
        self.inner = self.inner.http_client(c);
        self
    }
    /// The tool-set name `catalyst.tools()` uses when you do not pass one (default `sdk`).
    pub fn client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }
    pub fn build(self) -> Result<Catalyst> {
        let catalyst = Catalyst::from_client(self.inner.build()?);
        if let Some(id) = self.client_id {
            catalyst.set_client_id(&id)?;
        }
        Ok(catalyst)
    }
}

/// The Falcore client. Cheap to clone (shared connection pool and session).
#[derive(Clone)]
pub struct Catalyst {
    client: Falcore,
    state: Arc<State>,
}

impl std::fmt::Debug for Catalyst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Catalyst({:?})", self.client)
    }
}

impl Deref for Catalyst {
    type Target = Falcore;
    fn deref(&self) -> &Falcore {
        &self.client
    }
}

impl Catalyst {
    /// A client for this API key.
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Self::builder().api_key(api_key).build()
    }
    /// A client from `FALCORE_API_KEY` (and `FALCORE_BASE_URL`).
    pub fn from_env() -> Result<Self> {
        Self::builder().build()
    }
    pub fn builder() -> CatalystBuilder {
        CatalystBuilder::default()
    }
    /// Wrap an existing [`Falcore`] client.
    pub fn from_client(client: Falcore) -> Self {
        Catalyst {
            client,
            state: Arc::new(State {
                session: Mutex::new(new_session_id()),
                client_id: Mutex::new(DEFAULT_CLIENT_ID.to_string()),
                files: Mutex::new(HashMap::new()),
            }),
        }
    }
    /// The lower-level client. Its calls take the session id first and return plain envelopes.
    pub fn falcore(&self) -> &Falcore {
        &self.client
    }

    /// The session used when a call does not set `.session_id(..)`.
    pub fn default_session(&self) -> String {
        self.state.session.lock().unwrap().clone()
    }
    /// Continue earlier work by making `id` the default session.
    pub fn set_default_session(&self, id: &str) -> Result<()> {
        V::identifier("session_id", id)?;
        *self.state.session.lock().unwrap() = id.to_string();
        Ok(())
    }
    /// Make `id` the session every later call uses, and return it. Use it to continue earlier work, or to give each of your users or
    /// clients their own session. Tools belong to the session they were registered in, so register them again after switching if the new
    /// session should have them.
    pub fn update_session_id(&self, id: &str) -> Result<String> {
        if id.is_empty() {
            return Err(V::bad("session_id", "cannot be empty."));
        }
        self.set_default_session(id)?;
        Ok(id.to_string())
    }
    /// The tool-set name `catalyst.tools()` uses when you do not pass one (default `sdk`).
    pub fn client_id(&self) -> String {
        self.state.client_id.lock().unwrap().clone()
    }
    pub fn set_client_id(&self, id: &str) -> Result<()> {
        V::identifier("client_id", id)?;
        if id.is_empty() {
            return Err(V::bad("client_id", "cannot be empty."));
        }
        *self.state.client_id.lock().unwrap() = id.to_string();
        Ok(())
    }
    /// The `client_id` sent to the API for a tool set: `<client_id>:<session_id>` (the client's own unless given).
    pub(crate) fn tool_scope(&self, client_id: Option<&str>, session_id: Option<&str>) -> Result<String> {
        let client = client_id.map(String::from).unwrap_or_else(|| self.client_id());
        let session = session_id.map(String::from).unwrap_or_else(|| self.default_session());
        scope_id(&client, &session)
    }
    /// Client tools: what your editor can run for the agent, kept per session. (The raw, session-less calls are `catalyst.falcore().tools()`.)
    pub fn tools(&self) -> CatalystTools {
        CatalystTools { c: self.clone() }
    }
    /// Start a fresh default session and return its id.
    pub fn new_session(&self) -> String {
        let id = new_session_id();
        *self.state.session.lock().unwrap() = id.clone();
        id
    }
    fn sid(&self, explicit: &Option<String>) -> String {
        explicit.clone().unwrap_or_else(|| self.default_session())
    }
    fn remember(&self, f: &File) {
        if let Some(s) = &f.session_id {
            self.state.files.lock().unwrap().insert(f.file_id.clone(), s.clone());
        }
    }
    fn wrap(&self, env: Envelope) -> Generation {
        for f in &env.files {
            self.remember(f);
        }
        Generation { env, catalyst: self.clone() }
    }

    /// Sound effects and ambience from text.
    pub fn wave(&self) -> WaveApi {
        WaveApi { c: self.clone() }
    }
    /// Music from text.
    pub fn composer(&self) -> ComposerApi {
        ComposerApi { c: self.clone() }
    }
    /// The agent.
    pub fn chat(&self) -> ChatApi {
        ChatApi { c: self.clone() }
    }
    /// Redo ONE sound of a session: `track_id` is a `trk_..` id from the session's timeline. Nothing else changes, so a client downloads and swaps
    /// only the new file (see [`crate::Timeline::changed_since`]).
    ///
    /// ```no_run
    /// # async fn run(catalyst: falcore::Catalyst) -> falcore::Result<()> {
    /// let take = catalyst.regenerate("trk_2c2fcb96d5bafd72e7cb").prompt("a heavier footstep on wood").send().await?;
    /// println!("new file: {:?}", take.file().map(|f| &f.file_id));
    /// # Ok(()) }
    /// ```
    pub fn regenerate(&self, track_id: impl Into<String>) -> RegenerateRequest {
        RegenerateRequest {
            c: self.clone(),
            track_id: track_id.into(),
            chunk_id: None,
            mode: None,
            prompt: None,
            client_id: None,
            common: JobCommon::default(),
        }
    }
    /// Download a file (a `&File`, a `&Generation`, a file id, or `(file_id, session_id)`).
    pub fn download(&self, target: impl Into<Target>) -> DownloadRequest {
        DownloadRequest::new(self.clone(), target.into())
    }
    /// A signed link without downloading: `catalyst.url(&file).link().await?`.
    pub fn url(&self, target: impl Into<Target>) -> DownloadRequest {
        DownloadRequest::new(self.clone(), target.into())
    }
    /// Download everything a generation produced into a folder.
    pub fn download_all(&self, generation: &Generation, dest: impl AsRef<Path>) -> DownloadAllRequest {
        DownloadAllRequest {
            c: self.clone(),
            generation: generation.clone(),
            dest: dest.as_ref().to_path_buf(),
            stems: true,
            format: None,
            stem_format: None,
            overwrite: true,
            link: LinkParams::default(),
            session_id: None,
            on_progress: None,
        }
    }
    /// Upload a video (MP4) to a session.
    pub fn upload(&self, path: impl AsRef<Path>) -> UploadRequest {
        UploadRequest {
            c: self.clone(),
            path: path.as_ref().to_path_buf(),
            session_id: None,
            opts: UploadOptions::default(),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------- Generation
/// What `send()` returns for wave, composer and chat: the usual [`Envelope`] (through `Deref`) plus shortcuts to the files.
#[derive(Clone)]
pub struct Generation {
    env: Envelope,
    catalyst: Catalyst,
}

impl Deref for Generation {
    type Target = Envelope;
    fn deref(&self) -> &Envelope {
        &self.env
    }
}

impl std::fmt::Debug for Generation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Generation")
            .field("request_id", &self.env.request_id)
            .field("status", &self.env.status)
            .field("files", &self.env.files.len())
            .finish()
    }
}

impl Generation {
    /// The finished track of a composition (role `master`); for a single sound, that sound.
    pub fn master(&self) -> Option<&File> {
        self.env
            .files
            .iter()
            .find(|f| f.role.as_deref() == Some("master"))
            .or(if self.env.files.len() == 1 { self.env.files.first() } else { None })
    }
    /// The main file: a composition's master, otherwise the first file.
    pub fn file(&self) -> Option<&File> {
        self.master().or(self.env.files.first())
    }
    /// The instrument parts of a composition (kind `stem`).
    pub fn stems(&self) -> Vec<&File> {
        self.env.files.iter().filter(|f| f.kind == "stem").collect()
    }
    /// One stem by instrument name (case does not matter).
    pub fn stem(&self, role: &str) -> Option<&File> {
        self.stems()
            .into_iter()
            .find(|f| f.role.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(role)))
    }
    /// The file behind a timeline track id (`trk_...`). Reads the session timeline (a free call).
    pub async fn track_id(&self, track_id: &str) -> Result<File> {
        let session = self
            .env
            .session_id
            .clone()
            .ok_or_else(|| V::bad("session_id", "this generation has no session."))?;
        let timeline = self.catalyst.sessions().timeline(&session).await?;
        let track = timeline
            .tracks
            .iter()
            .find(|t| t.id == track_id && t.file_id.is_some())
            .ok_or_else(|| V::bad("track_id", format!("no track {track_id:?} in session {session:?}.")))?;
        let mut f = File {
            file_id: track.file_id.clone().unwrap_or_default(),
            kind: "audio".into(),
            ..File::default()
        };
        f.session_id = Some(session);
        self.catalyst.remember(&f);
        Ok(f)
    }
    /// `catalyst.download(self)` (the main file), as a builder.
    pub fn download(&self) -> DownloadRequest {
        self.catalyst.download(self)
    }
    /// The plain answer.
    pub fn into_envelope(self) -> Envelope {
        self.env
    }
}

// ---------------------------------------------------------------------------------------------------------------- shared job options
#[derive(Default, Clone)]
struct JobCommon {
    session_id: Option<String>,
    metadata: Option<Value>,
    idempotency_key: Option<String>,
    timeout: Option<Duration>,
    max_retries: Option<u32>,
    webhook: Option<(String, String)>,
    headers: Vec<(String, String)>,
}

impl JobCommon {
    fn apply(self, mut b: GenerateBuilder) -> GenerateBuilder {
        if let Some(m) = self.metadata {
            b = b.metadata(m);
        }
        if let Some(k) = self.idempotency_key {
            b = b.idempotency_key(k);
        }
        if let Some(t) = self.timeout {
            b = b.timeout(t);
        }
        if let Some(n) = self.max_retries {
            b = b.max_retries(n);
        }
        if let Some((u, s)) = self.webhook {
            b = b.webhook(u, s);
        }
        for (k, v) in self.headers {
            b = b.header(k, v);
        }
        b
    }
}

macro_rules! common_setters {
    () => {
        /// Which session the files belong to. Default: the client's own session.
        pub fn session_id(mut self, id: impl Into<String>) -> Self {
            self.common.session_id = Some(id.into());
            self
        }
        /// Your own JSON data, kept with the request.
        pub fn metadata(mut self, v: Value) -> Self {
            self.common.metadata = Some(v);
            self
        }
        /// Make a repeat of this request return the original answer. One is generated if you do not set it.
        pub fn idempotency_key(mut self, k: impl Into<String>) -> Self {
            self.common.idempotency_key = Some(k.into());
            self
        }
        /// Overrides the client timeout for this call.
        pub fn timeout(mut self, d: Duration) -> Self {
            self.common.timeout = Some(d);
            self
        }
        /// How many times this call may be retried on a transient failure (default: the client's).
        pub fn max_retries(mut self, n: u32) -> Self {
            self.common.max_retries = Some(n);
            self
        }
        /// Call back this URL when a background request ends (use with `start()`); `secret` is 16 to 256 characters.
        pub fn webhook(mut self, url: impl Into<String>, secret: impl Into<String>) -> Self {
            self.common.webhook = Some((url.into(), secret.into()));
            self
        }
        /// Add a header to this call only.
        pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
            self.common.headers.push((k.into(), v.into()));
            self
        }
    };
}

// ---------------------------------------------------------------------------------------------------------------- wave
#[derive(Clone)]
pub struct WaveApi {
    c: Catalyst,
}

impl WaveApi {
    /// Generate a sound from a description. Chain options, then `.send().await`.
    pub fn generate(&self, prompt: impl Into<String>) -> WaveRequest {
        WaveRequest {
            c: self.c.clone(),
            prompt: Some(prompt.into()),
            prompts: None,
            model: None,
            steps: None,
            guidance_scale: None,
            duration: None,
            common: JobCommon::default(),
        }
    }
    /// Generate several sounds in one call (1 to 50 prompts, one file each).
    pub fn generate_many(&self, prompts: Vec<String>) -> WaveRequest {
        WaveRequest {
            c: self.c.clone(),
            prompt: None,
            prompts: Some(prompts),
            model: None,
            steps: None,
            guidance_scale: None,
            duration: None,
            common: JobCommon::default(),
        }
    }
}

pub struct WaveRequest {
    c: Catalyst,
    prompt: Option<String>,
    prompts: Option<Vec<String>>,
    model: Option<String>,
    steps: Option<u32>,
    guidance_scale: Option<f64>,
    duration: Option<f64>,
    common: JobCommon,
}

impl WaveRequest {
    /// `wave-apex-v1` (default). `wave-apex-1` and `wave-apex` are accepted and sent as `wave-apex-v1`.
    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = Some(m.into());
        self
    }
    /// Integer, 10 to 50.
    pub fn steps(mut self, n: u32) -> Self {
        self.steps = Some(n);
        self
    }
    /// 1 to 10.
    pub fn guidance_scale(mut self, g: f64) -> Self {
        self.guidance_scale = Some(g);
        self
    }
    /// Seconds, above 0 and at most 300.
    pub fn duration(mut self, seconds: f64) -> Self {
        self.duration = Some(seconds);
        self
    }
    common_setters!();

    fn build(self) -> Result<(Catalyst, GenerateBuilder)> {
        match (&self.prompt, &self.prompts) {
            (Some(p), None) => V::prompt("prompt", p)?,
            (None, Some(ps)) => V::prompts(ps)?,
            _ => return Err(V::bad("prompt", "give a prompt or a list of prompts, not both.")),
        }
        V::steps(self.steps)?;
        V::range_f64("guidance_scale", self.guidance_scale, V::GUIDANCE_SCALE.0, V::GUIDANCE_SCALE.1, false)?;
        V::range_f64("duration", self.duration, 0.0, V::MAX_DURATION, true)?;
        if let Some(s) = &self.common.session_id {
            V::identifier("session_id", s)?;
        }
        let model = V::model(self.model.as_deref().unwrap_or(V::WAVE_MODEL), V::WAVE_MODELS, V::WAVE_MODEL_ALIASES)?;
        let session = self.c.sid(&self.common.session_id);
        let mut input = serde_json::Map::new();
        if let Some(p) = &self.prompt {
            input.insert("prompt".into(), json!(p));
        }
        if let Some(ps) = &self.prompts {
            input.insert("prompts".into(), json!(ps));
        }
        let mut b = GenerateBuilder::new(
            &self.c.client,
            "/wave",
            json!({"session_id": session, "model": model, "input": Value::Object(input)}),
        );
        if let Some(n) = self.steps {
            b = b.steps(n);
        }
        if let Some(g) = self.guidance_scale {
            b = b.guidance_scale(g);
        }
        if let Some(d) = self.duration {
            b = b.duration(d);
        }
        Ok((self.c, self.common.apply(b)))
    }
    /// Run and wait for the answer.
    pub async fn send(self) -> Result<Generation> {
        let (c, b) = self.build()?;
        Ok(c.wrap(b.send().await?))
    }
    /// Run in the background and return a [`Job`] at once.
    pub async fn start(self) -> Result<Job> {
        self.build()?.1.start().await
    }
    /// Server-sent events.
    pub async fn stream(self) -> Result<EventStream> {
        self.build()?.1.stream().await
    }
}

// ---------------------------------------------------------------------------------------------------------------- composer
#[derive(Clone)]
pub struct ComposerApi {
    c: Catalyst,
}

impl ComposerApi {
    /// Compose music from a description. The result's `master()` is the finished track and `stems()` are the instrument parts.
    /// There is no format option here: a composition is an mp3 master plus MIDI stems; choose a format when you download.
    pub fn compose(&self, prompt: impl Into<String>) -> ComposeRequest {
        ComposeRequest {
            c: self.c.clone(),
            prompt: prompt.into(),
            model: None,
            effort: None,
            duration: None,
            common: JobCommon::default(),
        }
    }
}

pub struct ComposeRequest {
    c: Catalyst,
    prompt: String,
    model: Option<String>,
    effort: Option<String>,
    duration: Option<f64>,
    common: JobCommon,
}

impl ComposeRequest {
    /// `composer-omni-2.5` (default), `composer-omni-2.0`, `wave-composer-omni-v1`, `wave-composer-pulse-v1`.
    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = Some(m.into());
        self
    }
    /// `low` or `medium` (`mid` also accepted).
    pub fn effort(mut self, e: impl Into<String>) -> Self {
        self.effort = Some(e.into());
        self
    }
    /// Seconds, above 0 and at most 300.
    pub fn duration(mut self, seconds: f64) -> Self {
        self.duration = Some(seconds);
        self
    }
    common_setters!();

    fn build(self) -> Result<(Catalyst, GenerateBuilder)> {
        V::prompt("prompt", &self.prompt)?;
        V::range_f64("duration", self.duration, 0.0, V::MAX_DURATION, true)?;
        if let Some(s) = &self.common.session_id {
            V::identifier("session_id", s)?;
        }
        let model = V::model(
            self.model.as_deref().unwrap_or(V::COMPOSER_MODEL),
            V::COMPOSER_MODELS,
            V::COMPOSER_MODEL_ALIASES,
        )?;
        let effort = V::effort(self.effort.as_deref())?;
        let session = self.c.sid(&self.common.session_id);
        let mut b = GenerateBuilder::new(
            &self.c.client,
            "/composer/compose",
            json!({"session_id": session, "model": model, "input": {"prompt": self.prompt}}),
        );
        if let Some(e) = effort {
            b = b.effort(e);
        }
        if let Some(d) = self.duration {
            b = b.duration(d);
        }
        Ok((self.c, self.common.apply(b)))
    }
    pub async fn send(self) -> Result<Generation> {
        let (c, b) = self.build()?;
        Ok(c.wrap(b.send().await?))
    }
    pub async fn start(self) -> Result<Job> {
        self.build()?.1.start().await
    }
    pub async fn stream(self) -> Result<EventStream> {
        self.build()?.1.stream().await
    }
}

// ---------------------------------------------------------------------------------------------------------------- chat
#[derive(Clone)]
pub struct ChatApi {
    c: Catalyst,
}

impl ChatApi {
    /// One agent turn. With `.video_id(..)` it designs sound for that video; `status` is `needs_input` while it waits for you.
    pub fn create(&self, message: impl Into<String>) -> ChatRequest {
        ChatRequest {
            c: self.c.clone(),
            message: Some(message.into()),
            video_id: None,
            plan_markdown: None,
            client_id: None,
            tools: false,
            editor_context: None,
            tool_result: None,
            tool_results: None,
            common: JobCommon::default(),
        }
    }
    /// A turn that carries no message (a plan edit or an answer to a tool call).
    pub fn turn(&self) -> ChatRequest {
        ChatRequest {
            c: self.c.clone(),
            message: None,
            video_id: None,
            plan_markdown: None,
            client_id: None,
            tools: false,
            editor_context: None,
            tool_result: None,
            tool_results: None,
            common: JobCommon::default(),
        }
    }
}

pub struct ChatRequest {
    c: Catalyst,
    message: Option<String>,
    video_id: Option<String>,
    plan_markdown: Option<String>,
    client_id: Option<String>,
    tools: bool,
    editor_context: Option<Value>,
    tool_result: Option<(Option<String>, Value)>,
    tool_results: Option<Vec<ToolAnswer>>,
    common: JobCommon,
}

impl ChatRequest {
    /// A video from `catalyst.upload(..)`.
    pub fn video_id(mut self, v: impl Into<String>) -> Self {
        self.video_id = Some(v.into());
        self
    }
    /// Your edited version of the plan the agent proposed.
    pub fn plan_markdown(mut self, md: impl Into<String>) -> Self {
        self.plan_markdown = Some(md.into());
        self
    }
    /// A named tool set (see `catalyst.tools()`): the agent may use the tools you registered under this name for this session.
    pub fn client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }
    /// Let the agent use this session's tools, registered under the client's default tool-set name (`catalyst.client_id()`).
    pub fn tools(mut self, yes: bool) -> Self {
        self.tools = yes;
        self
    }
    /// Editor state (selection, playhead) the agent may use.
    pub fn editor_context(mut self, v: Value) -> Self {
        self.editor_context = Some(v);
        self
    }
    /// The typed form of [`ChatRequest::editor_context`]: selection, playhead and the timeline geometry (frame rate, sample rate, where the video sits).
    pub fn editor_state(mut self, ctx: &EditorContext) -> Self {
        self.editor_context = serde_json::to_value(ctx).ok();
        self
    }
    /// The result of a tool call the agent asked your app to run.
    pub fn client_tool_result(mut self, tool_call_id: Option<&str>, result: Value) -> Self {
        self.tool_result = Some((tool_call_id.map(String::from), result));
        self
    }
    /// Answers to the calls of a multi-call turn: one [`ToolAnswer`] per call, all in this request or only some (a partial resume: the turn stays
    /// `needs_input` and names the ids still missing; send the rest in a later request).
    pub fn client_tool_results(mut self, answers: Vec<ToolAnswer>) -> Self {
        self.tool_results = Some(answers);
        self
    }
    common_setters!();

    fn build(self) -> Result<(Catalyst, GenerateBuilder)> {
        if let Some(m) = &self.message {
            V::prompt("message", m)?;
        }
        if let Some(s) = &self.common.session_id {
            V::identifier("session_id", s)?;
        }
        if let Some(v) = &self.video_id {
            V::identifier("video_id", v)?;
        }
        let session = self.c.sid(&self.common.session_id);
        let base = self.c.client.chat();
        let mut b = match &self.message {
            Some(m) => base.create(&session, m),
            None => base.turn(&session),
        };
        if let Some(v) = self.video_id {
            b = b.video_id(v);
        }
        if let Some(p) = self.plan_markdown {
            b = b.plan_markdown(p);
        }
        if self.client_id.is_some() || self.tools {
            b = b.client_id(self.c.tool_scope(self.client_id.as_deref(), Some(&session))?);
        }
        if let Some(e) = self.editor_context {
            b = b.editor_context(e);
        }
        if let Some((id, r)) = self.tool_result {
            b = b.client_tool_result(id.as_deref(), r);
        }
        if let Some(answers) = self.tool_results {
            b = b.client_tool_results(&answers);
        }
        Ok((self.c, self.common.apply(b)))
    }
    pub async fn send(self) -> Result<Generation> {
        let (c, b) = self.build()?;
        Ok(c.wrap(b.send().await?))
    }
    pub async fn start(self) -> Result<Job> {
        self.build()?.1.start().await
    }
    pub async fn stream(self) -> Result<EventStream> {
        self.build()?.1.stream().await
    }
}

/// How a regenerated sound is redone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegenerateMode {
    /// The agent sharpens the original prompt (the default when no prompt is given).
    ImprovePrompt,
    /// Same prompt, different generation parameters.
    VaryParams,
    /// Use the prompt you give (the default when one is given).
    CustomPrompt,
}

impl RegenerateMode {
    fn name(self) -> &'static str {
        match self {
            RegenerateMode::ImprovePrompt => "improve_prompt",
            RegenerateMode::VaryParams => "vary_params",
            RegenerateMode::CustomPrompt => "custom_prompt",
        }
    }
}

/// Built by [`Catalyst::regenerate`]. Redoes one sound of a session; the answer's `files` holds the new file and `data.track_id` is unchanged.
pub struct RegenerateRequest {
    c: Catalyst,
    track_id: String,
    chunk_id: Option<String>,
    mode: Option<RegenerateMode>,
    prompt: Option<String>,
    client_id: Option<String>,
    common: JobCommon,
}

impl RegenerateRequest {
    /// Which clip of the lane (`chk_..`): a lane's `trk_` id repeats across chunks, so name the chunk when the lane has several clips.
    pub fn chunk_id(mut self, id: impl Into<String>) -> Self {
        self.chunk_id = Some(id.into());
        self
    }
    pub fn mode(mut self, mode: RegenerateMode) -> Self {
        self.mode = Some(mode);
        self
    }
    /// Use this prompt for the new take.
    pub fn prompt(mut self, text: impl Into<String>) -> Self {
        self.prompt = Some(text.into());
        self
    }
    /// A tool set of this session whose tools the agent may use afterwards.
    pub fn client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }
    common_setters!();

    fn build(self) -> Result<(Catalyst, GenerateBuilder)> {
        V::identifier("track_id", &self.track_id)?;
        if let Some(c) = &self.chunk_id {
            V::identifier("chunk_id", c)?;
        }
        if let Some(p) = &self.prompt {
            V::prompt("prompt", p)?;
        }
        let session = self.c.sid(&self.common.session_id);
        let mut b = self.c.client.assets().regenerate(&session, &self.track_id);
        if let Some(c) = self.chunk_id {
            b = b.chunk_id(c);
        }
        if let Some(m) = self.mode {
            b = b.mode(m.name());
        }
        if let Some(p) = self.prompt {
            b = b.prompt(p);
        }
        if let Some(id) = self.client_id {
            b = b.client_id(self.c.tool_scope(Some(&id), Some(&session))?);
        }
        Ok((self.c, self.common.apply(b)))
    }
    pub async fn send(self) -> Result<Generation> {
        let (c, b) = self.build()?;
        Ok(c.wrap(b.send().await?))
    }
    pub async fn start(self) -> Result<Job> {
        self.build()?.1.start().await
    }
}

// ---------------------------------------------------------------------------------------------------------------- download
/// What to download. Built from a `&File`, a `&Generation` (its main file), a file id, or `(file_id, session_id)`.
#[derive(Clone, Debug, Default)]
pub struct Target {
    file_id: String,
    session_id: Option<String>,
    kind: Option<String>,
    format: Option<String>,
    missing: bool,
}

impl From<&File> for Target {
    fn from(f: &File) -> Self {
        Target {
            file_id: f.file_id.clone(),
            session_id: f.session_id.clone(),
            kind: Some(f.kind.clone()),
            format: f.format.clone(),
            missing: false,
        }
    }
}
impl From<&Generation> for Target {
    fn from(g: &Generation) -> Self {
        match g.file() {
            Some(f) => f.into(),
            None => Target {
                missing: true,
                ..Target::default()
            },
        }
    }
}
impl From<&str> for Target {
    fn from(id: &str) -> Self {
        Target {
            file_id: id.into(),
            ..Target::default()
        }
    }
}
impl From<String> for Target {
    fn from(id: String) -> Self {
        Target {
            file_id: id,
            ..Target::default()
        }
    }
}
impl From<(&str, &str)> for Target {
    fn from((id, session): (&str, &str)) -> Self {
        Target {
            file_id: id.into(),
            session_id: Some(session.into()),
            ..Target::default()
        }
    }
}

#[derive(Default, Clone)]
struct LinkParams {
    expires_in: Option<u64>,
    expiry_date: Option<String>,
    disposition: Option<String>,
}

/// A download (or just a link). Chain options, then `.send()` (write a file), `.bytes()` (in memory) or `.link()` (signed URL only).
pub struct DownloadRequest {
    c: Catalyst,
    target: Target,
    dest: Option<PathBuf>,
    format: Option<String>,
    session_id: Option<String>,
    overwrite: bool,
    link: LinkParams,
    on_progress: Option<Progress>,
}

impl DownloadRequest {
    fn new(c: Catalyst, target: Target) -> Self {
        DownloadRequest {
            c,
            target,
            dest: None,
            format: None,
            session_id: None,
            overwrite: true,
            link: LinkParams::default(),
            on_progress: None,
        }
    }
    /// Where to write: a file path (used exactly) or a folder (the name `<file_id>.<format>` is kept). Default: the current folder.
    pub fn to(mut self, dest: impl AsRef<Path>) -> Self {
        self.dest = Some(dest.as_ref().to_path_buf());
        self
    }
    /// `mp3` (default for audio), `wav`, `flac`, `ogg`, `mid` or `midi` (stems), `mp4` (video).
    pub fn format(mut self, f: impl Into<String>) -> Self {
        self.format = Some(f.into());
        self
    }
    /// Which session holds the file. Required for a plain file id the SDK has not returned.
    pub fn session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }
    /// `false` fails with an `AlreadyExists` I/O error instead of replacing an existing file. Default `true`.
    pub fn overwrite(mut self, yes: bool) -> Self {
        self.overwrite = yes;
        self
    }
    /// How long the signed link lives, in seconds: above 0, at most one year.
    pub fn expires_in(mut self, seconds: u64) -> Self {
        self.link.expires_in = Some(seconds);
        self
    }
    /// The link expires at this moment instead: ISO 8601 or epoch seconds.
    pub fn expiry_date(mut self, when: impl Into<String>) -> Self {
        self.link.expiry_date = Some(when.into());
        self
    }
    /// `attachment` (default) or `inline`.
    pub fn disposition(mut self, d: impl Into<String>) -> Self {
        self.link.disposition = Some(d.into());
        self
    }
    /// Called as data arrives with `(done_bytes, total_bytes)`; `total` is 0 when the server does not say.
    pub fn on_progress(mut self, f: impl Fn(u64, u64) + Send + Sync + 'static) -> Self {
        self.on_progress = Some(Arc::new(f));
        self
    }

    fn resolve(&self) -> Result<(String, String, String)> {
        if self.target.missing {
            return Err(V::bad("target", "this generation has no file to download."));
        }
        let t = &self.target;
        V::identifier("file_id", &t.file_id)?;
        if let Some(s) = &self.session_id {
            V::identifier("session_id", s)?;
        }
        let session = self
            .session_id
            .clone()
            .or_else(|| t.session_id.clone())
            .or_else(|| self.c.state.files.lock().unwrap().get(&t.file_id).cloned())
            .ok_or_else(|| {
                V::bad(
                    "session_id",
                    format!(
                        "is required to download {:?}: the API finds a file by its session. Call .session_id(..), or download the File a call returned (it already knows its session).",
                        t.file_id
                    ),
                )
            })?;
        let format = match &self.format {
            Some(f) => V::format(f)?,
            None if t.kind.as_deref() == Some("video") => V::format(t.format.as_deref().unwrap_or("mp4"))?,
            None => DEFAULT_FORMAT.to_string(),
        };
        V::link_options(self.link.expires_in, self.link.disposition.as_deref())?;
        Ok((session, t.file_id.clone(), format))
    }

    fn link_body(&self, session: &str, file_id: &str, format: &str) -> Value {
        let mut body = json!({"session_id": session, "file_id": file_id, "format": format});
        if let Some(e) = self.link.expires_in {
            body["expires_in"] = json!(e);
        }
        if let Some(d) = &self.link.expiry_date {
            body["expiry_date"] = json!(d);
        }
        if let Some(d) = &self.link.disposition {
            body["disposition"] = json!(d);
        }
        body
    }

    /// The signed link only. Anyone holding it can fetch the file until it expires, and it needs no key: treat it like a password.
    pub async fn link(self) -> Result<DownloadLink> {
        let (session, file_id, format) = self.resolve()?;
        self.c.files().link_raw(self.link_body(&session, &file_id, &format)).await
    }

    /// Download and return the path written.
    pub async fn send(self) -> Result<PathBuf> {
        let (session, file_id, format) = self.resolve()?;
        let name = format!("{file_id}.{format}");
        let path = match &self.dest {
            None => std::env::current_dir()?.join(&name),
            Some(d) => match tokio::fs::metadata(d).await {
                Ok(m) if m.is_dir() => d.join(&name),
                _ => d.clone(),
            },
        };
        if !self.overwrite && tokio::fs::metadata(&path).await.is_ok() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} already exists. Call .overwrite(true) to replace it.", path.display()),
            )));
        }
        let link = self.c.files().link_raw(self.link_body(&session, &file_id, &format)).await?;
        self.c.files().download_url(&link.url, path, self.on_progress).await
    }

    /// Download into memory.
    pub async fn bytes(self) -> Result<Bytes> {
        let (session, file_id, format) = self.resolve()?;
        let link = self.c.files().link_raw(self.link_body(&session, &file_id, &format)).await?;
        let mut spec = Spec::new(Method::GET, link.url).long();
        spec.auth = false; // the link's token is the credential
        self.c
            .client
            .send(&spec, false)
            .await?
            .bytes()
            .await
            .map_err(|e| Error::Connection(e.to_string()))
    }
}

/// `catalyst.download_all(&generation, "out/")`: the main file, then (by default) every stem.
pub struct DownloadAllRequest {
    c: Catalyst,
    generation: Generation,
    dest: PathBuf,
    stems: bool,
    format: Option<String>,
    stem_format: Option<String>,
    overwrite: bool,
    link: LinkParams,
    session_id: Option<String>,
    on_progress: Option<Progress>,
}

impl DownloadAllRequest {
    /// Download the stems too (default `true`).
    pub fn stems(mut self, yes: bool) -> Self {
        self.stems = yes;
        self
    }
    /// Format of the main file (default `mp3`).
    pub fn format(mut self, f: impl Into<String>) -> Self {
        self.format = Some(f.into());
        self
    }
    /// Format of each stem (default `mid`; use `mp3` or `wav` for rendered audio).
    pub fn stem_format(mut self, f: impl Into<String>) -> Self {
        self.stem_format = Some(f.into());
        self
    }
    pub fn overwrite(mut self, yes: bool) -> Self {
        self.overwrite = yes;
        self
    }
    pub fn session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }
    pub fn expires_in(mut self, seconds: u64) -> Self {
        self.link.expires_in = Some(seconds);
        self
    }
    pub fn expiry_date(mut self, when: impl Into<String>) -> Self {
        self.link.expiry_date = Some(when.into());
        self
    }
    pub fn disposition(mut self, d: impl Into<String>) -> Self {
        self.link.disposition = Some(d.into());
        self
    }
    pub fn on_progress(mut self, f: impl Fn(u64, u64) + Send + Sync + 'static) -> Self {
        self.on_progress = Some(Arc::new(f));
        self
    }
    /// Returns `(name, path)` pairs: `master` first, then each stem by instrument name.
    pub async fn send(self) -> Result<Vec<(String, PathBuf)>> {
        tokio::fs::create_dir_all(&self.dest).await?;
        let mut out = Vec::new();
        let one = |c: &Catalyst, f: &File, fmt: String, this: &DownloadAllRequest| {
            let mut r = c
                .download(f)
                .format(fmt.clone())
                .overwrite(this.overwrite)
                .to(this.dest.join(format!("{}.{fmt}", f.file_id)));
            r.link = this.link.clone();
            r.on_progress = this.on_progress.clone();
            if let Some(s) = &this.session_id {
                r = r.session_id(s.clone());
            }
            r
        };
        if let Some(main) = self.generation.file() {
            let fmt = match &self.format {
                Some(f) => V::format(f)?,
                None => DEFAULT_FORMAT.into(),
            };
            let name = if main.role.as_deref() == Some("master") {
                "master".to_string()
            } else {
                main.role.clone().unwrap_or_else(|| main.file_id.clone())
            };
            out.push((name, one(&self.c, main, fmt, &self).send().await?));
        }
        if self.stems {
            let sf = match &self.stem_format {
                Some(f) => V::format(f)?,
                None => "mid".into(),
            };
            for s in self.generation.stems() {
                out.push((
                    s.role.clone().unwrap_or_else(|| s.file_id.clone()),
                    one(&self.c, s, sf.clone(), &self).send().await?,
                ));
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------------------------- upload
/// `catalyst.upload("clip.mp4")`. `send()` returns the answer; `data["video_id"]` is what `chat().create(..).video_id(..)` takes.
pub struct UploadRequest {
    c: Catalyst,
    path: PathBuf,
    session_id: Option<String>,
    opts: UploadOptions,
}

impl UploadRequest {
    /// The session the video joins (default: the client's session).
    pub fn session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }
    /// Name stored with the video (default: the file's name).
    pub fn filename(mut self, n: impl Into<String>) -> Self {
        self.opts.filename = Some(n.into());
        self
    }
    /// Delete the video after this many days.
    pub fn auto_delete_days(mut self, days: u32) -> Self {
        self.opts.auto_delete_days = Some(days);
        self
    }
    /// `true`/`false` forces parts / one request; default: parts above ~90 MB.
    pub fn multipart(mut self, yes: bool) -> Self {
        self.opts.multipart = Some(yes);
        self
    }
    /// How many 16 MiB parts go up at once (default 3).
    pub fn concurrency(mut self, n: usize) -> Self {
        self.opts.concurrency = Some(n);
        self
    }
    pub fn on_progress(mut self, f: impl Fn(u64, u64) + Send + Sync + 'static) -> Self {
        self.opts.on_progress = Some(Arc::new(f));
        self
    }
    pub async fn send(self) -> Result<Envelope> {
        if let Some(s) = &self.session_id {
            V::identifier("session_id", s)?;
        }
        let session = self.c.sid(&self.session_id);
        self.c.uploads().create(&session, &self.path, self.opts).await
    }
}

// ---------------------------------------------------------------------------------------------------------------- Wave and Composer on their own
/// Only sound generation. (In Rust the names `Wave` and `Composer` belong to the lower-level API areas, so the standalone clients are
/// `WaveClient` and `ComposerClient`.)
#[derive(Clone, Debug)]
pub struct WaveClient {
    pub catalyst: Catalyst,
}

impl WaveClient {
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Ok(WaveClient {
            catalyst: Catalyst::new(api_key)?,
        })
    }
    pub fn from_env() -> Result<Self> {
        Ok(WaveClient {
            catalyst: Catalyst::from_env()?,
        })
    }
    /// Same as `catalyst.wave().generate(..)`.
    pub fn generate(&self, prompt: impl Into<String>) -> WaveRequest {
        self.catalyst.wave().generate(prompt)
    }
    /// Same as `catalyst.download(..)`.
    pub fn download(&self, target: impl Into<Target>) -> DownloadRequest {
        self.catalyst.download(target)
    }
    /// Same as `catalyst.upload(..)`.
    pub fn upload(&self, path: impl AsRef<Path>) -> UploadRequest {
        self.catalyst.upload(path)
    }
    pub fn session_id(&self) -> String {
        self.catalyst.default_session()
    }
}

/// Only music composition.
#[derive(Clone, Debug)]
pub struct ComposerClient {
    pub catalyst: Catalyst,
}

impl ComposerClient {
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Ok(ComposerClient {
            catalyst: Catalyst::new(api_key)?,
        })
    }
    pub fn from_env() -> Result<Self> {
        Ok(ComposerClient {
            catalyst: Catalyst::from_env()?,
        })
    }
    /// Same as `catalyst.composer().compose(..)`.
    pub fn compose(&self, prompt: impl Into<String>) -> ComposeRequest {
        self.catalyst.composer().compose(prompt)
    }
    /// Same as `catalyst.download(..)`.
    pub fn download(&self, target: impl Into<Target>) -> DownloadRequest {
        self.catalyst.download(target)
    }
    pub fn session_id(&self) -> String {
        self.catalyst.default_session()
    }
}

// ---------------------------------------------------------------------------------------------------------------- MCP
/// An AI tool that can be set up to use the Falcore MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpClient {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Vscode,
    Windsurf,
    Stdio,
}

impl McpClient {
    pub const ALL: [McpClient; 6] = [
        McpClient::ClaudeCode,
        McpClient::ClaudeDesktop,
        McpClient::Cursor,
        McpClient::Vscode,
        McpClient::Windsurf,
        McpClient::Stdio,
    ];
}

impl std::str::FromStr for McpClient {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "claude-code" => McpClient::ClaudeCode,
            "claude-desktop" => McpClient::ClaudeDesktop,
            "cursor" => McpClient::Cursor,
            "vscode" => McpClient::Vscode,
            "windsurf" => McpClient::Windsurf,
            "stdio" => McpClient::Stdio,
            other => {
                return Err(V::bad(
                    "client",
                    format!("unknown client {other:?}. Use one of: claude-code, claude-desktop, cursor, vscode, windsurf, stdio."),
                ))
            }
        })
    }
}

/// The Falcore MCP server, from code. (Named `CatalystMcp`, never plain `mcp`, so it cannot collide with an MCP library you use.)
pub struct CatalystMcp {
    key: String,
    url: String,
    http: reqwest::Client,
    timeout: Duration,
    id: Mutex<u64>,
    session: Mutex<Option<String>>,
}

impl std::fmt::Debug for CatalystMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CatalystMcp {{ url: {:?}, api_key: {:?} }}", self.url, crate::client::mask_key(&self.key))
    }
}

impl CatalystMcp {
    pub fn new(api_key: impl Into<String>) -> Self {
        CatalystMcp {
            key: api_key.into(),
            url: MCP_URL.into(),
            http: reqwest::Client::new(),
            timeout: Duration::from_secs(60),
            id: Mutex::new(0),
            session: Mutex::new(None),
        }
    }
    /// From `FALCORE_API_KEY`.
    pub fn from_env() -> Result<Self> {
        let key = std::env::var("FALCORE_API_KEY")
            .ok()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::Config("No API key. Set the FALCORE_API_KEY environment variable.".into()))?;
        Ok(Self::new(key))
    }
    /// A different endpoint (staging).
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }
    /// Per-call timeout (default 60 s).
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    /// Setup text for an AI tool. It refers to `$FALCORE_API_KEY` and never contains your key.
    pub fn config(client: McpClient) -> String {
        let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap_or_default();
        match client {
            McpClient::ClaudeCode => format!("claude mcp add --transport http falcore {MCP_URL} --header \"Authorization: Bearer $FALCORE_API_KEY\""),
            McpClient::ClaudeDesktop => {
                pretty(json!({"mcpServers": {"falcore": {"command": "npx", "args": ["-y", "@falcore/mcp"], "env": {"FALCORE_API_KEY": "<your key>"}}}}))
            }
            McpClient::Cursor => pretty(json!({"mcpServers": {"falcore": {"url": MCP_URL, "headers": {"Authorization": "Bearer ${env:FALCORE_API_KEY}"}}}})),
            McpClient::Vscode => pretty(json!({
                "servers": {"falcore": {"type": "http", "url": MCP_URL, "headers": {"Authorization": "Bearer ${input:falcore-key}"}}},
                "inputs": [{"id": "falcore-key", "type": "promptString", "description": "Falcore API key", "password": true}]
            })),
            McpClient::Windsurf => {
                pretty(json!({"mcpServers": {"falcore": {"serverUrl": MCP_URL, "headers": {"Authorization": "Bearer ${env:FALCORE_API_KEY}"}}}}))
            }
            McpClient::Stdio => "FALCORE_API_KEY=<your key> npx -y @falcore/mcp".into(),
        }
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let id = {
            let mut g = self.id.lock().unwrap();
            *g += 1;
            *g
        };
        let mut req = self
            .http
            .post(&self.url)
            .timeout(self.timeout)
            .bearer_auth(&self.key)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        if let Some(s) = self.session.lock().unwrap().clone() {
            req = req.header("Mcp-Session-Id", s);
        }
        let res = req
            .send()
            .await
            .map_err(|e| Error::Connection(format!("could not reach the Falcore MCP server: {e}")))?;
        if let Some(s) = res.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *self.session.lock().unwrap() = Some(s.to_string());
        }
        if !res.status().is_success() {
            return Err(Error::Connection(format!("the MCP server answered HTTP {}", res.status().as_u16())));
        }
        let is_sse = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.contains("text/event-stream"));
        let mut text = res.text().await.map_err(|e| Error::Connection(e.to_string()))?;
        if is_sse {
            text = text
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|l| l.trim_start().to_string())
                .next_back()
                .unwrap_or_else(|| "{}".into());
        }
        let msg: Value = serde_json::from_str(&text).map_err(|_| Error::Decode("the MCP server answered with a body that is not JSON".into()))?;
        if let Some(e) = msg.get("error") {
            return Err(Error::Config(e.get("message").and_then(Value::as_str).unwrap_or("MCP error").to_string()));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    /// The tools the server offers (`name`, `description`, `inputSchema`).
    pub async fn tools(&self) -> Result<Vec<Value>> {
        Ok(self
            .rpc("tools/list", json!({}))
            .await?
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
    /// Run one tool and return its MCP result (`content`, `isError`).
    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        self.rpc("tools/call", json!({"name": name, "arguments": arguments})).await
    }
}

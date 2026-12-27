//! High-level helpers: [`SoundDesign::score_video`] and [`ClientToolRunner`] (the loop that runs the agent's tool calls in your editor).

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::client::Falcore;
use crate::editor::EditorContext;
use crate::error::{Error, Result};
use crate::models::{Envelope, File, Frame, Status, ToolAnswer, ToolCall, ToolResult};
use crate::resources::UploadOptions;
use crate::tools::ToolCapabilities;

/// A plan edit: markdown in, markdown out.
pub type PlanEdit = Arc<dyn Fn(&str) -> String + Send + Sync>;
/// Called with a stage name (`uploading`, `planning`, `generating`, `downloading`).
pub type ProgressFn = Arc<dyn Fn(&str) + Send + Sync>;

/// What to do with a proposed plan.
#[derive(Clone)]
pub enum Approve {
    /// Proceed at once.
    Auto,
    /// Stop at the plan (nothing is generated).
    Never,
    /// Ask your code: it gets the plan markdown.
    With(Arc<dyn Fn(&str) -> Decision + Send + Sync>),
}

/// The answer of an [`Approve::With`] callback.
#[derive(Debug, Clone)]
pub enum Decision {
    Proceed,
    Decline,
    /// Use this edited plan, then proceed.
    Replace(String),
}

/// Options for [`SoundDesign::score_video`].
#[derive(Clone)]
pub struct ScoreOptions {
    pub prompt: String,
    pub session_id: Option<String>,
    pub approve: Approve,
    /// Edit the proposed plan before approval.
    pub edit: Option<PlanEdit>,
    /// Download every layer here when set.
    pub out_dir: Option<PathBuf>,
    pub timeout: Duration,
    pub on_progress: Option<ProgressFn>,
}

impl Default for ScoreOptions {
    fn default() -> Self {
        ScoreOptions {
            prompt: "Add sound design: ambience, foley and effects.".into(),
            session_id: None,
            approve: Approve::Auto,
            edit: None,
            out_dir: None,
            timeout: Duration::from_secs(1800),
            on_progress: None,
        }
    }
}

/// The result of [`SoundDesign::score_video`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ScoreResult {
    pub session_id: String,
    pub video_id: String,
    pub plan_markdown: Option<String>,
    pub files: Vec<File>,
    pub downloaded: Vec<PathBuf>,
    pub approved: bool,
    pub envelope: Envelope,
}

#[derive(Clone)]
pub struct SoundDesign {
    pub(crate) c: Falcore,
}

impl Falcore {
    pub fn sound_design(&self) -> SoundDesign {
        SoundDesign { c: self.clone() }
    }
}

impl SoundDesign {
    /// upload -> chat(video) -> plan -> optional edit -> approve -> PROCEED -> download every layer (when `out_dir` is set).
    pub async fn score_video(&self, path: impl AsRef<Path>, opts: ScoreOptions) -> Result<ScoreResult> {
        let say = |m: &str| {
            if let Some(f) = &opts.on_progress {
                f(m)
            }
        };
        let sid = opts
            .session_id
            .clone()
            .unwrap_or_else(|| format!("sd-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]));
        say("uploading");
        let up = self.c.uploads().create(&sid, path.as_ref(), UploadOptions::default()).await?;
        let video_id = up
            .data
            .get("video_id")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Decode("the upload answer has no video_id".into()))?
            .to_string();
        say("planning");
        let mut env = self
            .c
            .chat()
            .create(&sid, &opts.prompt)
            .video_id(&video_id)
            .start()
            .await?
            .wait(opts.timeout)
            .await?;
        let mut result = ScoreResult {
            session_id: sid.clone(),
            video_id,
            plan_markdown: env.plan_markdown().map(String::from),
            files: vec![],
            downloaded: vec![],
            approved: false,
            envelope: env.clone(),
        };
        if env.status == Status::NeedsInput {
            if let Some(mut plan) = result.plan_markdown.clone() {
                if let Some(edit) = &opts.edit {
                    let edited = edit(&plan);
                    if edited != plan {
                        env = self.c.chat().turn(&sid).plan_markdown(&edited).send().await?;
                        plan = env.plan_markdown().map(String::from).unwrap_or(edited);
                    }
                }
                let (go, replacement) = match &opts.approve {
                    Approve::Auto => (true, None),
                    Approve::Never => (false, None),
                    Approve::With(f) => match f(&plan) {
                        Decision::Proceed => (true, None),
                        Decision::Decline => (false, None),
                        Decision::Replace(p) => (true, Some(p)),
                    },
                };
                if let Some(r) = replacement.filter(|r| *r != plan) {
                    env = self.c.chat().turn(&sid).plan_markdown(&r).send().await?;
                    plan = env.plan_markdown().map(String::from).unwrap_or(r);
                }
                result.plan_markdown = Some(plan);
                if !go {
                    result.envelope = env;
                    return Ok(result);
                }
                say("generating");
                env = self.c.chat().create(&sid, "PROCEED").start().await?.wait(opts.timeout).await?;
                result.approved = true;
            }
        }
        result.files = env.files.clone();
        result.envelope = env;
        if let Some(dir) = &opts.out_dir {
            say("downloading");
            tokio::fs::create_dir_all(dir).await?;
            for (i, f) in result.files.iter().enumerate() {
                let name = format!(
                    "{:02}-{}-{}.{}",
                    i + 1,
                    f.role.as_deref().unwrap_or(&f.kind),
                    f.file_id,
                    f.format.as_deref().unwrap_or("wav")
                );
                result.downloaded.push(self.c.files().download(&sid, &f.file_id, dir.join(name), None).await?);
            }
        }
        Ok(result)
    }
}

// ------------------------------------------------------------------------------------------- tool runner
type ToolFuture = Pin<Box<dyn Future<Output = ToolResult> + Send>>;
type ToolFn = Arc<dyn Fn(ToolCall, ToolContext) -> ToolFuture + Send + Sync>;

/// What a tool handler can use besides its [`ToolCall`]: the session, and downloads of the files the call names.
///
/// `tool_call.files` lists ids and metadata, never a URL. [`ToolContext::download`] gets a short-lived link (`POST /v1/download`) and fetches the
/// file, so the handler has the audio on disk before it places it.
#[derive(Clone)]
pub struct ToolContext {
    client: Falcore,
    session_id: String,
}

impl ToolContext {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn falcore(&self) -> &Falcore {
        &self.client
    }
    /// Download one file of the call into `dest` (written atomically) and return the path.
    pub async fn download(&self, file: &File, dest: impl AsRef<Path>) -> Result<PathBuf> {
        self.client.files().download(&self.session_id, &file.file_id, dest, None).await
    }
    /// Download every file of the call into `dir` as `<file_id>.<format>` (wav when the format is unknown); returns `file_id -> path`.
    pub async fn download_all(&self, call: &ToolCall, dir: impl AsRef<Path>) -> Result<HashMap<String, PathBuf>> {
        let dir = dir.as_ref();
        tokio::fs::create_dir_all(dir).await?;
        let mut out = HashMap::new();
        for f in &call.files {
            let path = dir.join(format!("{}.{}", f.file_id, f.format.as_deref().unwrap_or("wav")));
            out.insert(f.file_id.clone(), self.download(f, path).await?);
        }
        Ok(out)
    }
}

/// Run the agent's calls to tools in YOUR editor or plugin: register definitions, then [`ClientToolRunner::run`] answers each `tool_call` with
/// a result, turn after turn, until the agent is done. A handler that returns `Err(text)` (or a tool nobody registered) is reported to the agent
/// as a failed result; it decides what to do.
///
/// **Several calls per turn.** Register with [`ClientToolRunner::multi_call`] (or [`ClientToolRunner::capabilities`]) and the agent may send a
/// batch of `tool_call`s in one turn. The runner runs them in `sequence` order, answers every call exactly once in one `client_tool_results`
/// array, and answers a call whose `depends_on` call failed with `success: false, error: "skipped: dependency failed"` without running it. A
/// single call is answered with `client_tool_result`, exactly as before. With [`ClientToolRunner::answer_each`] the answers go back one request
/// at a time (a partial resume: the turn stays `needs_input` until the last id is answered).
pub struct ClientToolRunner {
    client: Falcore,
    pub client_id: String,
    handlers: HashMap<String, ToolFn>,
    defs: Vec<Value>,
    editor_context: Option<Arc<dyn Fn() -> Value + Send + Sync>>,
    max_turns: usize,
    capabilities: Option<ToolCapabilities>,
    answer_each: bool,
    validate_arguments: bool,
    tool_timeout: Option<Duration>,
    turn_timeout: Option<Duration>,
    turn_retries: Option<u32>,
    /// Set by `Catalyst::tool_runner`: the tools then belong to the session each run uses.
    scope: Option<crate::catalyst::Catalyst>,
    registered: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl crate::catalyst::Catalyst {
    /// Like `Falcore::tool_runner`, but the tools are registered for the session a run belongs to (once per session).
    pub fn tool_runner(&self, client_id: &str) -> ClientToolRunner {
        let mut r = self.falcore().tool_runner(client_id);
        r.scope = Some(self.clone());
        r
    }
}

impl Falcore {
    pub fn tool_runner(&self, client_id: &str) -> ClientToolRunner {
        ClientToolRunner {
            client: self.clone(),
            client_id: client_id.into(),
            handlers: HashMap::new(),
            defs: vec![],
            editor_context: None,
            max_turns: 25,
            capabilities: None,
            answer_each: false,
            validate_arguments: false,
            tool_timeout: None,
            turn_timeout: None,
            turn_retries: None,
            scope: None,
            registered: Default::default(),
        }
    }
}

/// Where [`ClientToolRunner::run`] gets a video when the agent asks for one.
pub type VideoProvider = Arc<dyn Fn() -> PathBuf + Send + Sync>;

impl ClientToolRunner {
    fn add(&mut self, name: &str, description: &str, schema: Value, f: ToolFn) {
        self.handlers.insert(name.into(), f);
        self.defs.retain(|d| d["name"] != name);
        self.defs.push(json!({"name": name, "description": description, "input_schema": schema}));
    }
    /// Register a synchronous tool.
    pub fn tool(
        mut self,
        name: &str,
        description: &str,
        input_schema: Value,
        handler: impl Fn(ToolCall) -> std::result::Result<Value, String> + Send + Sync + 'static,
    ) -> Self {
        let h = Arc::new(handler);
        self.add(
            name,
            description,
            input_schema,
            Arc::new(move |c, _| {
                let h = h.clone();
                Box::pin(async move { outcome(h(c)) })
            }),
        );
        self
    }
    /// Register an async tool.
    pub fn tool_async<F, Fut>(mut self, name: &str, description: &str, input_schema: Value, handler: F) -> Self
    where
        F: Fn(ToolCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Value, String>> + Send + 'static,
    {
        self.add(
            name,
            description,
            input_schema,
            Arc::new(move |c, _| {
                let f = handler(c);
                Box::pin(async move { outcome(f.await) })
            }),
        );
        self
    }
    /// Register an async tool that needs the [`ToolContext`] (to download the call's files) or that answers with a full [`ToolResult`]
    /// (for example `success: false` plus data). This is the general form; [`ClientToolRunner::tool`] and [`ClientToolRunner::tool_async`]
    /// are shortcuts.
    pub fn tool_full<F, Fut>(mut self, name: &str, description: &str, input_schema: Value, handler: F) -> Self
    where
        F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        self.add(name, description, input_schema, Arc::new(move |c, ctx| Box::pin(handler(c, ctx))));
        self
    }
    /// Register the handler of one of the eleven editor-protocol tools ([`crate::editor`]) under the protocol's own definition, so the agent sees
    /// exactly the schema Catalyst documents. A name outside the protocol is registered with an open object schema.
    pub fn editor_tool<F, Fut>(self, name: &str, handler: F) -> Self
    where
        F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        let def = crate::editor::tool(name);
        let description = def.as_ref().and_then(|d| d["description"].as_str()).unwrap_or("").to_string();
        let schema = def.as_ref().map(|d| d["input_schema"].clone()).unwrap_or_else(|| json!({"type": "object"}));
        self.tool_full(name, &description, schema, handler)
    }
    pub fn editor_context(mut self, f: impl Fn() -> Value + Send + Sync + 'static) -> Self {
        self.editor_context = Some(Arc::new(f));
        self
    }
    /// The typed form of [`ClientToolRunner::editor_context`]: called before every turn, so the agent always sees the editor as it is now
    /// (selection, playhead, frame rate, sample rate, where the video sits).
    pub fn editor_state(self, f: impl Fn() -> EditorContext + Send + Sync + 'static) -> Self {
        self.editor_context(move || f().to_value())
    }
    pub fn max_turns(mut self, n: usize) -> Self {
        self.max_turns = n;
        self
    }
    /// Register with these capabilities (stored with the tool set). See [`ToolCapabilities`].
    pub fn capabilities(mut self, caps: ToolCapabilities) -> Self {
        self.capabilities = Some(caps);
        self
    }
    /// Ask for up to `max_calls` tool calls per turn (1 to 64). Shortcut for `capabilities(ToolCapabilities::multi_call(max_calls))`.
    pub fn multi_call(self, max_calls: u32) -> Self {
        self.capabilities(ToolCapabilities::multi_call(max_calls))
    }
    /// Answer a batch one call at a time (one request per call) instead of all at once. The turn stays `needs_input`, and the runner carries
    /// on with the remaining calls, until the last one is answered. Each answer counts as a turn for [`ClientToolRunner::max_turns`].
    pub fn answer_each(mut self, yes: bool) -> Self {
        self.answer_each = yes;
        self
    }
    /// Check each call's arguments against the tool's `input_schema` before running the handler; a mismatch is answered `success: false`
    /// with the reasons, and the editor is never touched. Off by default.
    pub fn validate_arguments(mut self, yes: bool) -> Self {
        self.validate_arguments = yes;
        self
    }
    /// The longest a handler may run; past it the call is answered `success: false` ("timed out"). Default: no limit.
    pub fn tool_timeout(mut self, d: Duration) -> Self {
        self.tool_timeout = Some(d);
        self
    }
    /// Timeout of each chat turn (default: the client's, 10 minutes for generation).
    pub fn turn_timeout(mut self, d: Duration) -> Self {
        self.turn_timeout = Some(d);
        self
    }
    /// How many times a chat turn may be retried on a transient failure (default: the client's). A retry reuses the turn's idempotency key.
    pub fn turn_retries(mut self, n: u32) -> Self {
        self.turn_retries = Some(n);
        self
    }
    pub fn definitions(&self) -> &[Value] {
        &self.defs
    }
    /// Tell the agent which tools exist (`replace` makes this the whole set), with the capabilities if any. From `Catalyst::tool_runner` the
    /// tools are registered for the client's current session; use [`ClientToolRunner::register_for`] to name another.
    pub async fn register(&self) -> Result<Envelope> {
        if let Some(catalyst) = &self.scope {
            return self.register_for(&catalyst.default_session()).await;
        }
        self.client
            .tools()
            .register_with(&self.client_id, self.defs.clone(), "replace", self.capabilities.as_ref())
            .await
    }
    /// Register for one session (a `Catalyst` runner only): the tool set is `<client_id>:<session_id>`.
    pub async fn register_for(&self, session_id: &str) -> Result<Envelope> {
        if self.scope.is_none() {
            return Err(Error::InvalidParameter("register_for needs a runner made with Catalyst::tool_runner".into()));
        }
        let wire = crate::tools::scope_id(&self.client_id, session_id)?;
        self.client
            .tools()
            .register_with(&wire, self.defs.clone(), "replace", self.capabilities.as_ref())
            .await
    }

    /// Run one call: unknown tool, dependency, argument check, then the handler (with the timeout).
    async fn execute(&self, call: ToolCall, ctx: &ToolContext, failed: &mut HashSet<u32>) -> ToolAnswer {
        let id = call.tool_call_id.clone();
        let seq = call.sequence;
        let result = if call.depends_on.is_some_and(|d| failed.contains(&d)) {
            ToolResult::skipped()
        } else {
            match self.handlers.get(&call.tool_name) {
                None => ToolResult::failed(format!("No handler registered for tool {:?}.", call.tool_name)),
                Some(h) => {
                    let problems = if self.validate_arguments {
                        let schema = self.defs.iter().find(|d| d["name"] == call.tool_name.as_str()).map(|d| &d["input_schema"]);
                        schema.map(|s| crate::schema::validate_arguments(s, &call.arguments)).unwrap_or_default()
                    } else {
                        vec![]
                    };
                    if !problems.is_empty() {
                        ToolResult::failed(format!(
                            "invalid arguments: {}",
                            problems.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
                        ))
                    } else {
                        let fut = h(call, ctx.clone());
                        match self.tool_timeout {
                            Some(limit) => tokio::time::timeout(limit, fut)
                                .await
                                .unwrap_or_else(|_| ToolResult::failed(format!("timed out after {} s", limit.as_secs_f64()))),
                            None => fut.await,
                        }
                    }
                }
            }
        };
        if !result.success {
            if let Some(s) = seq {
                failed.insert(s); // a skipped call counts as failed too, so a chain of dependents is skipped
            }
        }
        ToolAnswer { tool_call_id: id, result }
    }

    pub async fn run(
        &self,
        session_id: &str,
        message: Option<&str>,
        video_id: Option<&str>,
        on_frame: Option<&(dyn Fn(&Frame) + Send + Sync)>,
        upload_video: Option<VideoProvider>,
    ) -> Result<Envelope> {
        let mut pending: Vec<ToolAnswer> = vec![];
        let mut batched = false; // answer with `client_tool_results` (an array) rather than `client_tool_result`
        let mut queue: VecDeque<ToolCall> = VecDeque::new(); // calls of the current batch not yet run
        let mut failed: HashSet<u32> = HashSet::new(); // `sequence` of the batch's calls that failed or were skipped
        let mut video = video_id.map(String::from);
        let wire_client = match &self.scope {
            Some(_) => crate::tools::scope_id(&self.client_id, session_id)?,
            None => self.client_id.clone(),
        };
        if self.scope.is_some() && !self.registered.lock().unwrap().contains(session_id) {
            self.register_for(session_id).await?;
            self.registered.lock().unwrap().insert(session_id.to_string());
        }
        let ctx = ToolContext {
            client: self.client.clone(),
            session_id: session_id.to_string(),
        };
        for _ in 0..self.max_turns {
            let mut b = match (pending.is_empty(), message) {
                (true, Some(m)) => self.client.chat().create(session_id, m),
                _ => self.client.chat().turn(session_id),
            };
            b = b.client_id(&wire_client);
            if let Some(v) = &video {
                b = b.video_id(v);
            }
            if let Some(ctx) = &self.editor_context {
                b = b.editor_context(ctx());
            }
            if let Some(t) = self.turn_timeout {
                b = b.timeout(t);
            }
            if let Some(n) = self.turn_retries {
                b = b.max_retries(n);
            }
            if batched && !pending.is_empty() {
                b = b.client_tool_results(&pending);
            } else if let Some(a) = pending.first() {
                b = b.client_tool_result(a.tool_call_id.as_deref(), serde_json::to_value(&a.result).unwrap_or(Value::Null));
            }
            let mut stream = b.stream().await?;
            let mut calls: Vec<ToolCall> = vec![];
            let mut needs_video = false;
            while let Some(f) = stream.next().await {
                let f = f?;
                if let Some(cb) = on_frame {
                    cb(&f);
                }
                match f.event.as_str() {
                    "tool_call" => calls.push(serde_json::from_value(f.data.clone()).map_err(|e| Error::Decode(e.to_string()))?),
                    "needs_video" => needs_video = true,
                    _ => {}
                }
            }
            if needs_video && calls.is_empty() {
                let provider = upload_video
                    .as_ref()
                    .ok_or_else(|| Error::InvalidParameter("the agent needs a video; pass an upload_video provider".into()))?;
                let up = self.client.uploads().create(session_id, provider(), UploadOptions::default()).await?;
                video = up.data.get("video_id").and_then(Value::as_str).map(String::from);
                pending.clear();
                queue.clear();
                continue;
            }
            if !calls.is_empty() {
                calls.sort_by_key(|c| c.sequence.unwrap_or(0)); // run in `sequence` order whatever order the frames came in
                batched = calls.len() > 1 || calls.iter().any(|c| c.total.unwrap_or(1) > 1);
                failed.clear();
                queue = calls.into();
            } else {
                let env = stream.get_final().await?;
                // A partial resume: the server keeps the batch open and does not send its calls again, so carry on with the rest.
                if queue.is_empty() || env.status != Status::NeedsInput {
                    return Ok(env);
                }
            }
            let take = if self.answer_each { 1 } else { queue.len() };
            pending = Vec::with_capacity(take);
            for _ in 0..take {
                let Some(call) = queue.pop_front() else { break };
                pending.push(self.execute(call, &ctx, &mut failed).await);
            }
        }
        Err(Error::InvalidParameter(format!(
            "the agent was still asking for tools after {} turns",
            self.max_turns
        )))
    }
}

/// A handler's `Ok(value)` or `Err(text)` as the result the agent reads.
fn outcome(r: std::result::Result<Value, String>) -> ToolResult {
    match r {
        Ok(v) => ToolResult::ok(v),
        Err(e) => ToolResult::failed(e),
    }
}

//! Client tools: what your editor or plugin can run for the agent.
//!
//! ```no_run
//! # async fn run() -> falcore::Result<()> {
//! use falcore::{Catalyst, Param, Tool};
//!
//! let catalyst = Catalyst::from_env()?;
//! let place_clip = Tool::new("place_clip", "Place a clip on the timeline")
//!     .param(Param::string("file_id").description("The file to place").required())
//!     .param(Param::number("start").description("Start time in seconds").required());
//!
//! catalyst.tools().register(&[place_clip]).send().await?;     // for catalyst's current session
//! let tools = catalyst.tools().list().send().await?;           // what the session has registered
//! # let _ = tools; Ok(()) }
//! ```
//!
//! A [`Tool`] becomes the JSON the API expects (`{name, description, input_schema}`) only when it is sent. The raw call
//! (`catalyst.falcore().tools().register(client_id, defs, mode)`) is unchanged and is not tied to a session.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::catalyst::Catalyst;
use crate::client::Spec;
use crate::error::{ApiError, Error, ErrorKind, Result};
use crate::validate as V;

/// The tool-set name used when you do not give one.
pub const DEFAULT_CLIENT_ID: &str = "sdk";
const MAX_ID: usize = 160;

/// The `client_id` that goes on the wire for tools that belong to one session: `<client_id>:<session_id>`.
///
/// The API keeps tools per account and `client_id`. Putting the session into that identifier is how one session's tools stay apart from
/// another's without the server having to know about sessions. The SDK does it for every call; it shows in [`RegisteredTool::client_id`]
/// and is what you would send yourself when calling the HTTP API directly.
pub fn scope_id(client_id: &str, session_id: &str) -> Result<String> {
    V::identifier("client_id", client_id)?;
    V::identifier("session_id", session_id)?;
    let wire = format!("{client_id}:{session_id}");
    if wire.len() > MAX_ID {
        return Err(V::bad(
            "client_id",
            format!("plus the session id must fit in {MAX_ID} characters, got {}.", wire.len()),
        ));
    }
    Ok(wire)
}

/// The JSON type of a tool argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamType {
    String,
    Number,
    Integer,
    Boolean,
    Array,
    Object,
}

impl ParamType {
    fn name(self) -> &'static str {
        match self {
            ParamType::String => "string",
            ParamType::Number => "number",
            ParamType::Integer => "integer",
            ParamType::Boolean => "boolean",
            ParamType::Array => "array",
            ParamType::Object => "object",
        }
    }
}

/// One argument of a tool.
#[derive(Debug, Clone)]
pub struct Param {
    name: String,
    ty: ParamType,
    description: String,
    required: bool,
    one_of: Option<Vec<Value>>,
    items: Option<ParamType>,
    default: Option<Value>,
}

impl Param {
    pub fn new(name: impl Into<String>, ty: ParamType) -> Self {
        Param {
            name: name.into(),
            ty,
            description: String::new(),
            required: false,
            one_of: None,
            items: None,
            default: None,
        }
    }
    pub fn string(name: impl Into<String>) -> Self {
        Self::new(name, ParamType::String)
    }
    pub fn number(name: impl Into<String>) -> Self {
        Self::new(name, ParamType::Number)
    }
    pub fn integer(name: impl Into<String>) -> Self {
        Self::new(name, ParamType::Integer)
    }
    pub fn boolean(name: impl Into<String>) -> Self {
        Self::new(name, ParamType::Boolean)
    }
    pub fn object(name: impl Into<String>) -> Self {
        Self::new(name, ParamType::Object)
    }
    /// An array whose elements are all of type `items`.
    pub fn array(name: impl Into<String>, items: ParamType) -> Self {
        let mut p = Self::new(name, ParamType::Array);
        p.items = Some(items);
        p
    }
    /// Tells the agent what the argument is.
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.description = text.into();
        self
    }
    /// The agent must always give it.
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
    /// Restrict the value to this list.
    pub fn one_of(mut self, values: Vec<Value>) -> Self {
        self.one_of = Some(values);
        self
    }
    /// Documentation for the agent; the API does not fill it in.
    pub fn default_value(mut self, v: Value) -> Self {
        self.default = Some(v);
        self
    }

    fn schema(&self) -> Result<Value> {
        if self.name.trim().is_empty() {
            return Err(V::bad("params", "every parameter needs a non-empty name."));
        }
        let mut out = Map::new();
        out.insert("type".into(), json!(self.ty.name()));
        if !self.description.is_empty() {
            out.insert("description".into(), json!(self.description));
        }
        if let Some(values) = &self.one_of {
            out.insert("enum".into(), json!(values));
        }
        if let Some(items) = self.items {
            if self.ty != ParamType::Array {
                return Err(V::bad(&format!("params.{}.items", self.name), "is only meaningful for type 'array'."));
            }
            out.insert("items".into(), json!({"type": items.name()}));
        }
        if let Some(d) = &self.default {
            out.insert("default".into(), d.clone());
        }
        Ok(Value::Object(out))
    }
}

/// A tool the agent can ask your editor or plugin to run. `description` tells the agent when to use it: write it for the agent.
#[derive(Debug, Clone)]
pub struct Tool {
    name: String,
    description: String,
    params: Vec<Param>,
    input_schema: Option<Value>,
}

impl Tool {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Tool {
            name: name.into(),
            description: description.into(),
            params: vec![],
            input_schema: None,
        }
    }
    /// Add an argument.
    pub fn param(mut self, p: Param) -> Self {
        self.params.push(p);
        self
    }
    /// A ready-made JSON Schema instead of `.param(..)`. Not both.
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input_schema = Some(schema);
        self
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// A tool from a ready-made `{name, description, input_schema}` definition (for example one from [`crate::editor::tools`]).
    pub fn from_definition(def: &Value) -> Result<Self> {
        let name = def
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| V::bad("name", "a tool definition needs a string name."))?;
        let description = def.get("description").and_then(Value::as_str).unwrap_or("");
        let schema = def.get("input_schema").cloned().unwrap_or_else(|| json!({"type": "object"}));
        Ok(Tool::new(name, description).input_schema(schema))
    }
    /// The JSON the API takes: `{"name", "description", "input_schema"}`.
    pub fn to_definition(&self) -> Result<Value> {
        if self.name.trim().is_empty() {
            return Err(V::bad("name", "a tool needs a non-empty name."));
        }
        let schema = match &self.input_schema {
            Some(_) if !self.params.is_empty() => return Err(V::bad("params", "give either params or input_schema, not both.")),
            Some(s) => s.clone(),
            None => {
                let mut seen = std::collections::HashSet::new();
                for p in &self.params {
                    if !seen.insert(p.name.as_str()) {
                        return Err(V::bad("params", format!("parameter names must be unique, {:?} is repeated.", p.name)));
                    }
                }
                let mut props = Map::new();
                for p in &self.params {
                    props.insert(p.name.clone(), p.schema()?);
                }
                let mut schema = json!({"type": "object", "properties": Value::Object(props)});
                let required: Vec<&str> = self.params.iter().filter(|p| p.required).map(|p| p.name.as_str()).collect();
                if !required.is_empty() {
                    schema["required"] = json!(required);
                }
                schema
            }
        };
        Ok(json!({"name": self.name, "description": self.description, "input_schema": schema}))
    }
}

/// What a client can do beyond one tool call per turn, sent with a registration.
///
/// `multi_call` asks to be given several tool calls in one turn (it takes effect only where the server runs with `CLIENT_TOOL_MULTI_CALL=true`;
/// everywhere else the client keeps exactly one call per turn). `max_calls` is the most calls the client will run from one turn, 1 to 64.
///
/// ```
/// let caps = falcore::ToolCapabilities::multi_call(16);
/// assert_eq!(serde_json::to_value(caps).unwrap(), serde_json::json!({"multi_call": true, "max_calls": 16}));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCapabilities {
    #[serde(default)]
    pub multi_call: bool,
    #[serde(default = "default_max_calls")]
    pub max_calls: u32,
}

fn default_max_calls() -> u32 {
    ToolCapabilities::DEFAULT_MAX_CALLS
}

impl Default for ToolCapabilities {
    fn default() -> Self {
        ToolCapabilities {
            multi_call: false,
            max_calls: Self::DEFAULT_MAX_CALLS,
        }
    }
}

impl ToolCapabilities {
    /// The server's default for `max_calls`.
    pub const DEFAULT_MAX_CALLS: u32 = 16;
    /// The most calls one turn may carry (the server's hard limit).
    pub const MAX_CALLS_LIMIT: u32 = 64;

    /// A client that takes up to `max_calls` calls per turn.
    pub fn multi_call(max_calls: u32) -> Self {
        ToolCapabilities { multi_call: true, max_calls }
    }
    /// Checked before sending: `max_calls` must be 1 to 64.
    pub fn validate(&self) -> Result<()> {
        if self.max_calls == 0 || self.max_calls > Self::MAX_CALLS_LIMIT {
            return Err(V::bad(
                "capabilities.max_calls",
                format!("must be 1 to {}, got {}.", Self::MAX_CALLS_LIMIT, self.max_calls),
            ));
        }
        Ok(())
    }
}

/// What `register` does with the tools you pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    /// Add or update the tools you pass; leave the others alone.
    Upsert,
    /// Make the tools you pass the whole set.
    Replace,
    /// Remove the named tools.
    Delete,
}

impl ToolMode {
    fn name(self) -> &'static str {
        match self {
            ToolMode::Upsert => "upsert",
            ToolMode::Replace => "replace",
            ToolMode::Delete => "delete",
        }
    }
}

/// One registered tool, as [`ListTools::send`] returns it. `client_id` is its tool set (`<client>:<session>` for the SDK's).
#[derive(Debug, Clone, Deserialize)]
pub struct RegisteredTool {
    pub client_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default)]
    pub updated_at: i64,
}

/// The answer to a registration.
#[derive(Debug, Clone, Default)]
pub struct ToolRegistration {
    /// Names the API accepted.
    pub accepted: Vec<String>,
    /// Tools it refused, each `{name, reason}`.
    pub rejected: Vec<Value>,
    /// The tool set the SDK registered into.
    pub client_id: String,
}

impl ToolRegistration {
    pub fn ok(&self) -> bool {
        self.rejected.is_empty()
    }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn registration(body: &Value, scope: &str, strict: bool) -> Result<ToolRegistration> {
    let data = body.get("data").filter(|d| d.is_object());
    let pick = |k: &str| data.and_then(|d| d.get(k)).or_else(|| body.get(k));
    let out = ToolRegistration {
        accepted: strings(pick("accepted")),
        rejected: pick("rejected")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|r| r.is_object()).cloned().collect())
            .unwrap_or_default(),
        client_id: scope.to_string(),
    };
    if strict && !out.ok() {
        let why: Vec<String> = out
            .rejected
            .iter()
            .map(|r| format!("{}: {}", r["name"].as_str().unwrap_or("?"), r["reason"].as_str().unwrap_or("refused")))
            .collect();
        return Err(Error::Api(Box::new(ApiError {
            kind: ErrorKind::InvalidRequest,
            status: Some(422),
            code: Some("TOOL_REJECTED".into()),
            message: format!("The API refused {} tool(s): {}", out.rejected.len(), why.join("; ")),
            retryable: false,
            request_id: None,
            details: Some(Value::Array(out.rejected.clone())),
            retry_after: None,
        })));
    }
    Ok(out)
}

async fn read_json(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| Error::Connection(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| Error::Decode(format!("the server answered {status} with a body that is not JSON ({e})")))
}

/// `catalyst.tools()`. Tools belong to a session (and a tool-set name, `client_id`).
#[derive(Clone)]
pub struct CatalystTools {
    pub(crate) c: Catalyst,
}

impl CatalystTools {
    /// The `client_id` sent to the API for this tool set.
    pub fn scope_id(&self, client_id: Option<&str>, session_id: Option<&str>) -> Result<String> {
        self.c.tool_scope(client_id, session_id)
    }
    /// Register tools for a session. Defaults: the client's own session and `client_id`; mode [`ToolMode::Upsert`]; a refused tool is an error.
    pub fn register(&self, tools: &[Tool]) -> RegisterTools {
        RegisterTools {
            c: self.c.clone(),
            tools: tools.to_vec(),
            names: vec![],
            client_id: None,
            session_id: None,
            mode: ToolMode::Upsert,
            strict: true,
            capabilities: None,
        }
    }
    /// The tools registered for this session (or for `.client_id(..)` / `.session_id(..)`); `.all()` lists every tool the account has.
    pub fn list(&self) -> ListTools {
        ListTools {
            c: self.c.clone(),
            client_id: None,
            session_id: None,
            all: false,
        }
    }
    /// Remove tools by name from a session's set.
    pub fn delete(&self, names: &[&str]) -> RegisterTools {
        RegisterTools {
            c: self.c.clone(),
            tools: vec![],
            names: names.iter().map(|n| n.to_string()).collect(),
            client_id: None,
            session_id: None,
            mode: ToolMode::Delete,
            strict: true,
            capabilities: None,
        }
    }
}

pub struct RegisterTools {
    c: Catalyst,
    tools: Vec<Tool>,
    names: Vec<String>,
    client_id: Option<String>,
    session_id: Option<String>,
    mode: ToolMode,
    strict: bool,
    capabilities: Option<ToolCapabilities>,
}

impl RegisterTools {
    /// Ask for several tool calls per turn (and say how many the client will run): see [`ToolCapabilities`]. Stored with the tool set.
    pub fn capabilities(mut self, caps: ToolCapabilities) -> Self {
        self.capabilities = Some(caps);
        self
    }
    /// A named tool set (default: the client's `client_id`, `sdk`).
    pub fn client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }
    /// The session the tools belong to (default: the client's own).
    pub fn session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }
    pub fn mode(mut self, mode: ToolMode) -> Self {
        self.mode = mode;
        self
    }
    /// Do not fail when the API refuses a tool; read [`ToolRegistration::rejected`] instead.
    pub fn lenient(mut self) -> Self {
        self.strict = false;
        self
    }
    pub async fn send(self) -> Result<ToolRegistration> {
        let scope = self.c.tool_scope(self.client_id.as_deref(), self.session_id.as_deref())?;
        let defs = if self.mode == ToolMode::Delete {
            self.names.iter().map(|n| json!({"name": n})).collect::<Vec<_>>()
        } else {
            let defs = self.tools.iter().map(Tool::to_definition).collect::<Result<Vec<_>>>()?;
            let mut names: Vec<&str> = self.tools.iter().map(Tool::name).collect();
            names.sort_unstable();
            if let Some(dup) = names.windows(2).find(|w| w[0] == w[1]) {
                return Err(V::bad("tools", format!("tool names must be unique in one call, {:?} is repeated.", dup[0])));
            }
            defs
        };
        let mut payload = json!({"client_id": scope, "tools": defs, "mode": self.mode.name()});
        if let Some(caps) = &self.capabilities {
            caps.validate()?;
            payload["capabilities"] = json!(caps);
        }
        let spec = Spec::new(Method::POST, "/tools").json(payload).retry();
        let body = read_json(self.c.falcore().send(&spec, false).await?).await?;
        registration(&body, &scope, self.strict)
    }
}

pub struct ListTools {
    c: Catalyst,
    client_id: Option<String>,
    session_id: Option<String>,
    all: bool,
}

impl ListTools {
    pub fn client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }
    pub fn session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }
    /// Every tool the account has registered, across all sessions and clients.
    pub fn all(mut self) -> Self {
        self.all = true;
        self
    }
    pub async fn send(self) -> Result<Vec<RegisteredTool>> {
        let scope = if self.all {
            None
        } else {
            Some(self.c.tool_scope(self.client_id.as_deref(), self.session_id.as_deref())?)
        };
        let spec = Spec::new(Method::GET, "/tools").query("client_id", scope);
        let body = match self.c.falcore().send(&spec, false).await {
            Ok(resp) => read_json(resp).await?,
            Err(Error::Api(e)) if matches!(e.status, Some(404) | Some(405)) => {
                return Err(Error::InvalidParameter(format!(
                    "This server cannot list registered tools (GET /v1/tools answered {}). Listing needs a gateway that keeps a copy of registrations; register again through a current gateway first.",
                    e.status.unwrap_or(0)
                )))
            }
            Err(e) => return Err(e),
        };
        let tools = body.get("data").and_then(|d| d.get("tools")).cloned().unwrap_or_else(|| json!([]));
        serde_json::from_value(tools).map_err(|e| Error::Decode(e.to_string()))
    }
}

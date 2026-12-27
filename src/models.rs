//! Response models. Unknown fields are ignored on read; `extra` keeps them where it matters.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Status {
    Queued,
    Running,
    NeedsInput,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    pub fn is_active(self) -> bool {
        matches!(self, Status::Queued | Status::Running)
    }
}

/// A file the API produced. Download it with [`crate::Falcore::files`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct File {
    pub file_id: String,
    #[serde(default)]
    pub kind: String,
    pub role: Option<String>,
    pub format: Option<String>,
    pub duration: Option<f64>,
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub plumes: i64,
    pub expires_at: Option<String>,
    /// Filled in by the SDK, so `catalyst.download(&file)` needs no session id.
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Usage {
    #[serde(default)]
    pub plumes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    pub details: Option<Value>,
}

/// Every non-stream answer. `data` is route specific.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Envelope {
    #[serde(default = "yes")]
    pub success: bool,
    #[serde(default)]
    pub request_id: String,
    pub service: Option<String>,
    pub session_id: Option<String>,
    #[serde(default = "completed")]
    pub status: Status,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub files: Vec<File>,
    #[serde(default)]
    pub usage: Usage,
    pub error: Option<ErrorInfo>,
}

fn yes() -> bool {
    true
}
fn completed() -> Status {
    Status::Completed
}

impl Envelope {
    /// The assistant's text for a chat turn.
    pub fn reply(&self) -> Option<&str> {
        ["reply", "message", "text"].iter().find_map(|k| self.data.get(*k).and_then(Value::as_str))
    }
    /// The plan as markdown, when the answer carries one.
    pub fn plan_markdown(&self) -> Option<&str> {
        self.data
            .pointer("/plan/markdown")
            .and_then(Value::as_str)
            .or_else(|| self.data.get("plan_markdown").and_then(Value::as_str))
    }
    pub fn needs_input(&self) -> bool {
        self.status == Status::NeedsInput
    }
}

/// One stream event (server-sent events or WebSocket). `data` depends on `event`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Frame {
    pub event: String,
    pub service: Option<String>,
    pub session_id: Option<String>,
    pub request_id: Option<String>,
    pub timestamp: Option<String>,
    #[serde(default)]
    pub data: Value,
    pub seq: Option<u64>,
    pub id: Option<Value>,
}

impl Frame {
    pub fn text(&self) -> Option<&str> {
        self.data.get("text").and_then(Value::as_str)
    }
    /// The file of a `file` or `sound` frame.
    pub fn file(&self) -> Option<File> {
        match self.event.as_str() {
            "file" => serde_json::from_value(self.data.clone()).ok(),
            "sound" => self.data.get("file").and_then(|f| serde_json::from_value(f.clone()).ok()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Chunk {
    pub id: String,
    pub index: u32,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub context: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Track {
    pub id: String,
    pub kind: Option<String>,
    pub layer: Option<i64>,
    pub chunk_id: Option<String>,
    pub file_id: Option<String>,
    #[serde(default)]
    pub start_seconds: f64,
    #[serde(default)]
    pub end_seconds: f64,
    #[serde(default)]
    pub trim_start_seconds: f64,
    #[serde(default)]
    pub trim_end_seconds: f64,
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Timeline {
    #[serde(default)]
    pub chunks: Vec<Chunk>,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

impl Track {
    /// How long the clip sounds on the timeline: `end_seconds - start_seconds` (the trimmed clip), never negative.
    pub fn duration_seconds(&self) -> f64 {
        (self.end_seconds - self.start_seconds).max(0.0)
    }
}

impl Timeline {
    /// The track with this public id (`trk_..`). A lane's id repeats across chunks: use [`Timeline::tracks_with_id`] to see all of them.
    pub fn track(&self, id: &str) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }
    /// Every clip of a lane: the `trk_` id is built from the lane name, so it repeats across chunks.
    pub fn tracks_with_id<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Track> + 'a {
        self.tracks.iter().filter(move |t| t.id == id)
    }
    /// The tracks whose sound differs from `old`: a new `(track, chunk)` pair, or one whose `file_id` changed. After regenerating one stem this is
    /// exactly that stem, so a client downloads and swaps only it.
    pub fn changed_since<'a>(&'a self, old: &Timeline) -> Vec<&'a Track> {
        self.tracks
            .iter()
            .filter(|t| !old.tracks.iter().any(|o| o.id == t.id && o.chunk_id == t.chunk_id && o.file_id == t.file_id))
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DownloadLink {
    pub url: String,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PlumeBalance {
    #[serde(default)]
    pub remaining: i64,
    #[serde(default)]
    pub used: i64,
    #[serde(default)]
    pub exhausted: bool,
    pub exhausted_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AccountUsage {
    #[serde(default)]
    pub key: BTreeMap<String, Value>,
    pub period: Option<String>,
    #[serde(default)]
    pub plumes: PlumeBalance,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub limits: BTreeMap<String, Value>,
    #[serde(default)]
    pub webhook_configured: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BrowserToken {
    pub token: String,
    pub expires_at: i64,
    pub expires_in: i64,
    #[serde(default)]
    pub scopes: Vec<String>,
    pub origin: Option<String>,
    #[serde(default)]
    pub mode: String,
}

impl std::fmt::Debug for BrowserToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let head: String = self.token.chars().take(12).collect();
        write!(
            f,
            "BrowserToken {{ token: \"{head}****\", expires_in: {}, scopes: {:?} }}",
            self.expires_in, self.scopes
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UploadPlan {
    pub upload_id: String,
    pub part_size_bytes: u64,
    pub part_count: u32,
    #[serde(default)]
    pub parts_received: Vec<u32>,
    #[serde(default)]
    pub parts_missing: Vec<u32>,
}

/// One page of a list; `next_cursor` is `None` on the last page.
#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// The error text a client answers with when the call it depends on failed (the contract's exact wording).
pub const SKIPPED_DEPENDENCY_ERROR: &str = "skipped: dependency failed";

/// A tool the agent asks your editor to run (a `tool_call` frame).
///
/// A client that registered [`crate::ToolCapabilities`] with `multi_call` may get several of these in one turn. Each then carries the same
/// `batch_id`, its 1-based `sequence` and the `total`; run them in `sequence` order. `depends_on` is the `sequence` of an earlier call of the
/// batch that must succeed first: if it failed, answer this call `success: false` with [`SKIPPED_DEPENDENCY_ERROR`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolCall {
    pub tool_name: String,
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub files: Vec<File>,
    /// Shared by every call of one multi-call turn; `None` for a single call.
    #[serde(default)]
    pub batch_id: Option<String>,
    /// 1-based position in the batch.
    #[serde(default)]
    pub sequence: Option<u32>,
    /// How many calls the batch has.
    #[serde(default)]
    pub total: Option<u32>,
    /// The `sequence` of the call that must succeed before this one, or `None`.
    #[serde(default)]
    pub depends_on: Option<u32>,
}

impl ToolCall {
    /// True when the call belongs to a multi-call batch (it has a `batch_id` or a `total` above one).
    pub fn is_batched(&self) -> bool {
        self.batch_id.is_some() || self.total.unwrap_or(1) > 1
    }
    /// The arguments as a typed value (for example [`crate::editor::PlaceSoundsArgs`]); the error is the text to answer the agent with.
    pub fn args<T: serde::de::DeserializeOwned>(&self) -> std::result::Result<T, String> {
        serde_json::from_value(self.arguments.clone()).map_err(|e| format!("invalid arguments for {}: {e}", self.tool_name))
    }
}

/// What a client reports after running a tool: `success` is a real boolean (the agent never infers it), `data` is whatever the tool returned,
/// `error` is the reason when it failed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ToolResult {
    /// A success. A JSON object is sent as is; any other value is wrapped as `{"value": ..}` (the API takes an object); `null` sends no data.
    pub fn ok(data: Value) -> Self {
        let data = match data {
            Value::Null => None,
            v if v.is_object() => Some(v),
            v => Some(serde_json::json!({"value": v})),
        };
        ToolResult {
            success: true,
            data,
            error: None,
        }
    }
    /// A failure with the reason (cut to 500 characters).
    pub fn failed(error: impl Into<String>) -> Self {
        ToolResult {
            success: false,
            data: None,
            error: Some(error.into().chars().take(500).collect()),
        }
    }
    /// A failure that still returns data (for example a placement where nothing could be placed, with the per-sound reasons).
    pub fn failed_with(error: impl Into<String>, data: Value) -> Self {
        let mut r = Self::failed(error);
        r.data = Some(data);
        r
    }
    /// The answer for a call whose dependency failed.
    pub fn skipped() -> Self {
        Self::failed(SKIPPED_DEPENDENCY_ERROR)
    }
}

/// One entry of `client_tool_results`: the id the agent issued and the result of running that call.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolAnswer {
    pub tool_call_id: Option<String>,
    pub result: ToolResult,
}

impl ToolAnswer {
    pub fn new(tool_call_id: Option<&str>, result: ToolResult) -> Self {
        ToolAnswer {
            tool_call_id: tool_call_id.map(String::from),
            result,
        }
    }
}

impl Envelope {
    /// The tool calls a turn is waiting on: `data.pending_client_actions` (a multi-call turn, in order) or the single `data.pending_client_action`.
    /// Empty when the turn asks for nothing. A turn that only reports answers still missing lists none (those calls were sent already).
    pub fn pending_client_actions(&self) -> Vec<ToolCall> {
        if let Some(list) = self.data.get("pending_client_actions").and_then(Value::as_array) {
            return list.iter().filter_map(|c| serde_json::from_value(c.clone()).ok()).collect();
        }
        self.data
            .get("pending_client_action")
            .and_then(|c| serde_json::from_value(c.clone()).ok())
            .into_iter()
            .collect()
    }
}

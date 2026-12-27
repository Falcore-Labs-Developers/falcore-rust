//! Official Rust client for the [Falcore API](https://api.falcorelabs.com): sound effects, music and sound design for video.
//!
//! ```no_run
//! # async fn run() -> falcore::Result<()> {
//! let catalyst = falcore::Catalyst::from_env()?;                           // reads FALCORE_API_KEY
//! let sound = catalyst.wave().generate("rain on a tin roof").duration(4.0).send().await?;
//! catalyst.download(&sound).send().await?;                                 // ./<file_id>.mp3
//! # Ok(()) }
//! ```
//!
//! Background work: `client.composer().compose(..).start().await?` returns a [`Job`]; `job.wait(Duration::from_secs(600)).await?`.
//! Use a `fal_test_` key while you build: every call is free and answers with a canned WAV.

mod catalyst;
mod client;
pub mod editor;
mod error;
mod helpers;
mod job;
pub mod mix;
mod models;
#[cfg(feature = "ws")]
mod realtime;
mod resources;
mod schema;
mod sse;
mod tools;
mod validate;
mod webhooks;

pub use catalyst::{
    Catalyst, CatalystBuilder, CatalystMcp, ChatApi, ChatRequest, ComposeRequest, ComposerApi, ComposerClient, DownloadAllRequest, DownloadRequest, Generation,
    McpClient, RegenerateMode, RegenerateRequest, Target, UploadRequest, WaveApi, WaveClient, WaveRequest, DEFAULT_FORMAT, MCP_URL,
};
pub use client::{mask_key, new_idempotency_key, ApiResponse, CallOptions, Falcore, FalcoreBuilder, API_VERSION, DEFAULT_BASE_URL};
pub use error::{error_from_body, ApiError, Error, ErrorKind, Result};
pub use helpers::{Approve, ClientToolRunner, Decision, ScoreOptions, ScoreResult, SoundDesign, ToolContext, VideoProvider};
pub use job::Job;
pub use mix::Placement;
pub use models::*;
#[cfg(feature = "ws")]
pub use realtime::{Connection, Realtime};
pub use resources::{
    Assets, Chat, Composer, Files, GenerateBuilder, Progress, RequestGet, Requests, Sessions, Tokens, Tools, UploadOptions, Uploads, UsageApi, Wave, Webhooks,
};
pub use schema::validate_arguments as validate_tool_arguments;
pub use sse::{final_from_frames, frame_from_event, EventStream, SseDecoder, SseEvent};
pub use tools::{
    scope_id, CatalystTools, ListTools, Param, ParamType, RegisterTools, RegisteredTool, Tool, ToolCapabilities, ToolMode, ToolRegistration, DEFAULT_CLIENT_ID,
};
pub use validate::{bad as invalid_request, is_identifier};
pub use webhooks::{verify_at, verify_webhook};

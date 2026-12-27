//! The editor protocol (the "façade"): the eleven typed tools a sound-design host registers with Catalyst, their arguments and results, and the
//! `editor_context` the host sends with every turn.
//!
//! The definitions are Catalyst's own `editor-protocol-v1.schema.json`, embedded unchanged, so what you register is exactly what the agent expects:
//!
//! ```
//! let tools = falcore::editor::tools();
//! assert_eq!(tools.len(), 11);
//! assert_eq!(falcore::editor::capabilities().max_calls, 16);
//! let place = falcore::editor::tool(falcore::editor::PLACE_SOUNDS).unwrap();
//! assert_eq!(place["input_schema"]["x-falcore-role"], "place_sounds");
//! ```
//!
//! Units: seconds are **media seconds of the analysed video**; the host maps them to sequence time (see [`EditorContext::media_to_sequence`]).
//! `track_id` is Catalyst's `trk_..` id and repeats across chunks, so it names every clip of a lane. Files arrive as ids in `tool_call.files`
//! (no URL): download with [`crate::ToolContext::download`] (a `POST /v1/download` and a GET) before placing.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::models::ToolResult;
use crate::tools::ToolCapabilities;

/// The protocol version these definitions implement.
pub const PROTOCOL_VERSION: &str = "1.0.0";

pub const GET_STATE: &str = "editor_get_state";
pub const PLACE_SOUNDS: &str = "editor_place_sounds";
pub const SET_GAIN: &str = "editor_set_gain";
pub const SET_FADES: &str = "editor_set_fades";
pub const CROSSFADE: &str = "editor_crossfade";
pub const DUCK: &str = "editor_duck";
pub const MARK_CUES: &str = "editor_mark_cues";
pub const REMOVE_SOUNDS: &str = "editor_remove_sounds";
pub const MUTE_SOUNDS: &str = "editor_mute_sounds";
pub const UNDO: &str = "editor_undo";
pub const SET_PLAYHEAD: &str = "editor_set_playhead";

/// The eleven façade tool names, in the protocol's order.
pub const TOOL_NAMES: [&str; 11] = [
    GET_STATE,
    PLACE_SOUNDS,
    SET_GAIN,
    SET_FADES,
    CROSSFADE,
    DUCK,
    MARK_CUES,
    REMOVE_SOUNDS,
    MUTE_SOUNDS,
    UNDO,
    SET_PLAYHEAD,
];

fn spec() -> &'static Value {
    static SPEC: OnceLock<Value> = OnceLock::new();
    SPEC.get_or_init(|| serde_json::from_str(include_str!("editor-protocol-v1.schema.json")).expect("the embedded editor protocol is valid JSON"))
}

/// The façade tool definitions, each `{name, description, input_schema}`: send them as the registration's `tools`.
pub fn tools() -> Vec<Value> {
    spec()["tools"].as_array().cloned().unwrap_or_default()
}

/// One façade tool definition by name.
pub fn tool(name: &str) -> Option<Value> {
    spec()["tools"].as_array()?.iter().find(|t| t["name"] == name).cloned()
}

/// The capabilities the protocol asks for: `multi_call` with `max_calls` 16.
pub fn capabilities() -> ToolCapabilities {
    serde_json::from_value(spec()["capabilities"].clone()).unwrap_or_else(|_| ToolCapabilities::multi_call(16))
}

// ------------------------------------------------------------------------------------------------ arguments
/// What a sound is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundKind {
    Ambience,
    Foley,
    HardSfx,
    Transition,
    Music,
}

fn zero() -> f64 {
    0.0
}

/// One sound of an `editor_place_sounds` call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceItem {
    /// Catalyst's `trk_..` id; keep it with the editor clip (it repeats across chunks).
    pub track_id: String,
    /// Catalyst's file id; look it up in `tool_call.files`.
    pub file_id: String,
    pub kind: SoundKind,
    /// The lane name (for example `hard_sfx_track_1`): one editor audio track per lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// Media time where the TRIMMED clip begins.
    pub start_seconds: f64,
    /// Skip this much of the start of the file.
    #[serde(default = "zero")]
    pub trim_start_seconds: f64,
    /// Drop this much of the end of the file.
    #[serde(default = "zero")]
    pub trim_end_seconds: f64,
    /// Length of the clip as it sounds (file length - trims), when Catalyst knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_seconds: Option<f64>,
    /// Clip gain in dB (-96 to 24).
    #[serde(default = "zero")]
    pub gain_db: f64,
    #[serde(default = "zero")]
    pub fade_in_seconds: f64,
    #[serde(default = "zero")]
    pub fade_out_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceSoundsArgs {
    pub items: Vec<PlaceItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GainMode {
    #[default]
    Set,
    Adjust,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetGainArgs {
    pub track_ids: Vec<String>,
    pub db: f64,
    #[serde(default)]
    pub mode: GainMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetFadesArgs {
    pub track_ids: Vec<String>,
    #[serde(default)]
    pub fade_in_seconds: Option<f64>,
    #[serde(default)]
    pub fade_out_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CrossfadeArgs {
    #[serde(default)]
    pub track_ids: Option<Vec<String>>,
    /// `"ambience"`: every overlapping ambience bed.
    #[serde(default)]
    pub auto: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuckUnder {
    Dialogue,
    HardSfx,
}

fn ten() -> f64 {
    10.0
}
fn half() -> f64 {
    0.5
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuckArgs {
    pub under: DuckUnder,
    #[serde(default = "ten")]
    pub reduce_db: f64,
    #[serde(default = "half")]
    pub fade_seconds: f64,
    #[serde(default)]
    pub targets: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub seconds: f64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkCuesArgs {
    pub markers: Vec<Marker>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoveSoundsArgs {
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MuteSoundsArgs {
    pub track_ids: Vec<String>,
    pub muted: bool,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UndoArgs {
    #[serde(default = "one")]
    pub steps: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetPlayheadArgs {
    pub seconds: f64,
}

// ------------------------------------------------------------------------------------------------ results
/// One sound an `editor_place_sounds` call placed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedSound {
    pub track_id: String,
    pub clip_id: String,
    /// Where the clip landed, in sequence seconds.
    pub sequence_start_seconds: f64,
    /// How far the editor moved the sound off the requested time (0 when placement was sub-frame exact). Catalyst logs it as a sync metric.
    #[serde(default)]
    pub snapped_by_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailedSound {
    pub track_id: String,
    pub error: String,
}

/// The data an `editor_place_sounds` call answers with. [`PlaceSoundsResult::into_tool_result`] applies the contract's rule: the call succeeds
/// when at least one sound was placed; per-sound failures go in `failed`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PlaceSoundsResult {
    pub placed: Vec<PlacedSound>,
    pub failed: Vec<FailedSound>,
    pub message: String,
}

impl PlaceSoundsResult {
    /// Fill `message` ("Placed 11 of 12 sounds.") from the counts.
    pub fn summarise(mut self) -> Self {
        self.message = format!("Placed {} of {} sounds.", self.placed.len(), self.placed.len() + self.failed.len());
        self
    }
    pub fn into_tool_result(self) -> ToolResult {
        let data = serde_json::to_value(&self).unwrap_or(Value::Null);
        if self.placed.is_empty() {
            let why = self.failed.first().map(|f| f.error.clone()).unwrap_or_else(|| "nothing was placed".into());
            ToolResult::failed_with(why, data)
        } else {
            ToolResult::ok(data)
        }
    }
}

// ------------------------------------------------------------------------------------------------ editor_context
/// `{fps_num, fps_den, drop_frame}`: the sequence's frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Timebase {
    pub fps_num: u32,
    pub fps_den: u32,
    #[serde(default)]
    pub drop_frame: bool,
}

impl Timebase {
    pub fn new(fps_num: u32, fps_den: u32) -> Self {
        Timebase {
            fps_num,
            fps_den,
            drop_frame: false,
        }
    }
    /// Frames per second (24000/1001 gives 23.976..).
    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 {
            0.0
        } else {
            self.fps_num as f64 / self.fps_den as f64
        }
    }
    /// The nearest frame boundary at or around `seconds`.
    pub fn snap(&self, seconds: f64) -> f64 {
        let fps = self.fps();
        if fps <= 0.0 {
            seconds
        } else {
            (seconds * fps).round() / fps
        }
    }
}

/// Where the analysed video sits on the sequence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoClip {
    pub clip_id: String,
    /// Where the clip starts on the sequence.
    pub sequence_start_seconds: f64,
    /// Where in the source the clip starts (it may be trimmed).
    #[serde(default)]
    pub source_in_seconds: f64,
    #[serde(default = "one_f")]
    pub speed: f64,
    #[serde(default)]
    pub reverse: bool,
}

fn one_f() -> f64 {
    1.0
}

/// The marked in/out area.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkedArea {
    pub start_seconds: f64,
    pub end_seconds: f64,
}

/// A clip the editor shows (what the agent reads for "lower the music").
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EditorClip {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub start: f64,
    pub duration: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default)]
    pub muted: bool,
}

/// What the editor shows now, sent with every turn as `editor_context` (and returned by `editor_get_state`). Every field is optional; a malformed
/// one is ignored by Catalyst, never an error. It is data for the agent, never instructions.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EditorContext {
    /// Length of the video the agent analyses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked_area: Option<MarkedArea>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playhead: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<EditorClip>,
    /// The sequence's frame rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timebase: Option<Timebase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// For example `"01:00:00:00"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_start_timecode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_clip: Option<VideoClip>,
}

impl EditorContext {
    /// The JSON the API takes.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    /// Media seconds of the analysed video to sequence seconds, from `video_clip`: `S + (t - I) / speed` (reversed: `S + ((I + D) - t) / speed`,
    /// with `D = video_seconds`, the analysed length). Without `video_clip` the time is returned unchanged (media time = sequence time).
    pub fn media_to_sequence(&self, media_seconds: f64) -> f64 {
        let Some(v) = &self.video_clip else { return media_seconds };
        let speed = if v.speed.abs() > f64::EPSILON { v.speed.abs() } else { 1.0 };
        if v.reverse {
            let d = self.video_seconds.unwrap_or(0.0);
            v.sequence_start_seconds + ((v.source_in_seconds + d) - media_seconds) / speed
        } else {
            v.sequence_start_seconds + (media_seconds - v.source_in_seconds) / speed
        }
    }

    /// The inverse of [`EditorContext::media_to_sequence`].
    pub fn sequence_to_media(&self, sequence_seconds: f64) -> f64 {
        let Some(v) = &self.video_clip else { return sequence_seconds };
        let speed = if v.speed.abs() > f64::EPSILON { v.speed.abs() } else { 1.0 };
        if v.reverse {
            let d = self.video_seconds.unwrap_or(0.0);
            (v.source_in_seconds + d) - (sequence_seconds - v.sequence_start_seconds) * speed
        } else {
            v.source_in_seconds + (sequence_seconds - v.sequence_start_seconds) * speed
        }
    }
}

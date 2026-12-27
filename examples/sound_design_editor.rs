//! A simple sound-design editor driven by Catalyst's agent through the SDK's tool loop.
//!
//! The editor is an in-memory timeline (tracks and clips with trim, gain, fades, ducking, markers and undo). It implements the eleven tools of the
//! editor protocol (`falcore::editor`) plus a few of its own (list/add/rename tracks, trim, split, export a stem manifest). There are NO video-editing
//! tools: this is a sound-design editor. The agent decides what to call; the SDK runs the calls and answers them.
//!
//! What it shows:
//! - registering the tools with `capabilities {multi_call, max_calls}`;
//! - one turn that carries several `tool_call`s (`batch_id`, `sequence`, `total`, `depends_on`), run in order and answered in one array, with a
//!   dependent of a failed call answered `skipped: dependency failed`;
//! - downloading each call's files (`POST /v1/download`) before placing them, with `trim_start_seconds` applied;
//! - `editor_context` with the frame rate, sample rate and where the video sits, so the agent's media times can be mapped to sequence time;
//! - a follow-up ("make the foley punchier") that changes ONE stem: only that file is downloaded and swapped.
//!
//! Offline demo (starts a scripted fake Catalyst on localhost; no key, no network):
//!
//!     cargo run --example sound_design_editor
//!
//! Against a real Catalyst (uses your key; the video is uploaded if the agent asks for it):
//!
//!     FALCORE_API_KEY=fal_test_... cargo run --example sound_design_editor -- --live path/to/video.mp4

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use falcore::editor::{
    self, CrossfadeArgs, DuckArgs, DuckUnder, EditorClip, EditorContext, FailedSound, GainMode, MarkCuesArgs, Marker, MuteSoundsArgs, PlaceItem,
    PlaceSoundsArgs, PlaceSoundsResult, PlacedSound, RemoveSoundsArgs, SetFadesArgs, SetGainArgs, SetPlayheadArgs, SoundKind, Timebase, UndoArgs, VideoClip,
};
use falcore::{Catalyst, ClientToolRunner, ToolResult};
use serde_json::{json, Value};

#[path = "../tests/support/fake_catalyst.rs"]
pub mod fake_catalyst;

// ------------------------------------------------------------------------------------------------ audio files
/// `(sample_rate, samples)` of a 16-bit PCM mono/stereo-first-channel WAV.
pub fn read_wav(path: &Path) -> std::io::Result<(u32, Vec<f32>)> {
    let b = std::fs::read(path)?;
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a 16-bit PCM WAV");
    if b.len() < 44 || &b[0..4] != b"RIFF" {
        return Err(bad());
    }
    let channels = u16::from_le_bytes([b[22], b[23]]).max(1) as usize;
    let rate = u32::from_le_bytes([b[24], b[25], b[26], b[27]]);
    let samples = b[44..]
        .chunks_exact(2 * channels)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect();
    Ok((rate, samples))
}

// ------------------------------------------------------------------------------------------------ the editor
#[derive(Debug, Clone, PartialEq)]
pub struct Duck {
    pub from: f64,
    pub to: f64,
    pub db: f64,
}

/// A clip on an editor track. Times are SEQUENCE seconds (the media times of the agent, mapped by the video clip's geometry).
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: String,
    /// Catalyst's `trk_..` id. It repeats across chunks, so it names every clip of a lane.
    pub track_id: String,
    /// The editor track (the lane name).
    pub lane: String,
    pub kind: SoundKind,
    pub file_id: String,
    pub path: PathBuf,
    /// Where the (trimmed) clip begins on the sequence.
    pub start: f64,
    /// Where playback starts inside the file: `trim_start_seconds`.
    pub source_in: f64,
    /// How long it sounds.
    pub length: f64,
    pub file_seconds: f64,
    pub gain_db: f64,
    pub fade_in: f64,
    pub fade_out: f64,
    pub muted: bool,
    pub ducks: Vec<Duck>,
}

#[derive(Debug, Clone)]
struct Snapshot {
    tracks: Vec<String>,
    clips: Vec<Clip>,
    markers: Vec<Marker>,
    crossfades: Vec<(String, String, f64)>,
    playhead: f64,
}

pub struct SimpleEditor {
    pub tracks: Vec<String>,
    pub clips: Vec<Clip>,
    pub markers: Vec<Marker>,
    pub crossfades: Vec<(String, String, f64)>,
    pub playhead: f64,
    /// The geometry the agent is told about (frame rate, sample rate, where the video sits).
    pub geometry: EditorContext,
    /// Snap placements to frame boundaries (and say by how much in `snapped_by_seconds`).
    pub snap: bool,
    undo: Vec<Snapshot>,
    next_clip: u32,
}

fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

impl SimpleEditor {
    /// A project with a `video_seconds`-long video starting 4 s into the sequence, at 23.976 fps and 48 kHz.
    pub fn new(video_seconds: f64) -> Self {
        SimpleEditor {
            tracks: vec![],
            clips: vec![],
            markers: vec![],
            crossfades: vec![],
            playhead: 0.0,
            geometry: EditorContext {
                video_seconds: Some(video_seconds),
                timebase: Some(Timebase::new(24000, 1001)),
                sample_rate: Some(48000),
                sequence_start_timecode: Some("00:00:00:00".into()),
                video_clip: Some(VideoClip {
                    clip_id: "v1".into(),
                    sequence_start_seconds: 4.0,
                    source_in_seconds: 0.0,
                    speed: 1.0,
                    reverse: false,
                }),
                ..EditorContext::default()
            },
            snap: true,
            undo: vec![],
            next_clip: 0,
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            tracks: self.tracks.clone(),
            clips: self.clips.clone(),
            markers: self.markers.clone(),
            crossfades: self.crossfades.clone(),
            playhead: self.playhead,
        }
    }

    /// Run an edit; it becomes one undo step only when it succeeded.
    fn edit(&mut self, f: impl FnOnce(&mut Self) -> ToolResult) -> ToolResult {
        let before = self.snapshot();
        let r = f(self);
        if r.success {
            self.undo.push(before);
        }
        r
    }

    /// What the editor shows now (`editor_get_state`, and the `editor_context` sent with every turn).
    pub fn state(&self) -> EditorContext {
        let mut ctx = self.geometry.clone();
        ctx.playhead = Some(self.geometry.sequence_to_media(self.playhead));
        ctx.clips = self
            .clips
            .iter()
            .map(|c| EditorClip {
                id: c.id.clone(),
                name: format!("{} [{}]", c.lane, c.track_id),
                role: Some(c.lane.clone()),
                start: self.geometry.sequence_to_media(c.start),
                duration: c.length,
                volume: Some(c.gain_db),
                muted: c.muted,
            })
            .collect();
        ctx
    }

    fn lane_track(&mut self, lane: &str) -> String {
        if !self.tracks.iter().any(|t| t == lane) {
            self.tracks.push(lane.to_string());
        }
        lane.to_string()
    }

    fn indices(&self, track_ids: &[String]) -> (Vec<usize>, Vec<String>) {
        let idx: Vec<usize> = (0..self.clips.len()).filter(|i| track_ids.contains(&self.clips[*i].track_id)).collect();
        let missing = track_ids.iter().filter(|t| !self.clips.iter().any(|c| &c.track_id == *t)).cloned().collect();
        (idx, missing)
    }

    /// Place the downloaded sounds as ONE edit (one undo step). `trim_start_seconds` is applied: the clip plays from there, and
    /// `start_seconds` is where the trimmed clip begins. A clip of the same lane that overlaps the new one is replaced (a regenerated take).
    pub fn place_all(&mut self, items: Vec<(PlaceItem, PathBuf)>) -> (Vec<PlacedSound>, Vec<FailedSound>) {
        let before = self.snapshot();
        let (mut placed, mut failed) = (vec![], vec![]);
        for (item, path) in items {
            match self.place_one(&item, path) {
                Ok(p) => placed.push(p),
                Err(e) => failed.push(FailedSound {
                    track_id: item.track_id.clone(),
                    error: e,
                }),
            }
        }
        if !placed.is_empty() {
            self.undo.push(before);
        }
        (placed, failed)
    }

    fn place_one(&mut self, item: &PlaceItem, path: PathBuf) -> Result<PlacedSound, String> {
        let (rate, samples) = read_wav(&path).map_err(|e| format!("cannot read {}: {e}", item.file_id))?;
        let file_seconds = samples.len() as f64 / rate as f64;
        if item.trim_start_seconds >= file_seconds {
            return Err(format!(
                "trim_start_seconds {} is past the end of the file ({file_seconds:.3} s)",
                item.trim_start_seconds
            ));
        }
        let length = item
            .visible_seconds
            .unwrap_or(file_seconds - item.trim_start_seconds - item.trim_end_seconds)
            .max(0.0);
        let exact = self.geometry.media_to_sequence(item.start_seconds);
        let start = match (self.snap, self.geometry.timebase) {
            (true, Some(tb)) => tb.snap(exact),
            _ => exact,
        };
        let lane = self.lane_track(item.lane.as_deref().unwrap_or(&format!("{:?}", item.kind)));
        let end = start + length;
        self.clips
            .retain(|c| !(c.track_id == item.track_id && c.start < end && start < c.start + c.length));
        self.next_clip += 1;
        let id = format!("c{}", self.next_clip);
        self.clips.push(Clip {
            id: id.clone(),
            track_id: item.track_id.clone(),
            lane,
            kind: item.kind,
            file_id: item.file_id.clone(),
            path,
            start,
            source_in: item.trim_start_seconds,
            length,
            file_seconds,
            gain_db: item.gain_db,
            fade_in: item.fade_in_seconds,
            fade_out: item.fade_out_seconds.max(0.0),
            muted: false,
            ducks: vec![],
        });
        Ok(PlacedSound {
            track_id: item.track_id.clone(),
            clip_id: id,
            sequence_start_seconds: start,
            snapped_by_seconds: (start - exact).abs(),
        })
    }

    /// Run a tool that needs no download. `None` for a name the editor does not have (and for `editor_place_sounds`, which downloads first).
    pub fn dispatch(&mut self, name: &str, args: &Value) -> Option<ToolResult> {
        let mut call = |f: fn(&mut Self, Value) -> ToolResult| Some(f(self, args.clone()));
        match name {
            editor::GET_STATE => Some(ToolResult::ok(self.state().to_value())),
            editor::SET_GAIN => call(Self::t_set_gain),
            editor::SET_FADES => call(Self::t_set_fades),
            editor::CROSSFADE => call(Self::t_crossfade),
            editor::DUCK => call(Self::t_duck),
            editor::MARK_CUES => call(Self::t_mark_cues),
            editor::REMOVE_SOUNDS => call(Self::t_remove),
            editor::MUTE_SOUNDS => call(Self::t_mute),
            editor::UNDO => call(Self::t_undo),
            editor::SET_PLAYHEAD => call(Self::t_playhead),
            "editor_list_tracks" => Some(self.t_list_tracks()),
            "editor_add_track" => call(Self::t_add_track),
            "editor_rename_track" => call(Self::t_rename_track),
            "editor_trim_clip" => call(Self::t_trim_clip),
            "editor_split_clip" => call(Self::t_split_clip),
            "editor_export_stems" => Some(self.t_export_stems()),
            _ => None,
        }
    }

    fn t_set_gain(&mut self, v: Value) -> ToolResult {
        let a: SetGainArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            let (idx, missing) = ed.indices(&a.track_ids);
            if idx.is_empty() {
                return ToolResult::failed(format!("no clip for {}", a.track_ids.join(", ")));
            }
            for i in idx.iter() {
                let c = &mut ed.clips[*i];
                c.gain_db = match a.mode {
                    GainMode::Set => a.db,
                    GainMode::Adjust => c.gain_db + a.db,
                };
            }
            ToolResult::ok(json!({"changed": idx.len(), "missing": missing}))
        })
    }

    fn t_set_fades(&mut self, v: Value) -> ToolResult {
        let a: SetFadesArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            let (idx, missing) = ed.indices(&a.track_ids);
            if idx.is_empty() {
                return ToolResult::failed(format!("no clip for {}", a.track_ids.join(", ")));
            }
            for i in idx.iter() {
                let c = &mut ed.clips[*i];
                if let Some(f) = a.fade_in_seconds {
                    c.fade_in = f.min(c.length);
                }
                if let Some(f) = a.fade_out_seconds {
                    c.fade_out = f.min(c.length);
                }
            }
            ToolResult::ok(json!({"changed": idx.len(), "missing": missing}))
        })
    }

    fn t_crossfade(&mut self, v: Value) -> ToolResult {
        let a: CrossfadeArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            let mut idx: Vec<usize> = match (&a.track_ids, &a.auto) {
                (Some(ids), _) => ed.indices(ids).0,
                (None, Some(_)) => (0..ed.clips.len()).filter(|i| ed.clips[*i].kind == SoundKind::Ambience).collect(),
                (None, None) => return ToolResult::failed("give track_ids or auto"),
            };
            idx.sort_by(|x, y| ed.clips[*x].start.total_cmp(&ed.clips[*y].start));
            let mut made = 0;
            for w in idx.windows(2) {
                let (a_end, b_start) = (ed.clips[w[0]].start + ed.clips[w[0]].length, ed.clips[w[1]].start);
                if b_start < a_end {
                    let len = a_end - b_start;
                    ed.clips[w[0]].fade_out = len;
                    ed.clips[w[1]].fade_in = len;
                    ed.crossfades.push((ed.clips[w[0]].id.clone(), ed.clips[w[1]].id.clone(), len));
                    made += 1;
                }
            }
            ToolResult::ok(json!({"crossfades": made}))
        })
    }

    fn t_duck(&mut self, v: Value) -> ToolResult {
        let a: DuckArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            if a.under == DuckUnder::Dialogue {
                return ToolResult::failed("this editor has no dialogue regions to duck under");
            }
            let triggers: Vec<(f64, f64)> = ed
                .clips
                .iter()
                .filter(|c| c.kind == SoundKind::HardSfx)
                .map(|c| (c.start, c.start + c.length))
                .collect();
            let mut ducked = 0;
            for c in ed.clips.iter_mut() {
                let wanted = match &a.targets {
                    Some(t) => t.contains(&c.track_id),
                    None => matches!(c.kind, SoundKind::Music | SoundKind::Ambience),
                };
                if wanted {
                    for (from, to) in &triggers {
                        c.ducks.push(Duck {
                            from: from - a.fade_seconds,
                            to: to + a.fade_seconds,
                            db: -a.reduce_db,
                        });
                        ducked += 1;
                    }
                }
            }
            ToolResult::ok(json!({"keyframe_ranges": ducked}))
        })
    }

    fn t_mark_cues(&mut self, v: Value) -> ToolResult {
        let a: MarkCuesArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            let n = a.markers.len();
            ed.markers.extend(a.markers);
            ToolResult::ok(json!({"added": n}))
        })
    }

    fn t_remove(&mut self, v: Value) -> ToolResult {
        let a: RemoveSoundsArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            let before = ed.clips.len();
            ed.clips.retain(|c| !a.track_ids.contains(&c.track_id));
            match before - ed.clips.len() {
                0 => ToolResult::failed(format!("no clip for {}", a.track_ids.join(", "))),
                n => ToolResult::ok(json!({"removed": n})),
            }
        })
    }

    fn t_mute(&mut self, v: Value) -> ToolResult {
        let a: MuteSoundsArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.edit(|ed| {
            let (idx, _) = ed.indices(&a.track_ids);
            for i in &idx {
                ed.clips[*i].muted = a.muted;
            }
            if idx.is_empty() {
                ToolResult::failed(format!("no clip for {}", a.track_ids.join(", ")))
            } else {
                ToolResult::ok(json!({"changed": idx.len()}))
            }
        })
    }

    fn t_undo(&mut self, v: Value) -> ToolResult {
        let a: UndoArgs = serde_json::from_value(v).unwrap_or(UndoArgs { steps: 1 });
        let mut undone = 0;
        for _ in 0..a.steps {
            let Some(s) = self.undo.pop() else { break };
            self.tracks = s.tracks;
            self.clips = s.clips;
            self.markers = s.markers;
            self.crossfades = s.crossfades;
            self.playhead = s.playhead;
            undone += 1;
        }
        if undone == 0 {
            ToolResult::failed("nothing to undo")
        } else {
            ToolResult::ok(json!({"undone": undone}))
        }
    }

    fn t_playhead(&mut self, v: Value) -> ToolResult {
        let a: SetPlayheadArgs = match serde_json::from_value(v) {
            Ok(a) => a,
            Err(e) => return ToolResult::failed(e.to_string()),
        };
        self.playhead = self.geometry.media_to_sequence(a.seconds);
        ToolResult::ok(json!({"playhead": a.seconds}))
    }

    // ---- tools of this editor beyond the protocol
    fn t_list_tracks(&self) -> ToolResult {
        let tracks: Vec<Value> = self
            .tracks
            .iter()
            .map(|t| json!({"name": t, "clips": self.clips.iter().filter(|c| &c.lane == t).count()}))
            .collect();
        ToolResult::ok(json!({"tracks": tracks}))
    }
    fn t_add_track(&mut self, v: Value) -> ToolResult {
        let name = v["name"].as_str().unwrap_or("").trim().to_string();
        if name.is_empty() || self.tracks.contains(&name) {
            return ToolResult::failed(format!("track name {name:?} is empty or already used"));
        }
        self.edit(|ed| {
            ed.tracks.push(name.clone());
            ToolResult::ok(json!({"track": name}))
        })
    }
    fn t_rename_track(&mut self, v: Value) -> ToolResult {
        let (old, new) = (
            v["name"].as_str().unwrap_or("").to_string(),
            v["new_name"].as_str().unwrap_or("").trim().to_string(),
        );
        if new.is_empty() || self.tracks.contains(&new) || !self.tracks.contains(&old) {
            return ToolResult::failed(format!("cannot rename {old:?} to {new:?}"));
        }
        self.edit(|ed| {
            for t in ed.tracks.iter_mut().filter(|t| **t == old) {
                *t = new.clone();
            }
            for c in ed.clips.iter_mut().filter(|c| c.lane == old) {
                c.lane = new.clone();
            }
            ToolResult::ok(json!({"track": new}))
        })
    }
    fn t_trim_clip(&mut self, v: Value) -> ToolResult {
        let id = v["clip_id"].as_str().unwrap_or("").to_string();
        let (tin, tout) = (v["trim_start_seconds"].as_f64(), v["trim_end_seconds"].as_f64());
        self.edit(|ed| {
            let Some(c) = ed.clips.iter_mut().find(|c| c.id == id) else {
                return ToolResult::failed(format!("no clip {id}"));
            };
            let new_in = tin.unwrap_or(c.source_in).max(0.0);
            let end_trim = tout.unwrap_or((c.file_seconds - c.source_in - c.length).max(0.0)).max(0.0);
            let length = c.file_seconds - new_in - end_trim;
            if length <= 0.0 {
                return ToolResult::failed("the trims leave nothing of the clip");
            }
            c.start += new_in - c.source_in; // trimming the front edge keeps the audio where it is
            c.source_in = new_in;
            c.length = length;
            ToolResult::ok(json!({"clip_id": id, "start_seconds": c.start, "length": length}))
        })
    }
    fn t_split_clip(&mut self, v: Value) -> ToolResult {
        let id = v["clip_id"].as_str().unwrap_or("").to_string();
        let at = self.geometry.media_to_sequence(v["at_seconds"].as_f64().unwrap_or(-1.0));
        self.edit(|ed| {
            let Some(pos) = ed.clips.iter().position(|c| c.id == id) else {
                return ToolResult::failed(format!("no clip {id}"));
            };
            let c = ed.clips[pos].clone();
            if at <= c.start || at >= c.start + c.length {
                return ToolResult::failed("the split point is outside the clip");
            }
            ed.next_clip += 1;
            let right = Clip {
                id: format!("c{}", ed.next_clip),
                start: at,
                source_in: c.source_in + (at - c.start),
                length: c.start + c.length - at,
                fade_in: 0.0,
                ..c.clone()
            };
            ed.clips[pos].length = at - c.start;
            ed.clips[pos].fade_out = 0.0;
            let right_id = right.id.clone();
            ed.clips.push(right);
            ToolResult::ok(json!({"left": id, "right": right_id}))
        })
    }
    fn t_export_stems(&self) -> ToolResult {
        let stems: Vec<Value> = self
            .tracks
            .iter()
            .map(|t| {
                let clips: Vec<Value> = self
                    .clips
                    .iter()
                    .filter(|c| &c.lane == t)
                    .map(|c| {
                        json!({"clip_id": c.id, "track_id": c.track_id, "file_id": c.file_id, "start_seconds": self.geometry.sequence_to_media(c.start),
                                    "length_seconds": c.length, "gain_db": c.gain_db, "muted": c.muted})
                    })
                    .collect();
                json!({"stem": t, "clips": clips})
            })
            .collect();
        ToolResult::ok(json!({"stems": stems, "sample_rate": self.geometry.sample_rate}))
    }

    /// Mix the project to mono at `rate` Hz for `seconds` of SEQUENCE time (clip gain, fades, ducking and mutes applied).
    pub fn render(&self, rate: u32, seconds: f64) -> Vec<f32> {
        let mut out = vec![0.0f32; (seconds * rate as f64) as usize];
        for c in self.clips.iter().filter(|c| !c.muted) {
            let Ok((file_rate, src)) = read_wav(&c.path) else { continue };
            let n = (c.length * rate as f64) as usize;
            let at = (c.start * rate as f64).round() as usize;
            for i in 0..n {
                let t = i as f64 / rate as f64;
                let pos = ((c.source_in + t) * file_rate as f64) as usize;
                let (Some(s), Some(o)) = (src.get(pos), out.get_mut(at + i)) else { break };
                let mut g = db_to_gain(c.gain_db);
                if c.fade_in > 0.0 && t < c.fade_in {
                    g *= t / c.fade_in;
                }
                if c.fade_out > 0.0 && c.length - t < c.fade_out {
                    g *= (c.length - t) / c.fade_out;
                }
                let now = c.start + t;
                for d in c.ducks.iter().filter(|d| now >= d.from && now <= d.to) {
                    g *= db_to_gain(d.db);
                }
                *o += *s * g as f32;
            }
        }
        out
    }
}

// ------------------------------------------------------------------------------------------------ wiring to the SDK
async fn place_sounds(ed: Arc<Mutex<SimpleEditor>>, cache: PathBuf, call: falcore::ToolCall, ctx: falcore::ToolContext) -> ToolResult {
    let args: PlaceSoundsArgs = match call.args() {
        Ok(a) => a,
        Err(e) => return ToolResult::failed(e),
    };
    // Download first (the call lists ids, never URLs), then place everything as one edit.
    let mut ready = vec![];
    let mut failed = vec![];
    if let Err(e) = std::fs::create_dir_all(&cache) {
        return ToolResult::failed(format!("cannot create the download folder: {e}"));
    }
    for item in args.items {
        let Some(file) = call.files.iter().find(|f| f.file_id == item.file_id) else {
            failed.push(FailedSound {
                track_id: item.track_id,
                error: "the file is not listed in the call".into(),
            });
            continue;
        };
        let dest = cache.join(format!("{}.wav", item.file_id));
        let got = if dest.exists() { Ok(dest) } else { ctx.download(file, dest).await };
        match got {
            Ok(path) => ready.push((item, path)),
            Err(e) => failed.push(FailedSound {
                track_id: item.track_id,
                error: e.to_string(),
            }),
        }
    }
    let (placed, more_failed) = ed.lock().unwrap().place_all(ready);
    failed.extend(more_failed);
    PlaceSoundsResult {
        placed,
        failed,
        message: String::new(),
    }
    .summarise()
    .into_tool_result()
}

fn extra_tools() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "editor_list_tracks",
            "List the editor's audio tracks and how many clips each holds. Read-only.",
            json!({"type": "object", "properties": {}}),
        ),
        (
            "editor_add_track",
            "Add an empty audio track.",
            json!({"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}}),
        ),
        (
            "editor_rename_track",
            "Rename an audio track.",
            json!({"type": "object", "required": ["name", "new_name"], "properties": {"name": {"type": "string"}, "new_name": {"type": "string"}}}),
        ),
        (
            "editor_trim_clip",
            "Trim a clip's start and/or end inside its file (seconds). Trimming the front keeps the audio where it is.",
            json!({"type": "object", "required": ["clip_id"], "properties": {"clip_id": {"type": "string"}, "trim_start_seconds": {"type": "number", "minimum": 0}, "trim_end_seconds": {"type": "number", "minimum": 0}}}),
        ),
        (
            "editor_split_clip",
            "Split a clip in two at a time of the analysed video (seconds).",
            json!({"type": "object", "required": ["clip_id", "at_seconds"], "properties": {"clip_id": {"type": "string"}, "at_seconds": {"type": "number", "minimum": 0}}}),
        ),
        (
            "editor_export_stems",
            "Return a manifest of every stem (track) and its clips, for a bounce. Read-only.",
            json!({"type": "object", "properties": {}}),
        ),
    ]
}

/// A runner for `catalyst` whose tools are this editor: the eleven protocol tools (with the protocol's own definitions) plus the extras, asking
/// for up to 16 calls per turn, validating arguments before touching the editor, and sending the editor's state with every turn.
pub fn editor_runner(catalyst: &Catalyst, editor: Arc<Mutex<SimpleEditor>>, cache: PathBuf) -> ClientToolRunner {
    let state = editor.clone();
    let mut runner = catalyst
        .tool_runner("sdk")
        .multi_call(16)
        .validate_arguments(true)
        .tool_timeout(Duration::from_secs(120))
        .editor_state(move || state.lock().unwrap().state());
    let ed = editor.clone();
    runner = runner.editor_tool(editor::PLACE_SOUNDS, move |call, ctx| place_sounds(ed.clone(), cache.clone(), call, ctx));
    for name in editor::TOOL_NAMES.iter().filter(|n| **n != editor::PLACE_SOUNDS) {
        let ed = editor.clone();
        runner = runner.editor_tool(name, move |call, _| {
            let r = ed
                .lock()
                .unwrap()
                .dispatch(&call.tool_name, &call.arguments)
                .unwrap_or_else(|| ToolResult::failed("unknown tool"));
            async move { r }
        });
    }
    for (name, description, schema) in extra_tools() {
        let ed = editor.clone();
        runner = runner.tool_full(name, description, schema, move |call, _| {
            let r = ed
                .lock()
                .unwrap()
                .dispatch(&call.tool_name, &call.arguments)
                .unwrap_or_else(|| ToolResult::failed("unknown tool"));
            async move { r }
        });
    }
    runner
}

fn show_clips(ed: &SimpleEditor) {
    for c in &ed.clips {
        println!(
            "  {:<3} {:<16} {:<12} starts {:>7.3}s  plays {:.2}s from {:.2}s of {}  gain {:+.1} dB{}",
            c.id,
            c.lane,
            &c.track_id[4..12],
            c.start,
            c.length,
            c.source_in,
            c.file_id,
            c.gain_db,
            if c.ducks.is_empty() {
                String::new()
            } else {
                format!("  ducked x{}", c.ducks.len())
            }
        );
    }
}

/// The whole session: score, follow-up, then show what changed. `video` is only used against a real Catalyst.
pub async fn session(catalyst: &Catalyst, video: Option<PathBuf>) -> falcore::Result<()> {
    let cache = std::env::temp_dir().join(format!("falcore-editor-{}", falcore::new_idempotency_key()));
    let editor = Arc::new(Mutex::new(SimpleEditor::new(8.0)));
    let runner = editor_runner(catalyst, editor.clone(), cache.clone());
    let sid = catalyst.default_session();
    let upload = video.map(|v| Arc::new(move || v.clone()) as falcore::VideoProvider);
    let on_frame = |f: &falcore::Frame| {
        if f.event == "tool_call" {
            let call: falcore::ToolCall = serde_json::from_value(f.data.clone()).unwrap_or_default();
            println!(
                "agent asks [{}/{}] {} (depends on {:?})",
                call.sequence.unwrap_or(1),
                call.total.unwrap_or(1),
                call.tool_name,
                call.depends_on
            );
        }
    };

    println!("-- turn 1: add sound design");
    let env = runner
        .run(&sid, Some("Add sound design to my video"), None, Some(&on_frame), upload.clone())
        .await?;
    println!("agent: {} ({:?})", env.reply().unwrap_or(""), env.status);
    show_clips(&editor.lock().unwrap());

    let before = catalyst.sessions().timeline(&sid).await?;
    println!("-- turn 2: make the foley punchier (only that stem changes)");
    let env = runner.run(&sid, Some("Make the foley punchier"), None, Some(&on_frame), upload).await?;
    println!("agent: {}", env.reply().unwrap_or(""));
    let after = catalyst.sessions().timeline(&sid).await?;
    for t in after.changed_since(&before) {
        println!("  changed on the timeline: {} ({:?}) -> {:?}", t.id, t.kind, t.file_id);
    }
    show_clips(&editor.lock().unwrap());

    let ed = editor.lock().unwrap();
    let manifest = ed.t_export_stems();
    println!(
        "stems: {}",
        manifest.data.map(|d| d["stems"].as_array().map(|s| s.len()).unwrap_or(0)).unwrap_or(0)
    );
    Ok(())
}

#[tokio::main]
async fn main() -> falcore::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--live") {
        let catalyst = Catalyst::from_env()?;
        return session(&catalyst, args.get(1).map(PathBuf::from)).await;
    }
    println!("(offline demo against a scripted fake Catalyst on localhost)");
    let fake = fake_catalyst::FakeCatalyst::start().await;
    let catalyst = Catalyst::builder()
        .api_key("fal_test_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
        .base_url(fake.uri())
        .build()?;
    session(&catalyst, None).await
}

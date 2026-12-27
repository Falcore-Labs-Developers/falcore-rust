//! Reading a session's timeline the way an editor has to place it: with `trim_start_seconds` APPLIED.
//!
//! A track's `start_seconds` is where the *trimmed* clip begins on the video's timeline and `trim_start_seconds` is how much of the start of the
//! file to skip. Placing the whole file at `start_seconds` puts every transient late by the trim. [`Timeline::placements`] returns each clip as
//! "play `duration_seconds` of the file from `source_in_seconds`, starting at `start_seconds`", which is what an editor, a mixer or ffmpeg needs.
//! (This is the Rust twin of the Python SDK's `lib/mix.py`.)
//!
//! ```
//! use falcore::Timeline;
//! let timeline: Timeline = serde_json::from_value(serde_json::json!({"tracks": [
//!     {"id": "trk_a", "file_id": "fil_a", "start_seconds": 5.0, "end_seconds": 6.5, "trim_start_seconds": 0.25}]})).unwrap();
//! let p = &timeline.placements()[0];
//! assert_eq!((p.start_seconds, p.source_in_seconds, p.duration_seconds), (5.0, 0.25, 1.5));
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::models::{Timeline, Track};

/// The shortest clip length ffmpeg is asked for (the Python SDK's value).
const MIN_CLIP_SECONDS: f64 = 0.05;

/// One clip of the timeline, ready to place.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// The public `trk_..` id (it repeats across chunks).
    pub track_id: String,
    pub chunk_id: Option<String>,
    pub file_id: String,
    pub kind: Option<String>,
    /// Where the trimmed clip begins on the video's timeline.
    pub start_seconds: f64,
    /// Where in the file playback starts: `trim_start_seconds`.
    pub source_in_seconds: f64,
    /// How much of the file plays: `end_seconds - start_seconds`.
    pub duration_seconds: f64,
}

impl Placement {
    /// When the clip ends on the video's timeline.
    pub fn end_seconds(&self) -> f64 {
        self.start_seconds + self.duration_seconds
    }
}

impl Track {
    /// This track as a [`Placement`] (trim applied); `None` while it has no file yet.
    pub fn placement(&self) -> Option<Placement> {
        Some(Placement {
            track_id: self.id.clone(),
            chunk_id: self.chunk_id.clone(),
            file_id: self.file_id.clone()?,
            kind: self.kind.clone(),
            start_seconds: self.start_seconds,
            source_in_seconds: self.trim_start_seconds.max(0.0),
            duration_seconds: self.duration_seconds(),
        })
    }
}

impl Timeline {
    /// Every clip that has a file, trim applied, in start order.
    pub fn placements(&self) -> Vec<Placement> {
        let mut out: Vec<Placement> = self.tracks.iter().filter_map(Track::placement).collect();
        out.sort_by(|a, b| a.start_seconds.partial_cmp(&b.start_seconds).unwrap_or(std::cmp::Ordering::Equal));
        out
    }
}

/// Mix mono samples: each placement's file (`sources`, by `file_id`, at `sample_rate`) is cut to `source_in_seconds .. + duration_seconds` and
/// added at `start_seconds`. The result is `total_seconds` long (clips past the end are cut). A clip whose file is not in `sources` is skipped.
/// No gain, fades or resampling: this is the reference for "the trim is applied", and enough for a preview or a test.
pub fn mix_mono(placements: &[Placement], sources: &HashMap<String, Vec<f32>>, sample_rate: u32, total_seconds: f64) -> Vec<f32> {
    let sr = sample_rate as f64;
    let mut out = vec![0.0f32; (total_seconds.max(0.0) * sr).round() as usize];
    for p in placements {
        let Some(src) = sources.get(&p.file_id) else { continue };
        let from = (p.source_in_seconds * sr).round() as usize;
        let len = (p.duration_seconds * sr).round() as usize;
        let at = (p.start_seconds.max(0.0) * sr).round() as usize;
        for i in 0..len {
            let (Some(s), Some(o)) = (src.get(from + i), out.get_mut(at + i)) else {
                break;
            };
            *o += *s;
        }
    }
    out
}

/// The ffmpeg `-filter_complex` graph that places every clip with its trim applied. Input 0 is the video; clip `n` (1-based) is input `n`.
/// Same graph as the Python SDK: `atrim` (trim and length), `adelay` (start in ms), `amix` without normalising.
pub fn ffmpeg_filter_graph(placements: &[Placement], keep_original_audio: bool) -> String {
    let mut parts = Vec::new();
    let mut labels = Vec::new();
    for (i, p) in placements.iter().enumerate() {
        let n = i + 1;
        let length = p.duration_seconds.max(MIN_CLIP_SECONDS);
        let delay = (p.start_seconds * 1000.0).round() as i64;
        parts.push(format!(
            "[{n}:a]atrim=start={}:duration={length},asetpts=PTS-STARTPTS,adelay={delay}|{delay}[a{n}]",
            p.source_in_seconds
        ));
        labels.push(format!("[a{n}]"));
    }
    if keep_original_audio {
        labels.insert(0, "[0:a]".to_string());
    }
    format!(
        "{};{}amix=inputs={}:normalize=0:duration=longest,apad[mix]",
        parts.join(";"),
        labels.concat(),
        labels.len()
    )
}

/// The ffmpeg arguments (everything after the program name) that put the downloaded layers onto `video` and write `out`. `layers` maps `file_id`
/// to the downloaded file; a clip without a downloaded file is left out. Run them with `std::process::Command::new("ffmpeg").args(..)`.
pub fn ffmpeg_args(video: &Path, timeline: &Timeline, layers: &HashMap<String, PathBuf>, out: &Path, keep_original_audio: bool) -> Result<Vec<String>> {
    let placed: Vec<Placement> = timeline.placements().into_iter().filter(|p| layers.contains_key(&p.file_id)).collect();
    if placed.is_empty() {
        return Err(Error::InvalidParameter("There are no downloaded layers to mix.".into()));
    }
    let mut args = vec!["-y".to_string(), "-i".into(), video.display().to_string()];
    for p in &placed {
        args.push("-i".into());
        args.push(layers[&p.file_id].display().to_string());
    }
    args.extend(
        [
            "-filter_complex",
            &ffmpeg_filter_graph(&placed, keep_original_audio),
            "-map",
            "0:v:0",
            "-map",
            "[mix]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-shortest",
        ]
        .map(String::from),
    );
    args.push(out.display().to_string());
    Ok(args)
}

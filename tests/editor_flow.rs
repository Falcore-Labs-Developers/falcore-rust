//! The agentic sound-design flow end to end, offline: the example editor (in `examples/sound_design_editor.rs`) driven by the SDK's tool loop
//! against a scripted fake Catalyst (`tests/support/fake_catalyst.rs`) that replays a multi-call turn, a failed-dependency turn, a partial resume
//! and a "regenerate only the bad stem" follow-up.

#[path = "../examples/sound_design_editor.rs"]
#[allow(unused_imports)]
mod example;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use example::fake_catalyst::{self, FakeCatalyst, AMBIENCE, FOLEY, SLAM};
use example::{editor_runner, read_wav, SimpleEditor};
use falcore::editor::{self, EditorContext, PlaceItem, SoundKind, Timebase, VideoClip};
use falcore::{mix, Catalyst, RegenerateMode, Status, Timeline, Tool, ToolAnswer, ToolCapabilities, ToolResult};
use serde_json::{json, Value};

const KEY: &str = "fal_test_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn catalyst(fake: &FakeCatalyst) -> Catalyst {
    Catalyst::builder().api_key(KEY).base_url(fake.uri()).max_retries(0).build().unwrap()
}
fn cache() -> PathBuf {
    std::env::temp_dir().join(format!("falcore-editor-test-{}", falcore::new_idempotency_key()))
}
fn editor() -> Arc<Mutex<SimpleEditor>> {
    let mut e = SimpleEditor::new(8.0);
    e.snap = false;
    Arc::new(Mutex::new(e))
}
fn wav_file(dir: &std::path::Path, name: &str, seconds: f64, onset: f64) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, fake_catalyst::wav(seconds, onset)).unwrap();
    p
}
/// Times (sequence seconds) of the transients in a mix.
fn transients(mixed: &[f32], rate: u32) -> Vec<f64> {
    let mut out: Vec<f64> = vec![];
    for (i, v) in mixed.iter().enumerate() {
        if v.abs() > 0.05 && out.last().map_or(true, |l| i as f64 / rate as f64 - l > 0.2) {
            out.push(i as f64 / rate as f64);
        }
    }
    out
}
fn answers(body: &Value) -> Vec<Value> {
    body["client_tool_results"].as_array().cloned().unwrap_or_default()
}
fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.03
}

// ------------------------------------------------------------------------------------------------ registration
#[tokio::test]
async fn the_protocol_is_registered_with_multi_call_capabilities() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let runner = editor_runner(&c, editor(), cache());
    runner.register_for(&c.default_session()).await.unwrap();
    let reg = fake.with(|s| s.registrations[0].clone());
    assert_eq!(reg["capabilities"], json!({"multi_call": true, "max_calls": 16}));
    assert_eq!(reg["mode"], "replace");
    let names: Vec<&str> = reg["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in editor::TOOL_NAMES {
        assert!(names.contains(&n), "{n} is registered");
    }
    assert!(names.contains(&"editor_split_clip") && names.contains(&"editor_export_stems"));
    assert!(!names.iter().any(|n| n.contains("video") || n.contains("clip_video")), "sound design only");
    // The protocol tools carry the protocol's own definitions, unchanged.
    let place = reg["tools"].as_array().unwrap().iter().find(|t| t["name"] == editor::PLACE_SOUNDS).unwrap();
    assert_eq!(*place, editor::tool(editor::PLACE_SOUNDS).unwrap());
}

#[tokio::test]
async fn capabilities_go_on_the_wire_through_every_registration_path() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let tools: Vec<Tool> = editor::tools().iter().map(|d| Tool::from_definition(d).unwrap()).collect();
    assert_eq!(tools.len(), 11);
    c.tools().register(&tools).capabilities(ToolCapabilities::multi_call(8)).send().await.unwrap();
    c.falcore()
        .tools()
        .register_with("raw", vec![], "upsert", Some(&ToolCapabilities::default()))
        .await
        .unwrap();
    c.falcore().tools().register("old", vec![], "upsert").await.unwrap();
    let regs = fake.with(|s| s.registrations.clone());
    assert_eq!(regs[0]["capabilities"], json!({"multi_call": true, "max_calls": 8}));
    assert_eq!(regs[1]["capabilities"], json!({"multi_call": false, "max_calls": 16}));
    assert!(regs[2].get("capabilities").is_none(), "the old call is unchanged");
    let err = c
        .tools()
        .register(&tools)
        .capabilities(ToolCapabilities::multi_call(65))
        .send()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("max_calls"), "{err}");
    assert_eq!(fake.with(|s| s.registrations.len()), 3, "a bad capability never leaves the machine");
}

// ------------------------------------------------------------------------------------------------ a multi-call turn
#[tokio::test]
async fn a_multi_call_turn_is_run_in_order_and_answered_in_one_array() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let ed = editor();
    let runner = editor_runner(&c, ed.clone(), cache());
    let frames = Arc::new(Mutex::new(vec![]));
    let seen = frames.clone();
    let on_frame = move |f: &falcore::Frame| {
        if f.event == "tool_call" {
            seen.lock().unwrap().push(serde_json::from_value::<falcore::ToolCall>(f.data.clone()).unwrap());
        }
    };
    let env = runner
        .run(&c.default_session(), Some("Add sound design to my video"), None, Some(&on_frame), None)
        .await
        .unwrap();
    assert_eq!(env.status, Status::Completed);
    assert_eq!(env.reply(), Some("4 placed, 0 failed"));

    // The batch fields were parsed.
    let calls = frames.lock().unwrap().clone();
    let shape: Vec<(Option<u32>, Option<u32>, Option<u32>)> = calls.iter().map(|c| (c.sequence, c.total, c.depends_on)).collect();
    assert_eq!(
        shape,
        vec![
            (Some(1), Some(4), None),
            (Some(2), Some(4), Some(1)),
            (Some(3), Some(4), None),
            (Some(4), Some(4), Some(1))
        ]
    );
    assert!(calls.iter().all(|c| c.batch_id.as_deref() == Some("batch_1") && c.is_batched()));

    // One request answered all four, in order, as an array, with real booleans.
    let chat = fake.with(|s| s.chat.clone());
    assert_eq!(chat.len(), 2);
    assert!(chat[1].get("client_tool_result").is_none());
    let a = answers(&chat[1]);
    assert_eq!(
        a.iter().map(|x| x["tool_call_id"].as_str().unwrap()).collect::<Vec<_>>(),
        ["tc_1", "tc_2", "tc_3", "tc_4"]
    );
    assert!(a.iter().all(|x| x["result"]["success"] == json!(true)));
    assert_eq!(a[0]["result"]["data"]["message"], "Placed 3 of 3 sounds.");

    // editor_context with geometry went with both turns.
    for body in &chat {
        assert_eq!(
            body["editor_context"]["timebase"],
            json!({"fps_num": 24000, "fps_den": 1001, "drop_frame": false})
        );
        assert_eq!(body["editor_context"]["sample_rate"], 48000);
        assert_eq!(body["editor_context"]["video_clip"]["sequence_start_seconds"], 4.0);
    }
    // The second turn's context already shows the placed clips (the editor as it is NOW).
    assert_eq!(chat[1]["editor_context"]["clips"].as_array().unwrap().len(), 3);

    // Files were fetched through POST /v1/download, once each.
    let mut dl = fake.with(|s| s.downloads.clone());
    dl.sort();
    assert_eq!(dl, ["fil_amb_1", "fil_foley_1", "fil_slam_1"]);

    // The editor did the work: gain and ducking applied, a cue marked, and the trim applied when placing.
    let ed = ed.lock().unwrap();
    assert_eq!(ed.clips.len(), 3);
    assert_eq!(ed.clips.iter().find(|c| c.track_id == AMBIENCE).unwrap().gain_db, -6.0);
    assert_eq!(ed.markers.len(), 1);
    let foley = ed.clips.iter().find(|c| c.track_id == FOLEY).unwrap();
    assert_eq!(foley.source_in, 0.3);
    assert!((foley.length - 1.2).abs() < 1e-9);
    // Video starts at 4.0 on the sequence: media 2.0 is 6.0 there. The transient is 0.5 s into the file, 0.3 s is trimmed: it sounds at 6.2.
    let mixed = ed.render(8000, 14.0);
    let t = transients(&mixed, 8000);
    assert!(t.iter().any(|t| near(*t, 6.2)), "foley transient at 6.2 s, got {t:?}");
    assert!(t.iter().any(|t| near(*t, 9.1)), "slam transient at 9.1 s, got {t:?}");
}

#[tokio::test]
async fn a_dependent_of_a_failed_call_is_skipped_and_never_run() {
    let fake = FakeCatalyst::start().await;
    fake.with(|s| s.expired.extend(["fil_amb_1".to_string(), "fil_foley_1".to_string(), "fil_slam_1".to_string()]));
    let c = catalyst(&fake);
    let ed = editor();
    let env = editor_runner(&c, ed.clone(), cache())
        .run(&c.default_session(), Some("Add sound design"), None, None, None)
        .await
        .unwrap();
    assert_eq!(env.status, Status::Failed, "a turn with failed calls is not reported as completed");
    assert!(!env.success);
    assert_eq!(env.reply(), Some("1 placed, 3 failed"));
    let a = answers(&fake.with(|s| s.chat[1].clone()));
    assert_eq!(a.len(), 4, "every call is answered exactly once");
    assert_eq!(a[0]["result"]["success"], false);
    assert_eq!(a[0]["result"]["data"]["failed"].as_array().unwrap().len(), 3, "the per-sound reasons are kept");
    // 2 and 4 depend on 1: skipped with the contract's exact words, not run (a run would have said "no clip for ...").
    for i in [1, 3] {
        assert_eq!(a[i]["result"], json!({"success": false, "error": "skipped: dependency failed"}));
    }
    // 3 does not depend on 1, so it ran.
    assert_eq!(a[2]["result"]["success"], true);
    let ed = ed.lock().unwrap();
    assert!(ed.clips.is_empty());
    assert_eq!(ed.markers.len(), 1);
}

#[tokio::test]
async fn answering_one_call_at_a_time_is_a_partial_resume() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let ed = editor();
    let runner = editor_runner(&c, ed.clone(), cache()).answer_each(true);
    let env = runner.run(&c.default_session(), Some("Add sound design"), None, None, None).await.unwrap();
    assert_eq!(env.status, Status::Completed);
    assert_eq!(env.reply(), Some("4 placed, 0 failed"));
    let chat = fake.with(|s| s.chat.clone());
    assert_eq!(chat.len(), 5, "the opening turn and one answer per call");
    for (i, body) in chat[1..].iter().enumerate() {
        let a = answers(body);
        assert_eq!(a.len(), 1, "answer {i} carries one result");
        assert_eq!(a[0]["tool_call_id"], format!("tc_{}", i + 1));
        assert!(body.get("input").is_none() || body["input"].is_null(), "no message is repeated");
    }
    assert_eq!(ed.lock().unwrap().clips.len(), 3);
}

#[tokio::test]
async fn the_raw_api_resumes_partially_and_refuses_an_unknown_id() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let tools: Vec<Tool> = editor::tools().iter().map(|d| Tool::from_definition(d).unwrap()).collect();
    c.tools().register(&tools).capabilities(editor::capabilities()).send().await.unwrap();
    let mut stream = c.chat().create("Add sound design").tools(true).stream().await.unwrap();
    let env = stream.get_final().await.unwrap();
    assert_eq!(env.status, Status::NeedsInput);
    let pending = env.pending_client_actions();
    assert_eq!(pending.len(), 4);
    assert_eq!(pending[1].depends_on, Some(1));
    let ok = |id: &str| ToolAnswer::new(Some(id), ToolResult::ok(json!({"done": true})));

    let partial = c
        .chat()
        .turn()
        .tools(true)
        .client_tool_results(vec![ok("tc_1"), ok("tc_2")])
        .stream()
        .await
        .unwrap()
        .get_final()
        .await
        .unwrap();
    assert_eq!(partial.status, Status::NeedsInput, "still waiting");
    assert!(partial.reply().unwrap().contains("tc_3, tc_4"), "{:?}", partial.reply());
    assert!(partial.pending_client_actions().is_empty(), "nothing is sent twice");

    let bad = c
        .chat()
        .turn()
        .tools(true)
        .client_tool_results(vec![ok("tc_999")])
        .stream()
        .await
        .unwrap()
        .get_final()
        .await
        .unwrap_err();
    assert!(bad.to_string().contains("Unknown tool_call_id"), "{bad}");

    let rest = c
        .chat()
        .turn()
        .tools(true)
        .client_tool_results(vec![ok("tc_3"), ToolAnswer::new(Some("tc_4"), ToolResult::skipped())])
        .stream()
        .await
        .unwrap()
        .get_final()
        .await
        .unwrap();
    assert_eq!(rest.status, Status::Failed);
    assert_eq!(rest.reply(), Some("3 placed, 1 failed"));
}

#[tokio::test]
async fn a_client_without_multi_call_gets_one_call_and_the_old_answer_shape() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let runner = c
        .tool_runner("sdk")
        .editor_tool(editor::PLACE_SOUNDS, |_, _| async { ToolResult::ok(json!({"placed": []})) });
    let env = runner.run(&c.default_session(), Some("Add sound design"), None, None, None).await.unwrap();
    assert_eq!(env.reply(), Some("All placed."));
    let chat = fake.with(|s| s.chat.clone());
    assert_eq!(chat.len(), 2);
    assert_eq!(chat[1]["client_tool_result"]["tool_call_id"], "tc_1");
    assert!(chat[1].get("client_tool_results").is_none());
    assert!(fake.with(|s| s.registrations[0].get("capabilities").is_none()));
}

// ------------------------------------------------------------------------------------------------ regenerate one stem
#[tokio::test]
async fn regenerating_the_bad_stem_changes_only_that_stem() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let ed = editor();
    let runner = editor_runner(&c, ed.clone(), cache());
    let sid = c.default_session();
    runner.run(&sid, Some("Add sound design"), None, None, None).await.unwrap();
    let before_clips = ed.lock().unwrap().clips.clone();
    let before = c.sessions().timeline(&sid).await.unwrap();
    let downloads_before = fake.with(|s| s.downloads.len());

    let env = runner.run(&sid, Some("Make the foley punchier"), None, None, None).await.unwrap();
    assert_eq!(env.reply(), Some("All placed."));

    // Catalyst side: one row changed.
    let after = c.sessions().timeline(&sid).await.unwrap();
    let changed: Vec<&str> = after.changed_since(&before).iter().map(|t| t.id.as_str()).collect();
    assert_eq!(changed, [FOLEY]);
    assert_eq!(
        before.tracks.iter().find(|t| t.id == AMBIENCE).unwrap().file_id,
        after.tracks.iter().find(|t| t.id == AMBIENCE).unwrap().file_id
    );

    // SDK side: only the new file was fetched.
    assert_eq!(fake.with(|s| s.downloads[downloads_before..].to_vec()), ["fil_foley_2"]);

    // Editor side: the other clips are the very same clips; the foley lane holds exactly one clip, the new take, with its new trim.
    let ed = ed.lock().unwrap();
    for keep in [AMBIENCE, SLAM] {
        let was = before_clips.iter().find(|c| c.track_id == keep).unwrap();
        assert_eq!(ed.clips.iter().find(|c| c.track_id == keep).unwrap(), was, "{keep} is untouched");
    }
    let foley: Vec<_> = ed.clips.iter().filter(|c| c.track_id == FOLEY).collect();
    assert_eq!(foley.len(), 1);
    assert_eq!((foley[0].file_id.as_str(), foley[0].source_in), ("fil_foley_2", 0.1));
    // The transient stays on the contact (picture time 2.2 s of the video, 6.2 s on the sequence).
    let t = transients(&ed.render(8000, 14.0), 8000);
    assert!(t.iter().any(|t| near(*t, 6.2)), "{t:?}");
}

#[tokio::test]
async fn the_regenerate_call_redoes_one_track_and_downloads_one_file() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let sid = c.default_session();
    let before = c.sessions().timeline(&sid).await.unwrap();
    let take = c
        .regenerate(FOLEY)
        .chunk_id("chk_00000000000000000002")
        .prompt("a heavier step on wood")
        .mode(RegenerateMode::CustomPrompt)
        .send()
        .await
        .unwrap();
    let body = fake.with(|s| s.regenerated[0].clone());
    assert_eq!(body["track_id"], FOLEY);
    assert_eq!(body["chunk_id"], "chk_00000000000000000002");
    assert_eq!(body["prompt"], "a heavier step on wood");
    assert_eq!(body["mode"], "custom_prompt");
    assert!(body.get("options").is_none(), "regenerate takes no stream option");
    assert_eq!(take.files.len(), 1);
    assert_eq!(take.data["track_id"], FOLEY, "the track id is unchanged");
    let after = c.sessions().timeline(&sid).await.unwrap();
    let changed = after.changed_since(&before);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].file_id.as_deref(), Some(take.file().unwrap().file_id.as_str()));
    // Only that file is downloaded.
    let dir = cache();
    std::fs::create_dir_all(&dir).unwrap();
    c.falcore()
        .files()
        .download(&sid, &take.file().unwrap().file_id, dir.join("take.wav"), None)
        .await
        .unwrap();
    assert_eq!(fake.with(|s| s.downloads.clone()), [take.file().unwrap().file_id.clone()]);
    // A track the session does not have is a 404 from the server.
    let err = c.regenerate("trk_ffffffffffffffffffff").send().await.unwrap_err();
    assert!(err.to_string().to_lowercase().contains("timeline"), "{err}");
}

// ------------------------------------------------------------------------------------------------ reading the timeline with trim applied
#[test]
fn the_timeline_is_read_with_trim_start_applied() {
    let rows: Timeline = serde_json::from_value(fake_catalyst::timeline_json(&[
        fake_row(FOLEY, "fil_f", 2.0, 3.2, 0.3),
        fake_row(SLAM, "fil_s", 5.0, 6.0, 0.0),
    ]))
    .unwrap();
    let p = rows.placements();
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].start_seconds, p[0].source_in_seconds), (2.0, 0.3));
    assert!((p[0].duration_seconds - 1.2).abs() < 1e-9 && (p[0].end_seconds() - 3.2).abs() < 1e-9);

    // A foley file 1.5 s long with its transient 0.5 s in. Ignoring the trim lands it at 2.5 s; applying it lands it at 2.2 s.
    let rate = fake_catalyst::SAMPLE_RATE;
    let (_, samples) = {
        let dir = cache();
        let f = wav_file(&dir, "f.wav", 1.5, 0.5);
        read_wav(&f).unwrap()
    };
    let (_, slam) = {
        let f = wav_file(&cache(), "s.wav", 1.0, 0.1);
        read_wav(&f).unwrap()
    };
    let sources: HashMap<String, Vec<f32>> = [("fil_f".to_string(), samples), ("fil_s".to_string(), slam)].into();
    let mixed = mix::mix_mono(&p, &sources, rate, 8.0);
    let t = transients(&mixed, rate);
    assert_eq!(t.len(), 2);
    assert!(near(t[0], 2.2), "trim applied: {t:?}");
    assert!(near(t[1], 5.1));
    assert_eq!(mixed.len(), 8 * rate as usize);

    // The ffmpeg graph carries the same numbers as the Python SDK's.
    let graph = mix::ffmpeg_filter_graph(&p, true);
    assert!(graph.contains("[1:a]atrim=start=0.3:duration=1.2"), "{graph}");
    assert!(
        graph.contains("adelay=2000|2000[a1]") && graph.contains("[0:a][a1][a2]amix=inputs=3:normalize=0:duration=longest,apad[mix]"),
        "{graph}"
    );
    let layers: HashMap<String, PathBuf> = [("fil_f".to_string(), PathBuf::from("f.wav"))].into();
    let args = mix::ffmpeg_args("v.mp4".as_ref(), &rows, &layers, "out.mp4".as_ref(), false).unwrap();
    assert_eq!(args.iter().filter(|a| *a == "-i").count(), 2, "the video and the one downloaded layer");
    assert!(mix::ffmpeg_args("v.mp4".as_ref(), &rows, &HashMap::new(), "o.mp4".as_ref(), true).is_err());
}

fn fake_row(track: &'static str, file: &str, start: f64, end: f64, trim: f64) -> fake_catalyst::Row {
    fake_catalyst::Row {
        track_id: track,
        chunk_id: "chk_00000000000000000009",
        kind: "foley",
        file_id: file.into(),
        start,
        end,
        trim_start: trim,
        file_seconds: 1.5,
        onset: 0.5,
    }
}

// ------------------------------------------------------------------------------------------------ retries and timeouts
#[tokio::test]
async fn a_transient_chat_failure_is_retried_with_the_same_turn() {
    let fake = FakeCatalyst::start().await;
    fake.with(|s| s.fail_chat_times = 1);
    let c = Catalyst::builder().api_key(KEY).base_url(fake.uri()).max_retries(0).build().unwrap();
    let runner = c
        .tool_runner("sdk")
        .turn_retries(2)
        .editor_tool(editor::PLACE_SOUNDS, |_, _| async { ToolResult::ok(json!({})) });
    let env = runner.run(&c.default_session(), Some("Add sound design"), None, None, None).await.unwrap();
    assert_eq!(env.reply(), Some("All placed."));
    let chat = fake.with(|s| s.chat.clone());
    assert_eq!(chat[0], chat[1], "the retry repeats the same request");
}

#[tokio::test]
async fn a_slow_tool_is_answered_as_timed_out() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let runner = c
        .tool_runner("sdk")
        .tool_timeout(Duration::from_millis(50))
        .tool_full(editor::PLACE_SOUNDS, "d", json!({"type": "object"}), |_, _| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            ToolResult::ok(json!({}))
        });
    let env = runner.run(&c.default_session(), Some("Add sound design"), None, None, None).await.unwrap();
    assert_eq!(env.status, Status::Failed);
    let body = fake.with(|s| s.chat[1].clone());
    assert_eq!(body["client_tool_result"]["result"]["success"], false);
    assert!(body["client_tool_result"]["result"]["error"].as_str().unwrap().contains("timed out"));
}

#[tokio::test]
async fn bad_arguments_never_reach_the_editor() {
    let fake = FakeCatalyst::start().await;
    let c = catalyst(&fake);
    let ran = Arc::new(Mutex::new(0));
    let r = ran.clone();
    // A one-property schema the fake's placement call cannot satisfy (`items` must be a number here).
    let runner = c.tool_runner("sdk").validate_arguments(true).tool_full(
        editor::PLACE_SOUNDS,
        "d",
        json!({"type": "object", "properties": {"items": {"type": "number"}}, "required": ["nope"]}),
        move |_, _| {
            *r.lock().unwrap() += 1;
            async { ToolResult::ok(json!({})) }
        },
    );
    runner.run(&c.default_session(), Some("Add sound design"), None, None, None).await.unwrap();
    assert_eq!(*ran.lock().unwrap(), 0);
    let err = fake.with(|s| s.chat[1]["client_tool_result"]["result"]["error"].as_str().unwrap().to_string());
    assert!(err.starts_with("invalid arguments:") && err.contains("arguments.nope is required"), "{err}");
}

// ------------------------------------------------------------------------------------------------ pure pieces
#[test]
fn the_validator_knows_the_protocol_schemas() {
    let place = editor::tool(editor::PLACE_SOUNDS).unwrap();
    let schema = &place["input_schema"];
    let good = json!({"items": [{"track_id": "trk_a", "file_id": "fil_a", "kind": "foley", "start_seconds": 1.0}]});
    assert!(falcore::validate_tool_arguments(schema, &good).is_empty());
    let bad = json!({"items": [{"track_id": "trk_a", "file_id": "fil_a", "kind": "dialogue", "start_seconds": -1, "extra": 1}]});
    let problems = falcore::validate_tool_arguments(schema, &bad).join("; ");
    assert!(
        problems.contains("kind must be one of") && problems.contains("start_seconds must be at least 0") && problems.contains("extra is not an allowed"),
        "{problems}"
    );
    assert!(!falcore::validate_tool_arguments(schema, &json!({"items": []})).is_empty(), "minItems");
    let gain = editor::tool(editor::SET_GAIN).unwrap();
    assert!(!falcore::validate_tool_arguments(&gain["input_schema"], &json!({"track_ids": ["t"], "db": 99})).is_empty());
}

#[test]
fn typed_arguments_and_results_follow_the_contract() {
    let call: falcore::ToolCall = serde_json::from_value(json!({"tool_name": "editor_place_sounds", "tool_call_id": "t", "arguments": {"items": [
        {"track_id": "trk_a", "file_id": "fil_a", "kind": "hard_sfx", "start_seconds": 5.0}]}}))
    .unwrap();
    let args: editor::PlaceSoundsArgs = call.args().unwrap();
    let item: &PlaceItem = &args.items[0];
    assert_eq!(
        (item.kind, item.trim_start_seconds, item.gain_db, item.fade_out_seconds),
        (SoundKind::HardSfx, 0.0, 0.0, 0.0),
        "schema defaults"
    );
    assert!(call.args::<editor::SetGainArgs>().unwrap_err().contains("editor_place_sounds"));
    let duck: editor::DuckArgs = serde_json::from_value(json!({"under": "hard_sfx"})).unwrap();
    assert_eq!((duck.reduce_db, duck.fade_seconds), (10.0, 0.5));

    let none = editor::PlaceSoundsResult {
        failed: vec![editor::FailedSound {
            track_id: "t".into(),
            error: "download expired".into(),
        }],
        ..Default::default()
    };
    let r = none.summarise().into_tool_result();
    assert!(!r.success && r.error.as_deref() == Some("download expired") && r.data.is_some());
    let some = editor::PlaceSoundsResult {
        placed: vec![editor::PlacedSound {
            track_id: "t".into(),
            clip_id: "1".into(),
            sequence_start_seconds: 1.0,
            snapped_by_seconds: 0.0,
        }],
        ..Default::default()
    };
    assert!(some.summarise().into_tool_result().success, "success when at least one sound was placed");
    assert_eq!(ToolResult::ok(json!(5)).data, Some(json!({"value": 5})));
    assert_eq!(
        serde_json::to_value(ToolResult::skipped()).unwrap(),
        json!({"success": false, "error": "skipped: dependency failed"})
    );
}

#[test]
fn editor_context_geometry_maps_media_time_to_sequence_time() {
    let ctx = EditorContext {
        video_seconds: Some(10.0),
        timebase: Some(Timebase {
            fps_num: 24000,
            fps_den: 1001,
            drop_frame: false,
        }),
        sample_rate: Some(48000),
        video_clip: Some(VideoClip {
            clip_id: "87".into(),
            sequence_start_seconds: 4.0,
            source_in_seconds: 2.5,
            speed: 2.0,
            reverse: false,
        }),
        ..Default::default()
    };
    assert_eq!(ctx.media_to_sequence(4.5), 5.0);
    assert_eq!(ctx.sequence_to_media(5.0), 4.5);
    let rev = EditorContext {
        video_clip: Some(VideoClip {
            reverse: true,
            speed: 1.0,
            source_in_seconds: 0.0,
            ..ctx.video_clip.clone().unwrap()
        }),
        ..ctx.clone()
    };
    assert_eq!(rev.media_to_sequence(10.0), 4.0);
    assert!((rev.sequence_to_media(rev.media_to_sequence(3.0)) - 3.0).abs() < 1e-9);
    assert_eq!(EditorContext::default().media_to_sequence(7.0), 7.0);
    assert!((ctx.timebase.unwrap().fps() - 23.976).abs() < 0.001);
    let v = ctx.to_value();
    assert_eq!(v["video_clip"]["clip_id"], "87");
    assert!(v.get("marked_area").is_none() && v.get("clips").is_none(), "empty fields are left out");
    assert_eq!(serde_json::from_value::<EditorContext>(v).unwrap(), ctx);
}

#[test]
fn the_protocol_is_the_one_catalyst_publishes() {
    assert_eq!(
        editor::tools().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>(),
        editor::TOOL_NAMES
    );
    assert_eq!(editor::capabilities(), ToolCapabilities::multi_call(16));
    assert_eq!(editor::PROTOCOL_VERSION, "1.0.0");
    assert!(editor::tool("editor_nope").is_none());
}

// ------------------------------------------------------------------------------------------------ the example editor itself
fn item(track: &str, file: &str, kind: SoundKind, start: f64, trim: f64) -> PlaceItem {
    serde_json::from_value(
        json!({"track_id": track, "file_id": file, "kind": kind, "lane": format!("{}_lane", track), "start_seconds": start, "trim_start_seconds": trim}),
    )
    .unwrap()
}

#[test]
fn the_editor_undoes_trims_splits_renames_and_exports() {
    let dir = cache();
    let mut ed = SimpleEditor::new(8.0);
    ed.snap = true;
    let a = wav_file(&dir, "a.wav", 2.0, 0.5);
    let (placed, failed) = ed.place_all(vec![(item("trk_a", "fil_a", SoundKind::Foley, 1.0, 0.25), a.clone())]);
    assert!(failed.is_empty() && placed.len() == 1);
    // Frame-snapped: media 1.0 is 5.0 on the sequence, and the editor says how far it moved.
    assert!(placed[0].snapped_by_seconds > 0.0 && placed[0].snapped_by_seconds < 0.025, "{:?}", placed[0]);
    let clip = ed.clips[0].id.clone();

    let r = ed.dispatch("editor_split_clip", &json!({"clip_id": clip, "at_seconds": 2.0})).unwrap();
    assert!(r.success, "{r:?}");
    assert_eq!(ed.clips.len(), 2);
    assert!(
        (ed.clips[1].source_in - (0.25 + (ed.clips[1].start - ed.clips[0].start))).abs() < 1e-9,
        "the right half plays on from where the left stops"
    );
    assert!(!ed.dispatch("editor_split_clip", &json!({"clip_id": clip, "at_seconds": 99.0})).unwrap().success);

    let r = ed
        .dispatch("editor_trim_clip", &json!({"clip_id": ed.clips[1].id.clone(), "trim_start_seconds": 1.0}))
        .unwrap();
    assert!(r.success);
    assert_eq!(ed.clips[1].source_in, 1.0);
    assert!(
        ed.dispatch("editor_rename_track", &json!({"name": "trk_a_lane", "new_name": "Foley 1"}))
            .unwrap()
            .success
    );
    assert_eq!(ed.clips[0].lane, "Foley 1");
    let stems = ed.dispatch("editor_export_stems", &json!({})).unwrap().data.unwrap();
    assert_eq!(stems["stems"][0]["stem"], "Foley 1");
    assert_eq!(stems["stems"][0]["clips"].as_array().unwrap().len(), 2);
    assert!(!ed.dispatch("editor_add_track", &json!({"name": "Foley 1"})).unwrap().success);
    assert!(ed.dispatch("editor_nope", &json!({})).is_none());

    // set_gain/mute/duck then undo them step by step.
    assert!(
        ed.dispatch(editor::SET_GAIN, &json!({"track_ids": ["trk_a"], "db": -3.0, "mode": "adjust"}))
            .unwrap()
            .success
    );
    assert!(
        ed.dispatch(editor::MUTE_SOUNDS, &json!({"track_ids": ["trk_a"], "muted": true}))
            .unwrap()
            .success
    );
    assert!(ed.clips.iter().all(|c| c.muted && c.gain_db == -3.0));
    assert!(!ed.dispatch(editor::SET_GAIN, &json!({"track_ids": ["trk_none"], "db": 1.0})).unwrap().success);
    assert_eq!(
        ed.dispatch(editor::UNDO, &json!({"steps": 2})).unwrap().data.unwrap()["undone"],
        2,
        "a failed edit is not an undo step"
    );
    assert!(ed.clips.iter().all(|c| !c.muted && c.gain_db == 0.0));
    assert_eq!(ed.state().clips.len(), 2);
    assert_eq!(ed.state().timebase.unwrap().fps_num, 24000);
}

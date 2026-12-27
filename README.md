# falcore for Rust

The official Rust client for the Falcore API at `https://api.falcorelabs.com`: sound effects and ambience (**Wave**), music (**Composer**), and the agent that designs sound for video (**Chat**). Async (tokio and reqwest), rustls by default, no `unsafe`. Rust 1.80 or newer.

**Documentation:** the [`docs/`](docs/README.md) folder has the step-by-step [tutorial: build your first product](docs/first-product/README.md) (Rust, runnable, with an offline mock server), the [API contract](docs/api/contract-baseline.md), and [MCP setup](docs/mcp-setup.md). This README is the full reference.

```bash
cargo add falcore                 # add library to your project
cargo install falcore             # install the falcore CLI
```

```toml
[dependencies]
falcore = "0.2"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

```rust
use falcore::Catalyst;

#[tokio::main]
async fn main() -> falcore::Result<()> {
    let catalyst = Catalyst::new("fal_live_...")?;           // or Catalyst::from_env()? with FALCORE_API_KEY set

    let sound = catalyst.wave().generate("rain on a tin roof").duration(4.0).send().await?;
    catalyst.download(&sound).send().await?;                   // saves ./<file_id>.mp3

    let song = catalyst.composer().compose("calm piano").effort("low").send().await?;
    catalyst.download(song.master().unwrap()).to("song.mp3").send().await?;
    Ok(())
}
```

That is the whole first run. The API address is built in. You never create or pass a session id unless you want to.

**What you get:** nothing is printed. Two files appear in the folder you ran it from: one named after the sound's file id (for example `fil_005033c8d6174369a80df306.mp3`; the id differs on every call) and `song.mp3`. Both were produced by running this exact code with each SDK against a replay of a recorded production answer, and the result was the same in all three languages.

> **Use a `fal_test_` key while you build.** Every call is free and answers with a small canned sound, so your tests are fast and cost nothing. Switch to `fal_live_` when you ship.

Cargo features: `rustls` (default), `native-tls`, `ws` (WebSocket realtime).

**How the Rust API is shaped.** Every call is a *builder*: you start it (`generate`, `compose`, `download`, ...), chain optional settings, and finish with `.send().await` (wait for the answer), `.start().await` (run in the background, get a `Job`) or `.stream().await` (server-sent events). Required values are arguments; everything optional is a chained method.

## Contents

1. [Concepts you need once](#1-concepts-you-need-once)
2. [Create a client](#2-create-a-client)
3. [`wave().generate`](#3-wavegenerate)
4. [`composer().compose`](#4-composercompose)
5. [`chat().create`](#5-chatcreate)
   - [5b. Client tools](#5b-client-tools-and-sessions): let the agent act in your editor, per session
   - [5c. Sound design in an editor](#5c-sound-design-in-an-editor-multi-call-turns-the-editor-protocol): several calls per turn, the editor protocol, trim, one-stem follow-ups
6. [What you get back: `Generation`, `File`](#6-what-you-get-back)
7. [`download`, `url`, `download_all`](#7-download-url-and-download_all)
8. [`upload`](#8-upload)
9. [Background jobs](#9-background-jobs)
10. [Streaming](#10-streaming)
11. [Errors](#11-errors)
12. [Validation before the request](#12-validation-before-the-request)
13. [Retries, timeouts, idempotency](#13-retries-timeouts-idempotency)
14. [`WaveClient` and `ComposerClient` on their own](#14-waveclient-and-composerclient-on-their-own)
15. [`CatalystMcp`](#15-catalystmcp)
16. [Everything else on the client](#16-everything-else-on-the-client)
17. [Security](#17-security)
18. [Development](#18-development)

---

## 1. Concepts you need once

| Term | What it is | Why you care |
|---|---|---|
| **Session** | A private workspace on the server that holds everything you generate for one piece of work. | Files belong to a session, and continuing a conversation with the agent needs the same session. |
| **Default session** | `Catalyst` creates one (`sdk-<20 hex>`) when you build it and uses it for every call that does not set `.session_id(..)`. | You can ignore sessions entirely. Read it with `catalyst.default_session()`; switch with `catalyst.update_session_id("customer-42")?` or start a fresh one with `catalyst.new_session()`. |
| **Client tool** | A tool your editor or plugin can run for the agent, for example `place_clip`. | You describe it once with `Tool::new(..)`; the agent decides when to call it. Tools belong to a session. See [5b](#5b-client-tools-and-sessions). |
| **File** | One output (`fil_...`): a sound, a master, a stem, a video. | Returned in `result.files`. Each one remembers its session, so `catalyst.download(&file)` needs nothing else. |
| **Generation** | What `.send()` returns for wave, composer and chat. | Dereferences to the plain `Envelope` and adds `master()`, `file()`, `stems()`, `stem(role)`, `track_id(id)`. |
| **PLUMES** | The unit your balance is counted in. | `result.usage.plumes` is what the call cost. A failed call costs nothing. |
| **Request** | One call, identified by `request_id` (`req_...`). | Quote it when you contact support. Background jobs are followed by it. |

A `fal_live_` key charges your balance. A `fal_test_` key never does.

## 2. Create a client

```rust
Catalyst::new(api_key) -> Result<Catalyst>
Catalyst::from_env() -> Result<Catalyst>          // FALCORE_API_KEY, FALCORE_BASE_URL
Catalyst::builder()
    .api_key("fal_live_...")
    .client_id("sdk")
    .base_url("https://api.falcorelabs.com")
    .timeout(Duration::from_secs(60))
    .max_retries(2)
    .default_header("x-my-header", "value")
    .http_client(my_reqwest_client)
    .build() -> Result<Catalyst>
Catalyst::from_client(falcore_client) -> Catalyst
```

| Builder method | Default | What it does |
|---|---|---|
| `api_key(k)` | `$FALCORE_API_KEY` | Your key (`fal_live_...` or `fal_test_...`). If neither is set, `build()` returns `Error::Config`, before any request. |
| `client_id(id)` | `"sdk"` | The default name of your tool set (see [5b](#5b-client-tools-and-sessions)). |
| `base_url(u)` | `https://api.falcorelabs.com` (or `$FALCORE_BASE_URL`) | For staging or self-hosting only. A trailing `/` or `/v1` is accepted and removed, so `https://api.falcorelabs.com/v1/` works. |
| `timeout(d)` | 30 s reads, 10 min generation and streams | One timeout for every call. Can be overridden per call. |
| `max_retries(n)` | `2` | How many times a retryable failure is retried. `0` turns retries off. See [section 13](#13-retries-timeouts-idempotency). |
| `default_header(k, v)` | none | Extra header sent on every request. Can be repeated. |
| `http_client(c)` | a new `reqwest::Client` (connect timeout 5 s) | Your own client for proxies or custom TLS roots, or a test transport. |

`Catalyst` is cheap to clone (it shares the connection pool and the session) and is `Send + Sync`. It dereferences to the lower-level `Falcore` client, so every `Falcore` method (`usage()`, `sessions()`, `requests()`, ...) is also available directly.

| Method | What it does |
|---|---|
| `default_session()` | The default session id (`String`). |
| `set_default_session(id)` | Continue earlier work by making `id` the default. Returns an error if `id` is not a valid identifier. |
| `update_session_id(id)` | Makes `id` the default session (checked) and returns it. Use it to give each of your users or clients their own session. |
| `client_id()` / `set_client_id(id)` | The default tool-set name (`sdk`). |
| `new_session()` | Starts a fresh default session and returns its id. |
| `falcore()` | The lower-level client (calls take the session id first). |

## 3. `wave().generate`

Sound effects and ambience from a text description.

```rust
catalyst.wave().generate("a door slam in a stairwell")      // or .generate_many(vec![..])
    .model("wave-apex-v1")
    .steps(30)
    .guidance_scale(5.0)
    .duration(2.5)
    .session_id("my-project")
    .metadata(json!({"scene": 12}))
    .idempotency_key("my-key")
    .timeout(Duration::from_secs(120))
    .webhook("https://example.com/hook", "a-secret-of-16+chars")   // only with .start()
    .header("x-trace", "abc")
    .send().await?                // Result<Generation>
// or .start().await?  -> Result<Job>      or .stream().await? -> Result<EventStream>
```

| Part | Type | Default | Limits | What it does |
|---|---|---|---|---|
| `generate(prompt)` | `impl Into<String>` | **required** (one of the two forms) | 1 to 8000 characters | What the sound is. |
| `generate_many(prompts)` | `Vec<String>` | | 1 to 50 items, each 1 to 8000 characters | Several sounds in one call. One file is returned per prompt. |
| `.model(m)` | `&str` | `"wave-apex-v1"` | `wave-apex-v1` | The Wave model. `wave-apex-1` and `wave-apex` are accepted and sent as `wave-apex-v1`. Anything else is rejected locally with the list of valid names. |
| `.steps(n)` | `u32` | server default | 10 to 50 | Generation steps. More steps are slower and usually cleaner. |
| `.guidance_scale(g)` | `f64` | server default | 1 to 10 | How closely the sound follows the prompt. Higher is stricter. |
| `.duration(s)` | `f64` | server default | above 0, at most 300 seconds | Length of each sound. |
| `.session_id(id)` | `&str` | the client's default session | letters, digits, `. _ : -`; starts with a letter or digit; up to 160 characters | Which session the files belong to. |
| `.metadata(v)` | `serde_json::Value` | none | JSON | Your own data, kept with the request. |
| `.idempotency_key(k)` | `&str` | generated | | See [section 13](#13-retries-timeouts-idempotency). |
| `.timeout(d)` | `Duration` | 10 minutes | | Overrides the client timeout for this call. |
| `.webhook(url, secret)` | `&str`, `&str` | none | only with `.start()`; secret 16 to 256 characters | The server calls the URL when the job ends. A webhook with `.send()` is an error. |
| `.header(k, v)` | | none | | Header added to this call only. |
| `.send()` | | | | Wait for the answer: `Generation`. |
| `.start()` | | | | Run in the background: a [`Job`](#9-background-jobs). |
| `.stream()` | | | | Server-sent events: an [`EventStream`](#10-streaming). |

```rust
let sound = catalyst.wave().generate("rain").steps(30).duration(4.0).send().await?;
sound.file();                   // Option<&File>
sound.usage.plumes;             // what it cost

let many = catalyst.wave().generate_many(vec!["rain".into(), "thunder".into()]).duration(6.0).send().await?;
many.files.len();               // 2
```

## 4. `composer().compose`

Music from a text description. Returns a finished track (the **master**) and one **stem** per instrument.

```rust
catalyst.composer().compose("warm lo-fi, vinyl crackle, 80 bpm")
    .model("composer-omni-2.5")
    .effort("medium")
    .duration(60.0)
    .session_id("my-project")
    // .metadata(..) .idempotency_key(..) .timeout(..) .webhook(..) .header(..)  as in wave
    .send().await?
```

| Part | Type | Default | Limits | What it does |
|---|---|---|---|---|
| `compose(prompt)` | `impl Into<String>` | **required** | 1 to 8000 characters | The music you want: mood, genre, instruments, tempo. |
| `.model(m)` | `&str` | `"composer-omni-2.5"` | `composer-omni-2.5`, `composer-omni-2.0`, `wave-composer-omni-v1`, `wave-composer-pulse-v1` | The Composer model. `composer-omni-2.0` is served by 2.5. The legacy and pulse models are offered for compatibility. |
| `.effort(e)` | `&str` | server default (`low`) | `low`, `medium` (`mid` also accepted) | `medium` adds the symbolic note model and takes longer. |
| `.duration(s)` | `f64` | server default | above 0, at most 300 seconds | Target length. |
| `.session_id`, `.metadata`, `.idempotency_key`, `.timeout`, `.webhook`, `.header`, `.send`, `.start`, `.stream` | | | | Identical to [`wave().generate`](#3-wavegenerate). |

```rust
let song = catalyst.composer().compose("warm lo-fi").effort("medium").duration(60.0).send().await?;
song.master();                 // Option<&File>: the finished mp3 track
song.stems();                  // Vec<&File>: one MIDI part per instrument
song.stem("Grand Piano");      // Option<&File> (case does not matter)
song.data["bpm"];              // serde_json::Value
```

**About output formats.** `compose` has no `format` or `file_type` setting because the server decides what a composition is: an mp3 master plus MIDI stems. You choose the format when you *download*: `.format("wav")` (or `flac`, `ogg`). Stems download as `mid` by default, or can be rendered as audio.

## 5. `chat().create`

The agent. Describe what you want in words. With a `video_id` it designs sound for that video: it writes a plan, you approve or edit it, then it generates.

```rust
catalyst.chat().create("Make this scene feel tense")
    .video_id("vid_...")
    .session_id("my-project")
    .plan_markdown("# my edited plan ...")
    .client_id("my-editor")
    .editor_context(json!({"playhead": 12.0}))
    .client_tool_result(Some("call_1"), json!({"success": true, "data": {}}))
    // .metadata(..) .idempotency_key(..) .timeout(..) .webhook(..) .header(..)
    .send().await?
catalyst.chat().turn()          // a turn with no message (a plan edit or a tool answer)
```

| Part | What it does |
|---|---|
| `create(message)` | What you say to the agent (up to 8000 characters). |
| `.video_id(v)` | A video from [`upload`](#8-upload). Without one the agent works from text alone. |
| `.session_id(id)` | The conversation. Reuse it to continue; the default session is used otherwise. |
| `.plan_markdown(md)` | Your edited version of the plan the agent proposed. |
| `.client_id(id)` | Identifies your editor or app when you registered [client tools](#16-everything-else-on-the-client). |
| `.editor_context(v)` | Editor state (selection, playhead) the agent may use. |
| `.client_tool_result(id, result)` | The result of a tool call the agent asked your app to run. |
| Other settings | As in [`wave().generate`](#3-wavegenerate). |

`result.status == Status::NeedsInput` when the agent is waiting for you (a plan to approve, a video to upload). `result.reply()` is its text and `result.plan_markdown()` is the plan.

## 5b. Client tools and sessions

Let the agent act inside **your** editor or plugin (Premiere, Resolve, a DAW, your own app): you describe the tools your app can run, the agent decides when to use one, you run it and answer. Tools belong to a **session**, so each of your users or clients can have their own.

### Describe a tool

```rust
use falcore::{Param, Tool};

let place_clip = Tool::new("place_clip", "Place an audio file on the timeline")   // write the description for the agent
    .param(Param::string("file_id").description("The file to place").required())
    .param(Param::number("start").description("Start time in seconds").required())
    .param(Param::integer("track").description("Track number (default 1)"));
println!("{}", place_clip.to_definition()?);      // exactly the JSON that will be sent
```

```text
{"description":"Place an audio file on the timeline","input_schema":{"properties":{"file_id":{"description":"The file to place","type":"string"},"start":{"description":"Start time in seconds","type":"number"},"track":{"description":"Track number (default 1)","type":"integer"}},"required":["file_id","start"],"type":"object"},"name":"place_clip"}
```

(Rust prints the keys in alphabetical order; the content is what is sent.)

| `Tool` method | Meaning |
|---|---|
| `Tool::new(name, description)` | `name` is what the agent calls it (non-empty, unique in one registration); `description` is when to use it. |
| `.param(Param)` | Add an argument. No params means no arguments. |
| `.input_schema(Value)` | A ready-made JSON Schema instead of `.param(..)`. Not both. |

| `Param` | Meaning |
|---|---|
| `Param::string / number / integer / boolean / object (name)`, `Param::array(name, ParamType)`, `Param::new(name, ParamType)` | The argument and its JSON type. |
| `.description(text)` | What the argument is. |
| `.required()` | The agent must always give it. |
| `.one_of(vec![json!("a"), json!("b")])` | Restrict the value to a list. |
| `.default_value(json!(..))` | Documentation for the agent; the API does not fill it in. |

Mistakes (empty name, repeated names, both `.param` and `.input_schema`, `items` on a non-array) return a local `InvalidRequest` error before anything is sent.

### Register, list, delete

```rust
let catalyst = Catalyst::from_env()?;                                  // a session already exists

let result = catalyst.tools().register(&[place_clip]).send().await?;   // for the current session
println!("{:?} {}", result.accepted, result.client_id);               // ["place_clip"] sdk:sdk-9bb2aea682a34f7d815c

for tool in catalyst.tools().list().send().await? { println!("{} - {}", tool.name, tool.description); }
                                                                       // place_clip - Place an audio file on the timeline
catalyst.tools().list().all().send().await?;                           // every tool the account has registered
catalyst.tools().delete(&["place_clip"]).send().await?;                // remove by name
catalyst.tools().register(&[place_clip]).mode(falcore::ToolMode::Replace).send().await?;   // make these the whole set
```

| Call | Returns |
|---|---|
| `tools().register(&tools)` then `.client_id(..) .session_id(..) .mode(ToolMode::Upsert \| Replace \| Delete) .lenient()` and `.send().await?` | `ToolRegistration`: `accepted`, `rejected` (`{name, reason}` values), `client_id` (what was sent), `ok()`. |
| `tools().list()` then `.client_id(..) .session_id(..) .all()` and `.send().await?` | `Vec<RegisteredTool>`: `client_id`, `name`, `description`, `input_schema`, `updated_at`. |
| `tools().delete(&names)` then `.client_id(..) .session_id(..)` and `.send().await?` | `ToolRegistration` for the removed names. |
| `tools().scope_id(Option<&str>, Option<&str>)?` | The `<client>:<session>` identifier that is sent. |

By default a tool the API refuses is an error (code `TOOL_REJECTED`) naming each tool and the reason; `.lenient()` returns the result so you can read `rejected`. A refused tool is not stored. Listing is free. It needs a gateway that keeps a copy of registrations; on one that does not, `list()` returns an error that says so. Tools registered through the MCP `register_editor_tools` tool or a WebSocket message do not appear in `list()`.

### One session per user or per client

`catalyst.update_session_id(id)?` makes `id` the session every later call uses (it checks the id and returns it). A session is just an id you choose: letters, digits, `.`, `_`, `:`, `-`, up to 160 characters, starting with a letter or digit.

```rust
catalyst.update_session_id("customer-42")?;
catalyst.tools().register(&[place_clip, add_marker]).send().await?;
catalyst.update_session_id("customer-43")?;                            // another customer: nothing registered yet
println!("{}", catalyst.tools().list().send().await?.len());            // 0
```

Tools belong to the session they were registered in, so register again after switching if the new session should have them. `Catalyst` is cheap to clone and shares its session, so one client serving many users at once should not switch it; pass `.session_id(..)` on each call instead (`catalyst.tools().register(&[t]).session_id("customer-42")`, `catalyst.chat().create("..").session_id("customer-42").tools(true)`).

**What is sent.** The API stores tools per account and one `client_id`. To keep sessions apart the SDK sends `<client_id>:<session_id>` (default client `sdk`, so `sdk:customer-42`). Registering, listing, deleting and chatting all build it the same way; you will see it in `list()` results. If you call the HTTP API yourself, use the same form. Named tool sets inside one session: `.client_id("premiere")` on the calls, or `Catalyst::builder().client_id("premiere")` / `catalyst.set_client_id("premiere")?` for the default name. The whole identifier must fit in 160 characters.

### Let the agent use them

```rust
catalyst.chat().create("Put a whoosh at 2.5 seconds").tools(true).send().await?;     // this session's tools, default name
catalyst.chat().create("..").client_id("premiere").send().await?;                      // a named tool set
```

Without `.tools(true)` or `.client_id(..)`, no tools are offered. When the agent wants a tool it sends a `tool_call` event; you answer with `client_tool_result` on the next turn. **`catalyst.tool_runner()` does that loop for you:**

```rust
use falcore::{Catalyst, Param, Tool};
use serde_json::json;

let catalyst = Catalyst::from_env()?;
let runner = catalyst
    .tool_runner("sdk")
    .editor_context(|| json!({"playhead": 12.0}))
    .tool("place_clip", "Place an audio file on the timeline", place_clip.to_definition()?["input_schema"].clone(), |call| {
        Ok(json!({"track": 2, "offset": call.arguments["start"]}))              // runs in YOUR app; Err("reason") reports a failure
    });
let answer = runner.run(&catalyst.default_session(), Some("Put a whoosh at 2.5 seconds"), None, None, None).await?;
println!("{}", answer.reply().unwrap_or(""));
```

Output of `examples/client_tools.rs` against the local mock server (`docs/first-product/mock_server.py`; a real agent chooses its own words):

```text
session: sdk-9bb2aea682a34f7d815c
registered: ["place_clip"] as sdk:sdk-9bb2aea682a34f7d815c
listed: place_clip - Place an audio file on the timeline
agent asked for: place_clip {"file_id":"fil_demo","start":2.5}
agent says: Done, it is on the timeline.
tools in customer-42: 0
```

The runner registers your tools for the run's session (once per session, replacing the set), chats with them on, calls your function for every `tool_call`, sends back what it returns (`success: true`, `data`), reports an `Err` or an unknown tool as `success: false` with the message (the agent decides what next), and stops at `done` (or with an error after `max_turns`, default 25). Return a JSON object; anything else is wrapped as `{"value": ..}`. `editor_context` is a function whose result is sent with every turn. `tool_async(..)` takes an async handler. The last argument of `run` is a `VideoProvider` for when the agent needs a video. `runner.register()` registers for the client's current session; `runner.register_for(session)` for another. The runner from `Falcore::tool_runner` (no session) is unchanged.

## 5c. Sound design in an editor: multi-call turns, the editor protocol

Catalyst can ask your editor for **several tool calls in one turn** (place the sounds, set a gain, mark the cues, duck the music). Register with `capabilities` and the runner does the rest. A complete, runnable editor is in [`examples/sound_design_editor.rs`](examples/sound_design_editor.rs) (`cargo run --example sound_design_editor` plays a whole session offline against a scripted fake server).

```rust
use falcore::editor;   // the eleven protocol tools, typed arguments, EditorContext

let runner = catalyst.tool_runner("sdk")
    .multi_call(16)                                   // registers capabilities {multi_call: true, max_calls: 16}
    .validate_arguments(true)                         // a bad plan is an error result, the editor is never touched
    .tool_timeout(std::time::Duration::from_secs(120))
    .editor_state(|| my_editor.context())             // EditorContext: playhead, clips, timebase, sample_rate, video_clip
    .editor_tool(editor::PLACE_SOUNDS, |call, ctx| async move {
        let args: editor::PlaceSoundsArgs = match call.args() { Ok(a) => a, Err(e) => return falcore::ToolResult::failed(e) };
        let files = ctx.download_all(&call, "cache").await?;   // POST /v1/download + GET, per file in call.files
        // place each item at start_seconds, playing from trim_start_seconds ...
        editor::PlaceSoundsResult::default().summarise().into_tool_result()
    });
runner.run(&session, Some("Add sound design to my video"), None, None, Some(video_provider)).await?;
```

What the runner does for a batch of `tool_call`s (each has `batch_id`, 1-based `sequence`, `total` and `depends_on`):

| Step | Behaviour |
|---|---|
| Order | Runs the calls in `sequence` order, whatever order the frames arrived in. |
| Dependencies | A call whose `depends_on` call failed (or was itself skipped) is **not run**: it is answered `success: false, error: "skipped: dependency failed"`. |
| Answers | Every call is answered exactly once, in one `client_tool_results` array (`[{tool_call_id, result}]`). A single call still uses `client_tool_result`, as before. |
| Partial resume | `.answer_each(true)` sends one answer per request; the turn stays `needs_input` (the reply names the missing ids, nothing is sent again) and the runner carries on with the rest. By hand: `catalyst.chat().turn().client_tool_results(vec![ToolAnswer::new(Some(id), ToolResult::ok(..))])`. |
| Results | `ToolResult::ok(data)`, `::failed(msg)`, `::failed_with(msg, data)`, `::skipped()`. `success` is always a real boolean. For placement, `PlaceSoundsResult::into_tool_result()` applies the contract's rule: success when at least one sound was placed, per-sound failures in `failed`. |
| Failed turn | When any call failed, the stream ends with `status: "failed"` and a reply such as `3 placed, 1 failed`; `Envelope::status` is then `Status::Failed` (it used to read `Completed`). |
| Limits | `max_calls` is 1 to 64 (checked before sending). A tool can be up to 1000 per client; each `input_schema` up to 8 KB (the server decides). |

**Files and trim.** `tool_call.files` has ids and metadata, never a URL. `ToolContext::download(&file, dest)` / `download_all(&call, dir)` ask `POST /v1/download` for a short-lived link and fetch it. Times are *media seconds of the analysed video*; `EditorContext::media_to_sequence(t)` maps them with `video_clip` (start, source-in, speed, reverse). A placement item's `start_seconds` is where the **trimmed** clip begins, and `trim_start_seconds` is how much of the file's start to skip.

**Reading a timeline with the trim applied.** `Track` only parses `trim_start_seconds`; to place clips use `Timeline::placements()`, which returns each clip as "play `duration_seconds` from `source_in_seconds`, starting at `start_seconds`" (the Rust twin of the Python mixer). `mix::ffmpeg_args(..)` / `mix::ffmpeg_filter_graph(..)` build the same ffmpeg graph as the Python SDK (`atrim`, `adelay`, `amix`); `mix::mix_mono(..)` is a pure-Rust reference mix.

```rust
let timeline = catalyst.sessions().timeline(&session).await?;
for p in timeline.placements() { println!("{} at {:.3}s, from {:.3}s of the file, {:.3}s long", p.track_id, p.start_seconds, p.source_in_seconds, p.duration_seconds); }
```

**Change one stem, not all of them.** Ask in chat ("make the foley punchier": Catalyst redoes only that layer and sends one placement call) or call it directly:

```rust
let before = catalyst.sessions().timeline(&session).await?;
let take = catalyst.regenerate("trk_...").chunk_id("chk_...").prompt("a heavier step on wood").send().await?;   // one track; its id is unchanged
let after = catalyst.sessions().timeline(&session).await?;
for t in after.changed_since(&before) { /* download and swap only this file */ }
```

A lane's `trk_` id repeats across chunks (it names every clip of the lane), so name the `chunk_id` when the lane has several clips. Retries and timeouts: `.turn_retries(n)` and `.turn_timeout(d)` on the runner (a retried turn repeats the same request and idempotency key), `.tool_timeout(d)` for handlers; everything else is in [section 13](#13-retries-timeouts-idempotency).

## 6. What you get back

### `Generation`

`.send()` returns a `Generation`. It dereferences to `Envelope`, so `result.files`, `result.data`, `result.usage`, `result.request_id`, `result.session_id` and `result.status` work directly.

| Member | Type | Meaning |
|---|---|---|
| `.request_id` | `String` | `req_...`. Quote it to support. |
| `.session_id` | `Option<String>` | The session the files are in. |
| `.status` | `Status` | `Completed`, `NeedsInput`, `Queued`, `Running`, `Failed`, `Cancelled`. |
| `.data` | `serde_json::Value` | Route-specific result. For music: `genre`, `mood`, `bpm`, `key`, `effort`, `message`. For sounds: `count`, `requested`, `failed`. |
| `.files` | `Vec<File>` | Every file produced. |
| `.usage` | `Usage` | `.plumes` charged and `.pricing_version`. |
| `.file()` | `Option<&File>` | The main file: the master of a composition, otherwise the first file. |
| `.master()` | `Option<&File>` | The finished track (role `master`); for a single sound, that sound. |
| `.stems()` | `Vec<&File>` | Files whose kind is `stem`. |
| `.stem(role)` | `Option<&File>` | One stem by instrument name. |
| `.track_id(id)` | `async -> Result<File>` | The file behind a timeline track id (`trk_...`). Makes one free call to read the session timeline. An unknown track is an `InvalidRequest` error. |
| `.download()` | `DownloadRequest` | `catalyst.download(self)`. |
| `.reply()`, `.plan_markdown()` | `Option<&str>` | Chat helpers (on the envelope). |
| `.into_envelope()` | `Envelope` | The plain answer. |

### `File`

| Field | Type | Meaning |
|---|---|---|
| `file_id` | `String` | `fil_...` |
| `kind` | `String` | `audio`, `stem` or `video` |
| `role` | `Option<String>` | `master`, `sound`, or an instrument name for a stem |
| `format` | `Option<String>` | The stored format (`mp3`, `wav`, `mid`, `mp4`) |
| `duration`, `size_bytes` | `Option<_>` | When the server knows them |
| `plumes` | `i64` | What this file cost |
| `expires_at` | `Option<String>` | When the stored file is removed |
| `session_id` | `Option<String>` | Filled in by the SDK |

The model structs are `#[non_exhaustive]` so new fields never break your build.

## 7. `download`, `url` and `download_all`

### `download`

```rust
catalyst.download(target)                 // &File | &Generation | &str | String | (&str file_id, &str session_id)
    .to("out/song.wav")                   // file path or folder
    .format("wav")
    .session_id("my-project")
    .overwrite(false)
    .expires_in(3600)
    .expiry_date("2026-12-31T00:00:00Z")
    .disposition("inline")
    .on_progress(|done, total| println!("{done}/{total}"))
    .send().await?                        // Result<PathBuf>
// or .bytes().await? -> Result<Bytes>      or .link().await? -> Result<DownloadLink>
```

| Part | Default | What it does |
|---|---|---|
| `download(target)` | **required** | What to download: a `&File`, a `&Generation` (its main file), a file id (`&str` or `String`), or `(file_id, session_id)`. |
| `.to(dest)` | current folder | Where to write. A **file path** is used exactly. A **folder** keeps the name `<file_id>.<format>`. Nothing means `./<file_id>.<format>`. The parent folder must exist. The data is written to `<name>.part` and renamed when complete, so an interrupted download never leaves a half-written file under the real name. |
| `.format(f)` | `"mp3"` | `mp3`, `wav`, `flac`, `ogg`, `mid` or `midi` (stems), `mp4` (video). A leading dot and capitals are tolerated (`.MP3`). A video downloads in its own format unless you ask. Anything else is rejected before any request. |
| `.session_id(id)` | the file's own session | Which session holds the file. **Required** when `target` is a plain file id the SDK has not returned. |
| `.overwrite(bool)` | `true` | `false` returns `Error::Io` with kind `AlreadyExists` if `dest` exists, and leaves it untouched. |
| `.expires_in(s)` | server default (30 days) | How long the signed link lives, in seconds: above 0, at most one year. |
| `.expiry_date(d)` | none | The link expires at this moment instead: ISO 8601 or epoch seconds. |
| `.disposition(d)` | `"attachment"` | `attachment` or `inline`. Matters only if the link is opened in a browser. |
| `.on_progress(f)` | none | `Fn(done_bytes, total_bytes)`; `total` is 0 when the server does not say. |
| `.send()` | | Write the file; returns the path. |
| `.bytes()` | | Return the bytes instead of writing a file. |
| `.link()` | | Return only the signed link (`DownloadLink { url, expires_at }`). **It needs no key, so anyone who has it can fetch the file until it expires.** Treat it like a password. |

**Which session is used.** The API finds a file by its session, so a download always needs one. The SDK fills it in whenever it can be sure: a `File` (or `Generation`) returned by this SDK carries its session, including files from a finished background job, and a file id this client has returned is remembered. For any other file id (from another program, an older run, a database) **`.session_id(..)` is required**. The SDK never guesses: without it, the call returns an `InvalidRequest` error (field `session_id`) before any request is sent.

`catalyst.url(target)` is the same builder, named for its purpose: `catalyst.url(&file).session_id("s").link().await?`.

### `download_all`

```rust
catalyst.download_all(&song, "out/")      // folder is created if missing
    .stems(true)                          // default true
    .format("mp3")                        // main file, default mp3
    .stem_format("mid")                   // default mid; "mp3" or "wav" for rendered audio
    .overwrite(true)
    .session_id("s").expires_in(3600).expiry_date("..").disposition("attachment").on_progress(|d, t| ..)
    .send().await?                        // Result<Vec<(String, PathBuf)>>: ("master", path), ("Grand Piano", path), ...
```

## 8. `upload`

Upload a video so the agent can score it.

```rust
let up = catalyst.upload("clip.mp4")
    .session_id("my-project")
    .filename("clip.mp4")
    .auto_delete_days(7)
    .multipart(false)
    .concurrency(3)
    .on_progress(|done, total| println!("{done}/{total}"))
    .send().await?;                       // Result<Envelope>
let video_id = up.data["video_id"].as_str().unwrap();
```

| Part | Default | What it does |
|---|---|---|
| `upload(path)` | **required** | Path to an MP4. |
| `.session_id(id)` | default session | The session the video joins. |
| `.filename(n)` | the file's name | Name stored with the video. |
| `.auto_delete_days(d)` | server default | Delete the video after this many days. |
| `.multipart(bool)` | automatic | `true` or `false` forces parts or one request; otherwise chosen by size. |
| `.concurrency(n)` | `3` | How many 16 MiB parts go up at once (multipart only). |
| `.on_progress(f)` | none | `Fn(done_bytes, total_bytes)`. |

A file up to about 90 MB goes in one request. A bigger one goes up in resumable 16 MiB parts, each verified by SHA-256; if it is interrupted, `catalyst.uploads().resume(..)` sends only what is missing. For bytes held in memory use `catalyst.uploads().create_bytes(session, bytes, filename, UploadOptions::default())`.

## 9. Background jobs

Use `.start()` instead of `.send()`. It returns a `Job` immediately and the work continues on the server.

```rust
let mut job = catalyst.composer().compose("epic orchestral build").duration(120.0).start().await?;

job.request_id;                                            // "req_..."
job.status();                                              // Status
let env = job.wait(Duration::from_secs(600)).await?;       // long-polls; Err carries the request's own error
job.get(Some(10)).await?;                                  // one poll; Some(n) long-polls up to n seconds
job.cancel().await?;
let frames = job.collect_events().await?;                  // replays events; resumes after a dropped connection
```

| `Job` method | What it does |
|---|---|
| `wait(timeout)` | Waits for `Completed` or `NeedsInput`. A failed request returns its own error (`QuotaExceeded`, `JobFailed`, ...), a cancelled one returns `Error::JobCancelled`, and running out of `timeout` returns `Error::JobTimeout` (the job keeps running). |
| `wait_with(timeout, on_progress)` | Same, calling `on_progress(&Envelope)` after each poll. |
| `get(wait_seconds)` | Fetch the current state. |
| `cancel()` | Ask the server to stop. |
| `events(after)` / `collect_events()` | Iterate or collect events, resuming after a drop. |

`env.files` holds the results. Each file carries its session, so `catalyst.download(&env.files[0])` works as is.

**Webhook instead of waiting.** Pass `.webhook(url, secret)` with `.start()`. The server POSTs the result when done. Check every delivery before trusting it:

```rust
// verify_webhook(payload: &[u8], signature: &str, secret: &str, tolerance_seconds: Option<u64>) -> Result<Value>
match falcore::verify_webhook(raw_body, signature_header, secret, None) {
    Ok(event) => { /* trust it */ }
    Err(falcore::Error::WebhookVerification(why)) => { /* answer 400 and ignore: why says what was wrong */ }
    Err(other) => return Err(other),
}
```

`payload` must be the raw body bytes. The default tolerance is 300 seconds.

## 10. Streaming

`.stream()` returns an `EventStream` of typed frames.

```rust
use futures_util::StreamExt;

let mut stream = catalyst.chat().create("Hello").stream().await?;
while let Some(frame) = stream.next().await {
    let frame = frame?;
    println!("{} {:?}", frame.event, frame.data);
}
let final_answer = stream.get_final().await?;    // the same envelope a normal call returns
```

Frame events: `started`, `progress`, `narration`, `message`, `plan`, `sound`, `file`, `tool_call`, `needs_video`, `usage`, `done`, `error`, `cancelled`. A stream is never silently repeated: if the connection drops, resume with `catalyst.requests().events(request_id, Some(last_event_id))`.

## 11. Errors

Every call returns `falcore::Result<T>` (`Result<T, falcore::Error>`). `Error` is `#[non_exhaustive]`.

| `Error` variant | When |
|---|---|
| `Config(String)` | No API key, or a bad setting, at construction. |
| `Connection(String)` | Could not reach the server. Safe to retry. |
| `Timeout` | No answer in time. |
| `Api(Box<ApiError>)` | The server answered with an error (or a local check failed: [section 12](#12-validation-before-the-request)). |
| `JobCancelled(String)`, `JobTimeout { .. }` | A background request was cancelled, or did not finish in time. |
| `WebhookVerification(&str)` | A webhook failed verification. |
| `InvalidParameter(String)` | A combination the builder cannot send (for example a webhook with `.send()`). |
| `Io(std::io::Error)` | Disk problems from `download` and `upload` (including `AlreadyExists`). |
| `Decode(String)` | The server answered with a body the SDK cannot read. |

`ApiError` fields: `kind`, `status`, `code`, `message`, `retryable`, `request_id`, `details`, `retry_after`. `ErrorKind` is one of `InvalidRequest` (400/422), `Authentication` (401), `QuotaExceeded` (402, never retried), `PermissionDenied` (403), `NotFound`, `Conflict` (409), `PayloadTooLarge`, `RateLimit` (429), `InternalServer` (5xx), `Upstream`, `JobFailed`, `Other`. **Branch on `code` or `kind`, never on `message`.**

```rust
use falcore::{Error, ErrorKind};

match catalyst.composer().compose("calm piano").send().await {
    Ok(song) => { /* ... */ }
    Err(e) => match e.api().map(|a| (&a.kind, a)) {
        Some((ErrorKind::InvalidRequest, a)) => eprintln!("fix the request: {:?}", a.details),   // also local checks
        Some((ErrorKind::Authentication, a)) => eprintln!("check your key: {:?}", a.code),       // UNAUTHORIZED / KEY_EXPIRED
        Some((ErrorKind::QuotaExceeded, a)) => eprintln!("out of plumes: {:?}", a.details),
        Some((ErrorKind::RateLimit, a)) => eprintln!("slow down for {:?}", a.retry_after),
        Some((_, a)) => eprintln!("{} {:?} {:?}", a, a.code, a.request_id),
        None if matches!(e, Error::Connection(_) | Error::Timeout) => eprintln!("network problem; safe to retry"),
        None => return Err(e),
    },
}
```

A key never appears in an error message or `Debug` output.

## 12. Validation before the request

The SDK checks the live API's own limits first, so a typo is a clear local error: `Error::Api` with kind `InvalidRequest`, status 422, code `INVALID_REQUEST` and `details = [{"field", "message", "client_side": true}]`. **No request is sent and nothing is charged.** The checks run when you call `.send()`, `.start()` or `.stream()`.

| Field | Rule |
|---|---|
| `prompt` | 1 to 8000 characters, not blank; one of `prompt` or `prompts` for wave |
| `prompts` | 1 to 50 items |
| `model` | one of the lists in sections 3 and 4 (aliases mapped) |
| `effort` | `low` or `medium` (`mid` mapped) |
| `steps` | 10 to 50 |
| `guidance_scale` | 1 to 10 |
| `duration` | above 0, at most 300 |
| `session_id`, `file_id`, `video_id` | `^[A-Za-z0-9][A-Za-z0-9._:-]{0,159}$` (`falcore::is_identifier`) |
| `format` | `mp3 wav flac ogg mid midi mp4` |
| `expires_in` | above 0, at most 365 days |
| `disposition` | `attachment` or `inline` |

If the server one day allows more than the SDK does, the server is still the judge: the SDK only stops requests it knows would be refused.

## 13. Retries, timeouts, idempotency

- **What is retried:** connection errors, `408`, `409` when the server says it is retryable, `429` (the `Retry-After` header is honoured) and `5xx`. Waits start at 0.5 s and double up to 8 s, with jitter, up to `max_retries` (default 2). A `Retry-After` longer than 120 s is not waited for: the error is returned.
- **Never retried:** `QuotaExceeded` and every other `4xx`.
- **Idempotency:** every generating POST carries an `Idempotency-Key` that is reused across the SDK's own retries, so a retry never creates a second job or a second charge. Set your own with `.idempotency_key(..)`. Reusing a key with a *different* request returns `Conflict`.
- **Timeouts:** connect 5 s, reads 30 s, generation and streams 10 minutes. Override per client (`.timeout(..)`) or per call.
- **Raw details:** `.send_with_response()` on the lower-level builders returns `ApiResponse<Envelope>` with `status`, `headers`, `request_id`, `idempotent_replayed()` and `rate_limit_remaining()`.

## 14. `WaveClient` and `ComposerClient` on their own

If you only need one product. (In Rust the names `Wave` and `Composer` belong to the lower-level API areas, so the standalone clients are `WaveClient` and `ComposerClient`.)

```rust
use falcore::{ComposerClient, WaveClient};

let wave = WaveClient::new("fal_live_...")?;               // or WaveClient::from_env()?
let sound = wave.generate("rain on a tin roof").duration(4.0).send().await?;
wave.download(&sound).send().await?;
wave.upload("clip.mp4").send().await?;

let composer = ComposerClient::new("fal_live_...")?;
let song = composer.compose("calm piano").effort("low").send().await?;
composer.download(song.master().unwrap()).send().await?;
```

They take the same builders as `Catalyst` and each keeps its own session (`.session_id()`). The inner `Catalyst` is public as `.catalyst` if you need anything else.

## 15. `CatalystMcp`

The Falcore MCP server lets AI tools (Claude, Cursor, VS Code, Windsurf) call Falcore directly. It is deliberately not called `mcp`, so it never collides with an MCP library you already use.

```rust
use falcore::{CatalystMcp, McpClient};
use serde_json::json;

let mcp = CatalystMcp::new("fal_live_...")                // or CatalystMcp::from_env()?
    .url("https://api.falcorelabs.com/mcp")
    .timeout(std::time::Duration::from_secs(60));

println!("{}", CatalystMcp::config(McpClient::ClaudeCode));   // ClaudeCode | ClaudeDesktop | Cursor | Vscode | Windsurf | Stdio
let tools = mcp.tools().await?;                               // Vec<Value>
let result = mcp.call("get_usage", json!({})).await?;        // {"content": [...], "isError": ...}
```

| Member | What it does |
|---|---|
| `CatalystMcp::new(key)` / `from_env()` | Reads `FALCORE_API_KEY` for `from_env`. |
| `.url(u)`, `.timeout(d)` | Change the endpoint (default `https://api.falcorelabs.com/mcp`) or the per-call timeout (default 60 s). |
| `CatalystMcp::config(client)` | Associated function. Setup text for an AI tool. It refers to `$FALCORE_API_KEY` and never contains your key. `"vscode".parse::<McpClient>()` converts the names used in the docs (`claude-code`, `claude-desktop`, `cursor`, `vscode`, `windsurf`, `stdio`); an unknown name is an `InvalidRequest` error. |
| `.tools()` | The server's tool list. |
| `.call(name, arguments)` | Run a tool. |

Fourteen tools exist: `chat`, `generate_sound`, `compose_music`, `upload_video`, `score_video`, `approve_plan`, `edit_plan`, `get_session`, `get_file_url`, `regenerate_layer`, `register_editor_tools`, `get_request`, `cancel_request`, `get_usage`. For an editor that cannot speak HTTP MCP, run the bridge: `FALCORE_API_KEY=... npx -y @falcore/mcp`.

## 16. Everything else on the client

All of these are on `Catalyst` (through `Deref` to `Falcore`).

| Call | Purpose |
|---|---|
| `catalyst.usage().get()` | Balance (`plumes.remaining`), this month's use, limits and prices. Free, and works at a zero balance. |
| `catalyst.sessions().fetch(session_id)` / `.timeline(session_id)` | A session's timeline, files and videos; the sounds on the timeline with stable `trk_` and `chk_` ids. |
| `catalyst.assets().regenerate(session, track_id)` | Redo one sound. Builder: `.chunk_id(..) .mode("improve_prompt" \| "vary_params" \| "custom_prompt") .client_id(..)`, then `.send()` or `.start()`. |
| `catalyst.tools().register(&tools)` | Tell the agent which editor tools you can run, for a session. Also `.list()`, `.delete(&names)`, `.scope_id(..)`. The raw, session-less call is `catalyst.falcore().tools().register(client_id, defs, mode)`. See [5b](#5b-client-tools-and-sessions). |
| `catalyst.requests().get / cancel / events / list / all` | Follow any request. `list(session_id, status, limit, cursor)` pages; `all(session_id, status)` follows the cursor. |
| `catalyst.tokens().create(ttl_seconds, scopes, origin)` | A 30 to 600 second token for a browser. Create it on your server; never ship your key to a page. |
| `catalyst.webhooks().set(url) / get() / delete()` | The account-wide webhook. |
| `catalyst.realtime().connect(session_id)` | WebSocket chat (feature `ws`). |
| `catalyst.sound_design().score_video(path, ScoreOptions)` | Upload, plan, approve, generate and download, in one call. |
| `catalyst.tool_runner(client_id)` | Answer the agent's tool calls from your editor, one or many per turn ([5c](#5c-sound-design-in-an-editor-multi-call-turns-the-editor-protocol)). |
| `catalyst.regenerate(track_id)` | Redo one sound of a session. |
| `falcore::editor` | The editor protocol: tool definitions, typed arguments and results, `EditorContext`. |
| `falcore::mix`, `Timeline::placements()` | Read a timeline with `trim_start_seconds` applied. |
| `catalyst.uploads()` / `catalyst.files()` | The lower-level upload and download calls (these take the session id first). |

The lower-level API, where every call takes the session id first (`client.wave().generate("session", "prompt")`), keeps working exactly as before through `catalyst.falcore()` or a plain `Falcore` client.

## Helpers (editor tools, realtime, scoring)

```rust
// upload -> plan -> approve -> generate -> download every layer
let result = catalyst.sound_design().score_video("clip.mp4", falcore::ScoreOptions {
    prompt: "Ambient city night with footsteps".into(),
    approve: falcore::Approve::With(std::sync::Arc::new(|plan| { println!("{plan}"); falcore::Decision::Proceed })),   // Auto | Never | With(..)
    out_dir: Some("sounds".into()),
    ..Default::default()
}).await?;

// let the agent drive your editor
let runner = catalyst.tool_runner("premiere")
    .editor_context(|| serde_json::json!({"playhead": 12.0}))
    .tool("place_clip", "Place a clip", serde_json::json!({"type": "object"}), |call| Ok(serde_json::json!({"track": 2, "offset": call.arguments["start"]})));
runner.register().await?;                    // from catalyst.tool_runner: for the client's current session
runner.run(&catalyst.default_session(), Some("Put a whoosh at 2.5 seconds"), None, None, None).await?;
```
Realtime (feature `ws`): `let mut conn = catalyst.realtime().connect("session").await?; conn.send_chat("hello", json!({})).await?; while let Some(frame) = conn.recv().await? { .. }`.

## 17. Security

- Your key is never logged and never appears in an error or `Debug` output.
- Signed download links need no key: do not paste them in public places.
- Verify every webhook with `verify_webhook` before acting on it.

Report a vulnerability as described in [`SECURITY.md`](SECURITY.md).

## 18. Development
Recorded fixtures live in [`docs/fixtures`](docs/fixtures); the API contract in [`docs/api`](docs/api).

```bash
cargo fmt --check && cargo clippy --all-targets --features ws -- -D warnings && cargo test --features ws
FALCORE_LIVE=1 FALCORE_API_KEY=fal_test_... cargo test --test live
```

## Before you ship

> [!IMPORTANT] Production checklist
> - Use a `fal_live_` key only on your server, from an environment variable.
> - Give every billed call an idempotency key (the SDK does this for you) so a retry never bills twice.
> - Put music and video sound design in background requests and use a webhook or the job's wait.
> - Handle the quota and rate-limit errors; never retry quota errors.
> - Pin an exact version of `falcore` in `Cargo.toml`: the SDK is 0.x and its surface can change between minor versions.

> [!WARNING] Never embed a live key in a binary you distribute.

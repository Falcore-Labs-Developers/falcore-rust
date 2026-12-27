# Changelog

## Unreleased

- **Several tool calls per turn (editor protocol v1).** `ToolCall` now carries `batch_id`, `sequence`, `total` and `depends_on`. `ClientToolRunner` runs a batch in `sequence` order, answers every call exactly once in one `client_tool_results` array (a single call still uses `client_tool_result`), and answers a dependent of a failed call `skipped: dependency failed` without running it. `.answer_each(true)` resumes partially. New: `.multi_call(n)` / `.capabilities(..)` (registered as `capabilities {multi_call, max_calls}`), `.validate_arguments(..)`, `.tool_timeout(..)`, `.turn_timeout(..)`, `.turn_retries(..)`, `.tool_full(..)`, `.editor_tool(..)`, `.editor_state(..)`, `ToolContext` (`download`, `download_all`), `ToolCapabilities`, `ToolResult`, `ToolAnswer`, `Tool::from_definition`, `RegisterTools::capabilities`, `Tools::register_with`, `ChatRequest::client_tool_results` / `editor_state`, `Envelope::pending_client_actions`.
- **`falcore::editor`**: Catalyst's eleven editor tools (`editor_place_sounds`, `editor_set_gain`, ...) embedded unchanged from `editor-protocol-v1.schema.json`, with typed arguments and results and a typed `EditorContext` (timebase, sample rate, video clip geometry, `media_to_sequence`).
- **`Timeline::placements()` and `falcore::mix`** read a timeline with `trim_start_seconds` applied (ffmpeg arguments like the Python SDK's, plus a pure-Rust reference mix). `Timeline::changed_since(&old)` names the tracks whose sound changed.
- **`catalyst.regenerate(track_id)`** redoes one sound (`chunk_id`, `mode`, `prompt`); `GenerateBuilder::{prompt, max_retries, client_tool_results}`.
- **Fix:** a stream that ends `done` with `status: "failed"` (client-tool calls failed) now reads `Status::Failed` instead of `Completed`.
- New example `examples/sound_design_editor.rs` (an in-memory sound-design editor) and tests with a scripted fake Catalyst (`tests/editor_flow.rs`, `tests/support/fake_catalyst.rs`).

- **Client tools, per session.** `Tool` and `Param` describe a tool without hand-written JSON Schema. `catalyst.tools().register(&tools)`, `.list()`, `.delete(&names)` and `.scope_id(..)` work on the `Catalyst` client; tools belong to the session they are registered in (the SDK sends `<client_id>:<session_id>`). The raw call stays at `catalyst.falcore().tools().register(client_id, defs, mode)`. A refused tool is an error (code `TOOL_REJECTED`) unless `.lenient()`.
- **`catalyst.update_session_id(id)`** switches the default session, checked. `Catalyst::builder().client_id(..)` / `set_client_id(..)` set the default tool-set name (`sdk`).
- **`catalyst.chat().create(..)`** takes `.tools(true)` or `.client_id("name")` to let the agent use this session's tools.
- **`catalyst.tool_runner("name")`** registers for the session each `run` belongs to; `register()` uses the client's current session and `register_for(session)` another. `Falcore::tool_runner` is unchanged.
- `tools().list()` needs a gateway that keeps a copy of registrations and says so when it does not.

## 0.2.0

- **`Catalyst`**: the new front door. `catalyst.wave().generate("rain").send()`, `catalyst.composer().compose("calm piano").send()`, `catalyst.chat().create("..").send()`, `catalyst.download(&file).send()`, `catalyst.upload("clip.mp4").send()`. The session id is optional on generating calls (a private default session is created and reused); `Falcore` is unchanged and `Catalyst` dereferences to it.
- **`Generation`** results with `master()`, `file()`, `stems()`, `stem(role)`, `track_id(id)`; every `File` now carries its `session_id`.
- **Downloading** is a builder with `format` (default `mp3`), `to`, `overwrite`, `expires_in`, `expiry_date`, `disposition`, `on_progress`, plus `.bytes()` and `.link()`; new `download_all`. A bare file id needs `.session_id(..)`; the SDK never guesses a session for it.
- **Checks before sending**: models (with `wave-apex-1` mapped to `wave-apex-v1`), `effort`, `steps`, `guidance_scale`, `duration`, prompts, ids, formats and link options fail locally as an `InvalidRequest` error and cost nothing.
- **`CatalystMcp`**: setup text for AI tools, and `tools()` / `call()` against the Falcore MCP server. `WaveClient` and `ComposerClient` for one product only.
- The base URL accepts a trailing `/v1`.

## 0.1.0
First release: wave, composer, chat (stream, background), assets, uploads (single and resumable), files, sessions, requests, tools, usage, tokens, webhooks; typed errors; retries with idempotency keys; SSE decoder; `verify_webhook`.

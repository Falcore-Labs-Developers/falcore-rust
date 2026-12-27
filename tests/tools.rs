use falcore::{scope_id, Catalyst, ErrorKind, Param, ParamType, Tool, ToolMode};
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "fal_live_SECRETSECRETSECRET1234567890";

fn json_resp(body: Value, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(body)
        .insert_header("x-request-id", "req_0123456789abcdef0123")
}
fn catalyst(server: &MockServer) -> Catalyst {
    Catalyst::builder().api_key(KEY).base_url(server.uri()).max_retries(0).build().unwrap()
}
fn accepted(names: &[&str], rejected: Value) -> ResponseTemplate {
    json_resp(json!({"success": true, "accepted": names, "rejected": rejected}), 200)
}
async fn last_body(server: &MockServer) -> Value {
    serde_json::from_slice(&server.received_requests().await.unwrap().last().unwrap().body).unwrap()
}
fn frame(event: &str, data: Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        json!({"event": event, "request_id": "req_x", "session_id": "s", "data": data})
    )
}
fn place() -> Tool {
    Tool::new("place_clip", "Place a clip")
        .param(Param::string("file_id").description("The file").required())
        .param(Param::number("start").description("Seconds").required())
        .param(Param::integer("track"))
}

// ------------------------------------------------------------------ describing a tool
#[test]
fn a_tool_becomes_the_json_the_api_expects() {
    assert_eq!(
        place().to_definition().unwrap(),
        json!({
            "name": "place_clip",
            "description": "Place a clip",
            "input_schema": {
                "type": "object",
                "properties": {"file_id": {"type": "string", "description": "The file"}, "start": {"type": "number", "description": "Seconds"}, "track": {"type": "integer"}},
                "required": ["file_id", "start"]
            }
        })
    );
}

#[test]
fn arrays_enums_defaults_a_ready_made_schema_and_no_params() {
    let t = Tool::new("x", "d")
        .param(Param::array("ids", ParamType::String))
        .param(Param::string("mode").one_of(vec![json!("a"), json!("b")]).default_value(json!("a")));
    let props = &t.to_definition().unwrap()["input_schema"]["properties"];
    assert_eq!(props["ids"], json!({"type": "array", "items": {"type": "string"}}));
    assert_eq!(props["mode"], json!({"type": "string", "enum": ["a", "b"], "default": "a"}));
    let raw = json!({"type": "object", "properties": {"q": {"type": "string"}}});
    assert_eq!(Tool::new("y", "d").input_schema(raw.clone()).to_definition().unwrap()["input_schema"], raw);
    assert_eq!(
        Tool::new("ping", "Ping").to_definition().unwrap()["input_schema"],
        json!({"type": "object", "properties": {}})
    );
}

#[test]
fn mistakes_in_a_tool_are_caught_before_anything_is_sent() {
    let bad = [
        Tool::new("", "d"),
        Tool::new("x", "d").param(Param::string("a")).param(Param::string("a")),
        Tool::new("x", "d").param(Param::string("a")).input_schema(json!({"type": "object"})),
        Tool::new("x", "d").param(Param::new("", ParamType::String)),
    ];
    for t in bad {
        assert_eq!(t.to_definition().unwrap_err().api().unwrap().kind, ErrorKind::InvalidRequest);
    }
}

#[test]
fn scope_id_joins_client_and_session_and_checks_the_length() {
    assert_eq!(scope_id("premiere", "s1").unwrap(), "premiere:s1");
    assert!(scope_id(&"c".repeat(100), &"s".repeat(100)).is_err());
    assert!(scope_id("bad id", "s1").is_err());
}

#[test]
fn update_session_id_switches_the_session_and_rejects_bad_ids() {
    let c = Catalyst::new(KEY).unwrap();
    let first = c.default_session();
    assert_eq!(c.update_session_id("user-42").unwrap(), "user-42");
    assert_eq!(c.default_session(), "user-42");
    assert_ne!(first, "user-42");
    assert!(c.update_session_id("").is_err());
    assert!(c.update_session_id("has space").is_err());
    assert_eq!(c.default_session(), "user-42");
    assert_eq!(Catalyst::builder().api_key(KEY).client_id("fl").build().unwrap().client_id(), "fl");
}

// ------------------------------------------------------------------ register / list / delete
#[tokio::test]
async fn register_puts_the_tools_in_the_current_sessions_tool_set() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/tools"))
        .respond_with(accepted(&["place_clip"], json!([])))
        .mount(&server)
        .await;
    let c = catalyst(&server);
    c.update_session_id("user-1").unwrap();
    let result = c.tools().register(&[place()]).send().await.unwrap();
    let body = last_body(&server).await;
    assert_eq!(body["client_id"], "sdk:user-1");
    assert_eq!(body["mode"], "upsert");
    assert_eq!(body["tools"][0]["name"], "place_clip");
    assert_eq!(result.accepted, vec!["place_clip"]);
    assert_eq!(result.client_id, "sdk:user-1");
    assert!(result.ok());

    c.tools()
        .register(&[place()])
        .client_id("premiere")
        .session_id("other")
        .mode(ToolMode::Replace)
        .send()
        .await
        .unwrap();
    let body = last_body(&server).await;
    assert_eq!(
        (body["client_id"].as_str().unwrap(), body["mode"].as_str().unwrap()),
        ("premiere:other", "replace")
    );
}

#[tokio::test]
async fn a_refused_tool_is_an_error_unless_lenient() {
    let server = MockServer::start().await;
    let rejected = json!([{"name": "wave", "reason": "collides with a server tool"}]);
    Mock::given(method("POST"))
        .and(path("/v1/tools"))
        .respond_with(accepted(&["ok"], rejected.clone()))
        .mount(&server)
        .await;
    let c = catalyst(&server);
    let tools = [Tool::new("ok", ""), Tool::new("wave", "")];
    let err = c.tools().register(&tools).send().await.unwrap_err();
    assert!(err.to_string().contains("wave: collides"), "{err}");
    let result = c.tools().register(&tools).lenient().send().await.unwrap();
    assert_eq!(result.accepted, vec!["ok"]);
    assert_eq!(result.rejected, rejected.as_array().unwrap().clone());
    assert!(!result.ok());
}

#[tokio::test]
async fn duplicate_names_in_one_call_are_refused_locally() {
    let server = MockServer::start().await;
    let c = catalyst(&server);
    assert!(c.tools().register(&[Tool::new("a", ""), Tool::new("a", "")]).send().await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn list_reads_this_sessions_tools_or_everything() {
    let server = MockServer::start().await;
    let listing = json!({"count": 1, "tools": [{"client_id": "sdk:s9", "name": "place_clip", "description": "Place", "input_schema": {}, "updated_at": 5}], "clients": {}});
    Mock::given(method("GET"))
        .and(path("/v1/tools"))
        .respond_with(json_resp(
            json!({"success": true, "request_id": "r", "status": "completed", "data": listing}),
            200,
        ))
        .mount(&server)
        .await;
    let c = catalyst(&server);
    c.update_session_id("s9").unwrap();
    let tools = c.tools().list().send().await.unwrap();
    let url = server.received_requests().await.unwrap().last().unwrap().url.clone();
    assert_eq!(url.query(), Some("client_id=sdk%3As9"));
    assert_eq!(
        (tools[0].name.as_str(), tools[0].client_id.as_str(), tools[0].updated_at),
        ("place_clip", "sdk:s9", 5)
    );
    c.tools().list().all().send().await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().last().unwrap().url.query(), None);
    c.tools().list().client_id("premiere").session_id("x").send().await.unwrap();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .last()
        .unwrap()
        .url
        .query()
        .unwrap()
        .contains("premiere%3Ax"));
}

#[tokio::test]
async fn list_explains_itself_when_the_server_has_no_list_route() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/tools"))
        .respond_with(json_resp(json!({"error": {"code": "METHOD_NOT_ALLOWED", "message": "no"}}), 405))
        .mount(&server)
        .await;
    let err = catalyst(&server).tools().list().send().await.unwrap_err();
    assert!(err.to_string().contains("cannot list registered tools"), "{err}");
}

#[tokio::test]
async fn delete_sends_names_in_delete_mode() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/tools"))
        .respond_with(accepted(&["a", "b"], json!([])))
        .mount(&server)
        .await;
    catalyst(&server).tools().delete(&["a", "b"]).session_id("s").send().await.unwrap();
    assert_eq!(
        last_body(&server).await,
        json!({"client_id": "sdk:s", "tools": [{"name": "a"}, {"name": "b"}], "mode": "delete"})
    );
}

// ------------------------------------------------------------------ chat and the runner
#[tokio::test]
async fn chat_sends_the_session_tool_set_only_when_asked() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/chat"))
        .respond_with(json_resp(
            json!({"success": true, "request_id": "r", "status": "completed", "files": [], "usage": {"plumes": 0}, "data": {}}),
            200,
        ))
        .mount(&server)
        .await;
    let c = catalyst(&server);
    c.update_session_id("u1").unwrap();
    c.chat().create("hello").send().await.unwrap();
    assert!(last_body(&server).await.get("client_id").is_none());
    c.chat().create("hello").tools(true).send().await.unwrap();
    assert_eq!(last_body(&server).await["client_id"], "sdk:u1");
    c.chat().create("hello").client_id("premiere").session_id("u2").send().await.unwrap();
    let body = last_body(&server).await;
    assert_eq!(
        (body["client_id"].as_str().unwrap(), body["session_id"].as_str().unwrap()),
        ("premiere:u2", "u2")
    );
}

#[tokio::test]
async fn the_runner_on_a_catalyst_client_registers_for_the_session_and_answers_tool_calls() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/tools"))
        .respond_with(accepted(&["place_clip"], json!([])))
        .mount(&server)
        .await;
    let turns = [
        frame(
            "tool_call",
            json!({"tool_call_id": "tc1", "tool_name": "place_clip", "arguments": {"file_id": "f", "start": 2.5}}),
        ),
        frame("started", json!({}))
            + &frame(
                "done",
                json!({"summary": {"reply": "All placed.", "status": "completed"}, "files": [], "usage": {"plumes": 0}}),
            ),
    ];
    let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = n.clone();
    Mock::given(path("/v1/chat"))
        .respond_with(move |_: &wiremock::Request| {
            let i = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst).min(1);
            ResponseTemplate::new(200).set_body_raw(turns[i].clone().into_bytes(), "text/event-stream")
        })
        .mount(&server)
        .await;
    let c = catalyst(&server);
    c.update_session_id("user-7").unwrap();
    let runner = c.tool_runner("premiere").tool("place_clip", "Place", json!({"type": "object"}), |call| {
        Ok(json!({"track": 2, "offset": call.arguments["start"]}))
    });
    let env = runner.run(&c.default_session(), Some("put a whoosh at 2.5"), None, None, None).await.unwrap();
    assert_eq!(env.reply(), Some("All placed."));
    let bodies: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(
        (bodies[0]["client_id"].as_str().unwrap(), bodies[0]["mode"].as_str().unwrap()),
        ("premiere:user-7", "replace")
    );
    assert_eq!(
        (bodies[1]["client_id"].as_str().unwrap(), bodies[1]["session_id"].as_str().unwrap()),
        ("premiere:user-7", "user-7")
    );
    assert_eq!(
        bodies[2]["client_tool_result"]["result"],
        json!({"success": true, "data": {"track": 2, "offset": 2.5}})
    );
}

#[tokio::test]
async fn register_on_a_catalyst_runner_uses_the_current_session() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/tools")).respond_with(accepted(&["t"], json!([]))).mount(&server).await;
    let c = catalyst(&server);
    c.update_session_id("proj-5").unwrap();
    let runner = c.tool_runner("premiere").tool("t", "d", json!({"type": "object"}), |_| Ok(json!({})));
    runner.register().await.unwrap();
    let body = last_body(&server).await;
    assert_eq!(
        (body["client_id"].as_str().unwrap(), body["mode"].as_str().unwrap()),
        ("premiere:proj-5", "replace")
    );
}
